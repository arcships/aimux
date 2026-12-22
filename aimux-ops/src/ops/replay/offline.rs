//! Offline transport replay operations (`replay.capabilities`, `replay.session`,
//! `replay.offlineModel`, `replay.offline`) per RFC-0048 §4.2 / §7.

use std::sync::Arc;

use aimux_devtools::recording::{InputRecord, RecordedModel, RecordingOperation};
use aimux_devtools::replay::{
    ExchangeMatcher, ReplayError, ReplaySession, Similarity, input_has_url_media,
    replay_decision_with_model_with_input, replay_with_model_with_input,
};
use aimux_provider::error::AiMuxError;
use aimux_provider::provider::LanguageApi;
use aimux_providers::{
    create_offline_provider, exchange_policy, offline_provider_name, offline_provider_names,
};
use serde::{Deserialize, Serialize};

use crate::dispatch::{CallFuture, Ctx, Params, Target, decode, serialize_result as serialize};
use crate::envelope::{OpsError, ProtocolError};
use crate::handle::{Entry, HandleId, HandleKind, HandleRegistry};
use crate::ops::operation::EmptyParams;
use crate::ops::replay::{ReplayLiveResult, invalid, session};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum ReplayPacing {
    Immediate,
}

#[derive(Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ReplayHttpCapabilities {
    pub matchers: Vec<ExchangeMatcher>,
    pub selection: Vec<Similarity>,
    pub pacing: Vec<ReplayPacing>,
    pub offline_providers: Vec<String>,
}

#[derive(Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ReplayCapabilities {
    pub http: ReplayHttpCapabilities,
    pub web_socket: bool,
    pub download: bool,
    pub polling: bool,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReplaySessionParams {
    pub call_id: String,
    #[serde(default)]
    pub matcher: Option<ExchangeMatcher>,
}

#[derive(Serialize, schemars::JsonSchema)]
pub struct ReplayRunHandle {
    pub handle: HandleId,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReplayOfflineModelParams {
    #[serde(default)]
    pub seq: Option<u64>,
    #[serde(default)]
    pub provider: Option<String>,
}

#[derive(Serialize, schemars::JsonSchema)]
pub struct ReplayOfflineModelResult {
    pub handle: HandleId,
    pub kind: HandleKind,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReplayOfflineParams {
    #[serde(default)]
    pub model: Option<HandleId>,
    #[serde(default)]
    pub input: Option<InputRecord>,
    // Dispatch resolves this into Ctx before invoking the handler.
    #[serde(default, rename = "abort")]
    pub _abort: Option<HandleId>,
}

#[derive(Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ReplayOfflineResult {
    pub result: ReplayLiveResult,
    pub consumed: usize,
    pub total: usize,
}

fn replay_run(target: Target) -> Result<Arc<ReplaySession>, OpsError> {
    match target {
        Target::Handle(Entry::ReplayRun(run)) => Ok(run),
        _ => Err(ProtocolError::InvalidState("expected replay run target".into()).into()),
    }
}

pub(super) fn capabilities(_ctx: Ctx, target: Target, params: Params<'_>) -> CallFuture<'_> {
    Box::pin(async move {
        let _: EmptyParams = decode(params)?;
        let _set = session(target)?;
        serialize(ReplayCapabilities {
            http: ReplayHttpCapabilities {
                matchers: vec![ExchangeMatcher::Exact, ExchangeMatcher::Sequential],
                selection: vec![Similarity::Score, Similarity::Prefix],
                pacing: vec![ReplayPacing::Immediate],
                offline_providers: offline_provider_names()
                    .into_iter()
                    .map(str::to_owned)
                    .collect(),
            },
            web_socket: false,
            download: false,
            polling: false,
        })
    })
}

pub(super) fn start_session(ctx: Ctx, target: Target, params: Params<'_>) -> CallFuture<'_> {
    Box::pin(async move {
        let params: ReplaySessionParams = decode(params)?;
        let set = session(target)?;
        let recording = set.get(&params.call_id).map_err(OpsError::Replay)?;
        let matcher = params.matcher.unwrap_or_default();
        let run = ReplaySession::new(recording.clone(), matcher, exchange_policy)
            .map_err(OpsError::Replay)?;
        let handle = HandleRegistry::global().insert(ctx.owner, Entry::ReplayRun(Arc::new(run)))?;
        serialize(ReplayRunHandle { handle })
    })
}

pub(super) fn offline_model(ctx: Ctx, target: Target, params: Params<'_>) -> CallFuture<'_> {
    Box::pin(async move {
        let params: ReplayOfflineModelParams = decode(params)?;
        let run = replay_run(target)?;
        let seq = params.seq.unwrap_or(0);
        let entry = build_offline_model_entry(&run, seq, params.provider.as_deref())?;
        let kind = entry.kind();
        let handle = HandleRegistry::global().insert(ctx.owner, entry)?;
        serialize(ReplayOfflineModelResult { handle, kind })
    })
}

pub(super) fn offline(ctx: Ctx, target: Target, params: Params<'_>) -> CallFuture<'_> {
    Box::pin(async move {
        let params: ReplayOfflineParams = decode(params)?;
        let run = replay_run(target)?;
        let rec = run.recording();
        let expected_kind = match rec.operation {
            RecordingOperation::LanguageModel => HandleKind::Language,
            RecordingOperation::Decision => HandleKind::Decision,
        };

        let model_entry = match params.model {
            Some(handle) => HandleRegistry::global().get(ctx.owner, handle, &[expected_kind])?,
            None => {
                if rec.model_calls.iter().any(|mc| mc.parent.is_some()) {
                    return Err(OpsError::Replay(ReplayError::ReplayNotPossible {
                        reasons: vec!["composite-needs-model".to_owned()],
                    }));
                }
                build_offline_model_entry(&run, 0, None)?
            }
        };

        if let Some(ref custom) = params.input {
            if input_has_url_media(custom) {
                return Err(OpsError::Replay(ReplayError::ReplayNotPossible {
                    reasons: vec!["input:url-download-unsupported".to_owned()],
                }));
            }
        } else if !rec.input.is_captured() {
            return Err(OpsError::Replay(ReplayError::ReplayNotPossible {
                reasons: vec![format!("operation:input:{}", rec.input.reason_slug())],
            }));
        }

        let abort = ctx.abort.clone();
        let outcome = match model_entry {
            Entry::Language(model) => replay_with_model_with_input(
                rec,
                model.as_ref(),
                None,
                params.input.as_ref(),
                abort,
                true,
            )
            .await
            .map(ReplayLiveResult::Language),
            Entry::Decision(model) => replay_decision_with_model_with_input(
                rec,
                model.as_ref(),
                params.input.as_ref(),
                abort,
                true,
            )
            .await
            .map(ReplayLiveResult::Decision),
            _ => {
                return Err(
                    ProtocolError::InvalidState("unexpected offline model kind".into()).into(),
                );
            }
        };

        let live_result = match outcome {
            Ok(res) => res,
            Err(err) => {
                if let Some(engine_err) = run.first_error() {
                    return Err(OpsError::Replay(engine_err));
                }
                return Err(OpsError::AiMux(err));
            }
        };

        let summary = run.verify_consumed().map_err(OpsError::Replay)?;
        serialize(ReplayOfflineResult {
            result: live_result,
            consumed: summary.consumed,
            total: summary.total,
        })
    })
}

fn call_model_for_seq(run: &ReplaySession, seq: u64) -> Result<&RecordedModel, OpsError> {
    let rec = run.recording();
    if let Some(call) = rec
        .model_calls
        .iter()
        .find(|mc| mc.seq == seq && mc.attempt == 1)
        .or_else(|| rec.model_calls.iter().find(|mc| mc.seq == seq))
    {
        return Ok(&call.model);
    }
    if seq == 0 {
        return Ok(&rec.target.model);
    }
    Err(invalid(format!(
        "recording has no modelCall with seq {seq}"
    )))
}

fn build_offline_model_entry(
    run: &ReplaySession,
    seq: u64,
    explicit_provider: Option<&str>,
) -> Result<Entry, OpsError> {
    let call_model = call_model_for_seq(run, seq)?;
    let package_name: &str = match explicit_provider.map(str::trim).filter(|s| !s.is_empty()) {
        Some(name) => name,
        None => offline_provider_name(&call_model.provider).ok_or_else(|| {
            invalid(format!(
                "no built-in offline provider mapping for '{}'; pass explicit `provider`",
                call_model.provider
            ))
        })?,
    };
    let provider = create_offline_provider(package_name, run.fetch()).map_err(|err| match err {
        AiMuxError::UnsupportedFunctionality(_) => {
            OpsError::Replay(ReplayError::OfflineConstructionUnavailable {
                provider: package_name.to_owned(),
            })
        }
        other => OpsError::AiMux(other),
    })?;

    match run.recording().operation {
        RecordingOperation::Decision => {
            let model = provider
                .decision_model(&call_model.model_id)
                .ok_or_else(|| {
                    OpsError::Replay(ReplayError::ReplayNotPossible {
                        reasons: vec![format!(
                            "provider '{package_name}' does not provide decision models"
                        )],
                    })
                })?
                .map_err(OpsError::AiMux)?;
            if model.provider() != call_model.provider {
                return Err(OpsError::Replay(ReplayError::ReplayNotPossible {
                    reasons: vec![format!(
                        "offline model provider '{}' does not match recorded '{}'",
                        model.provider(),
                        call_model.provider
                    )],
                }));
            }
            Ok(Entry::Decision(model))
        }
        RecordingOperation::LanguageModel => {
            let model = select_language_model(
                provider.as_ref(),
                &call_model.provider,
                &call_model.model_id,
            )?;
            if model.provider() != call_model.provider {
                return Err(OpsError::Replay(ReplayError::ReplayNotPossible {
                    reasons: vec![format!(
                        "offline model provider '{}' does not match recorded '{}'",
                        model.provider(),
                        call_model.provider
                    )],
                }));
            }
            Ok(Entry::Language(model))
        }
    }
}

fn select_language_model(
    provider: &dyn aimux_provider::Provider,
    recorded_provider: &str,
    model_id: &str,
) -> Result<Arc<dyn aimux_provider::LanguageModel>, OpsError> {
    let preferred_api = if recorded_provider.ends_with(".chat") {
        Some(LanguageApi::Chat)
    } else if recorded_provider.ends_with(".responses") {
        Some(LanguageApi::Responses)
    } else if recorded_provider.ends_with(".completion") {
        Some(LanguageApi::Completion)
    } else if recorded_provider.ends_with(".messages") {
        Some(LanguageApi::Messages)
    } else {
        None
    };
    if let Some(api) = preferred_api
        && let Some(res) = provider.language_model_with_api(api, model_id)
    {
        return res.map_err(OpsError::AiMux);
    }
    provider.language_model(model_id).map_err(OpsError::AiMux)
}
