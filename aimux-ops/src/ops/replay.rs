//! Replay operations over validated Schema 3 [`ReplaySet`] collections and
//! offline [`aimux_devtools::replay::ReplaySession`] runs (RFC-0048 §4.2 / §4.3 / §7).

mod offline;

use std::sync::Arc;

use aimux_devtools::recording::{
    CapturePolicy, RecordingOperation, RecordingTarget, Replayability,
};
use aimux_devtools::replay::{
    ReplayError, ReplayLimits, ReplaySet, replay_decision_with_model, replay_with_model,
};
use aimux_providers::exchange_policy;
use serde::{Deserialize, Serialize};

pub use offline::{
    ReplayCapabilities, ReplayHttpCapabilities, ReplayOfflineModelParams, ReplayOfflineModelResult,
    ReplayOfflineParams, ReplayOfflineResult, ReplayPacing, ReplayRunHandle, ReplaySessionParams,
};

use crate::dispatch::{CallFuture, Ctx, Handler, Params, Target, decode};
use crate::envelope::{OpsError, ProtocolError, aimux_error_code_by_name};
use crate::handle::{Entry, HandleId, HandleKind, HandleRegistry};
use crate::op::{Cancellation, OpDescriptor, OpMode, RequestBytePolicy, Scope, TypeRef};
use crate::ops::operation::EmptyParams;

pub(crate) static OPS: &[OpDescriptor] = &[
    OpDescriptor {
        name: "replay.create",
        since_ops_version: "1.0",
        mode: OpMode::Call,
        allowed_handle_kinds: &[],
        request_type: TypeRef::of::<ReplayCreateParams>(),
        result_type: TypeRef::of::<ReplaySessionHandle>(),
        event_type: None,
        scope: Scope::Current,
        terminal_type: None,
        runtime_handle_fields: &[],
        required_capabilities: &[],
        cancellation: Cancellation::None,
        side_effects: true,
        result_ownership: "owned",
        request_byte_policy: RequestBytePolicy::Json,
        retry_owner: "none",
        source_symbols: &["aimux_devtools::replay::ReplaySet::load"],
    },
    OpDescriptor {
        name: "replay.capabilities",
        since_ops_version: "1.0",
        mode: OpMode::Call,
        allowed_handle_kinds: &[HandleKind::ReplaySession],
        request_type: TypeRef::of::<crate::ops::operation::EmptyParams>(),
        result_type: TypeRef::of::<ReplayCapabilities>(),
        event_type: None,
        scope: Scope::Current,
        terminal_type: None,
        runtime_handle_fields: &[],
        required_capabilities: &[],
        cancellation: Cancellation::None,
        side_effects: false,
        result_ownership: "owned",
        request_byte_policy: RequestBytePolicy::Json,
        retry_owner: "none",
        source_symbols: &["aimux_providers::offline_provider_names"],
    },
    OpDescriptor {
        name: "replay.session",
        since_ops_version: "1.0",
        mode: OpMode::Call,
        allowed_handle_kinds: &[HandleKind::ReplaySession],
        request_type: TypeRef::of::<ReplaySessionParams>(),
        result_type: TypeRef::of::<ReplayRunHandle>(),
        event_type: None,
        scope: Scope::Current,
        terminal_type: None,
        runtime_handle_fields: &[],
        required_capabilities: &[],
        cancellation: Cancellation::None,
        side_effects: true,
        result_ownership: "owned",
        request_byte_policy: RequestBytePolicy::Json,
        retry_owner: "none",
        source_symbols: &["aimux_devtools::replay::ReplaySession::new"],
    },
    OpDescriptor {
        name: "replay.offlineModel",
        since_ops_version: "1.0",
        mode: OpMode::Call,
        allowed_handle_kinds: &[HandleKind::ReplayRun],
        request_type: TypeRef::of::<ReplayOfflineModelParams>(),
        result_type: TypeRef::of::<ReplayOfflineModelResult>(),
        event_type: None,
        scope: Scope::Current,
        terminal_type: None,
        runtime_handle_fields: &[],
        required_capabilities: &[],
        cancellation: Cancellation::None,
        side_effects: true,
        result_ownership: "owned",
        request_byte_policy: RequestBytePolicy::Json,
        retry_owner: "none",
        source_symbols: &["aimux_providers::create_offline_provider"],
    },
    OpDescriptor {
        name: "replay.offline",
        since_ops_version: "1.0",
        mode: OpMode::Call,
        allowed_handle_kinds: &[HandleKind::ReplayRun],
        request_type: TypeRef::of::<ReplayOfflineParams>(),
        result_type: TypeRef::of::<ReplayOfflineResult>(),
        event_type: None,
        scope: Scope::Current,
        terminal_type: None,
        runtime_handle_fields: &[
            (&["model"], &[HandleKind::Language, HandleKind::Decision]),
            (&["abort"], &[HandleKind::Abort]),
        ],
        required_capabilities: &[],
        cancellation: Cancellation::Abort,
        side_effects: true,
        result_ownership: "owned",
        request_byte_policy: RequestBytePolicy::Json,
        retry_owner: "core",
        source_symbols: &[
            "aimux_devtools::replay::ReplaySession::fetch",
            "aimux_devtools::replay::ReplaySession::verify_consumed",
        ],
    },
    OpDescriptor {
        name: "replay.inspect",
        since_ops_version: "1.0",
        mode: OpMode::Call,
        allowed_handle_kinds: &[HandleKind::ReplaySession],
        request_type: TypeRef::of::<crate::ops::operation::EmptyParams>(),
        result_type: TypeRef::of::<ReplayInspection>(),
        event_type: None,
        scope: Scope::Current,
        terminal_type: None,
        runtime_handle_fields: &[],
        required_capabilities: &[],
        cancellation: Cancellation::None,
        side_effects: false,
        result_ownership: "owned",
        request_byte_policy: RequestBytePolicy::Json,
        retry_owner: "none",
        source_symbols: &["aimux_devtools::replay::ReplaySet::recordings"],
    },
    OpDescriptor {
        name: "replay.dryRun",
        since_ops_version: "1.0",
        mode: OpMode::Call,
        allowed_handle_kinds: &[HandleKind::ReplaySession],
        request_type: TypeRef::of::<crate::ops::operation::EmptyParams>(),
        result_type: TypeRef::of::<ReplayPlan>(),
        event_type: None,
        scope: Scope::Current,
        terminal_type: None,
        runtime_handle_fields: &[],
        required_capabilities: &[],
        cancellation: Cancellation::None,
        side_effects: false,
        result_ownership: "owned",
        request_byte_policy: RequestBytePolicy::Json,
        retry_owner: "none",
        source_symbols: &["aimux_devtools::recording::Recording::replayability"],
    },
    OpDescriptor {
        name: "replay.live",
        since_ops_version: "1.0",
        mode: OpMode::Call,
        allowed_handle_kinds: &[HandleKind::ReplaySession],
        request_type: TypeRef::of::<ReplayLiveParams>(),
        result_type: TypeRef::of::<ReplayLiveResult>(),
        event_type: None,
        scope: Scope::Current,
        terminal_type: None,
        runtime_handle_fields: &[
            (
                &["target", "handle"],
                &[
                    HandleKind::Language,
                    HandleKind::Decision,
                    HandleKind::Registry,
                ],
            ),
            (&["abort"], &[HandleKind::Abort]),
        ],
        required_capabilities: &[],
        cancellation: Cancellation::Abort,
        side_effects: true,
        result_ownership: "owned",
        request_byte_policy: RequestBytePolicy::Json,
        retry_owner: "core",
        source_symbols: &[
            "aimux_devtools::replay::replay_with_model",
            "aimux_devtools::replay::replay_decision_with_model",
        ],
    },
];

pub(crate) fn register(r: &mut Vec<(&'static OpDescriptor, Handler)>) {
    for (op, handler) in OPS.iter().zip([
        create,
        offline::capabilities,
        offline::start_session,
        offline::offline_model,
        offline::offline,
        inspect,
        dry_run,
        live,
    ] as [crate::dispatch::CallHandler; 8])
    {
        r.push((op, Handler::Call(handler)));
    }
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReplayCreateParams {
    recordings_jsonl: String,
}

#[derive(Serialize, schemars::JsonSchema)]
pub struct ReplaySessionHandle {
    handle: HandleId,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReplayLiveParams {
    call_id: String,
    target: LiveTarget,
    // Dispatch resolves this into Ctx before invoking the handler.
    #[serde(rename = "abort")]
    _abort: Option<HandleId>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
enum LiveTarget {
    Model { handle: HandleId },
    Registry { handle: HandleId },
}

#[derive(Serialize, schemars::JsonSchema)]
pub struct ReplayInspection {
    recordings: Vec<ReplayRecordingInfo>,
}

#[derive(Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
struct ReplayRecordingInfo {
    call_id: String,
    target: RecordingTarget,
    operation: RecordingOperation,
    capture_policy: CapturePolicy,
    complete: bool,
    transport_closed: bool,
    exchange_count: usize,
    replayability: Replayability,
    #[serde(skip_serializing_if = "Option::is_none")]
    error_code: Option<i32>,
}

#[derive(Serialize, schemars::JsonSchema)]
pub struct ReplayPlan {
    calls: Vec<ReplayPlannedCall>,
}

#[derive(Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
struct ReplayPlannedCall {
    call_id: String,
    target: RecordingTarget,
    operation: RecordingOperation,
    replayability: Replayability,
    live_supported: bool,
    requires_target: bool,
}

#[derive(Serialize, schemars::JsonSchema)]
#[serde(untagged)]
#[schemars(extend("x-aimux-codec" = "ordered-untagged"))]
pub enum ReplayLiveResult {
    Language(aimux_core::generate::GenerateTextResult),
    Decision(aimux_core::decide::DecideResult),
}

pub(super) fn invalid(message: impl Into<String>) -> OpsError {
    ProtocolError::invalid_params(message).into()
}

use crate::dispatch::serialize_result as serialize;

pub(super) fn session(target: Target) -> Result<Arc<ReplaySet>, OpsError> {
    match target {
        Target::Handle(Entry::ReplaySession(session)) => Ok(session),
        _ => Err(ProtocolError::InvalidState("expected replay session target".into()).into()),
    }
}

fn create(ctx: Ctx, _target: Target, params: Params<'_>) -> CallFuture<'_> {
    Box::pin(async move {
        let params: ReplayCreateParams = decode(params)?;
        let set = ReplaySet::load(&params.recordings_jsonl, ReplayLimits::default())
            .map_err(OpsError::Replay)?;
        let handle =
            HandleRegistry::global().insert(ctx.owner, Entry::ReplaySession(Arc::new(set)))?;
        serialize(ReplaySessionHandle { handle })
    })
}

fn inspect(_ctx: Ctx, target: Target, params: Params<'_>) -> CallFuture<'_> {
    Box::pin(async move {
        let _: EmptyParams = decode(params)?;
        let session = session(target)?;
        serialize(ReplayInspection {
            recordings: session
                .recordings()
                .iter()
                .map(|r| ReplayRecordingInfo {
                    call_id: r.call_id.clone(),
                    target: r.target.clone(),
                    operation: r.operation,
                    capture_policy: r.capture_policy,
                    complete: r.complete,
                    transport_closed: r.transport_closed,
                    exchange_count: r.exchanges.len(),
                    replayability: r.replayability(exchange_policy),
                    error_code: r
                        .outcome
                        .error
                        .as_ref()
                        .and_then(|err| aimux_error_code_by_name(&err.name)),
                })
                .collect(),
        })
    })
}

fn dry_run(_ctx: Ctx, target: Target, params: Params<'_>) -> CallFuture<'_> {
    Box::pin(async move {
        let _: EmptyParams = decode(params)?;
        let session = session(target)?;
        serialize(ReplayPlan {
            calls: session
                .recordings()
                .iter()
                .map(|r| {
                    let replayability = r.replayability(exchange_policy);
                    ReplayPlannedCall {
                        call_id: r.call_id.clone(),
                        target: r.target.clone(),
                        operation: r.operation,
                        live_supported: replayability.live,
                        requires_target: r.target.model_ref.is_none(),
                        replayability,
                    }
                })
                .collect(),
        })
    })
}

fn live(ctx: Ctx, target: Target, params: Params<'_>) -> CallFuture<'_> {
    Box::pin(async move {
        let params: ReplayLiveParams = decode(params)?;
        let session = session(target)?;
        let recording = session.get(&params.call_id).map_err(OpsError::Replay)?;
        let model_kind = match recording.operation {
            RecordingOperation::LanguageModel => HandleKind::Language,
            RecordingOperation::Decision => HandleKind::Decision,
        };
        let (resolved_entry, target_ref) = match params.target {
            LiveTarget::Model { handle } => {
                let entry = HandleRegistry::global().get(ctx.owner, handle, &[model_kind])?;
                let target_ref = crate::ops::registry::single_target_ref(ctx.owner, &entry);
                (entry, target_ref)
            }
            LiveTarget::Registry { handle } => {
                let entry =
                    HandleRegistry::global().get(ctx.owner, handle, &[HandleKind::Registry])?;
                let model_ref = recording.target.model_ref.as_ref().ok_or_else(|| {
                    invalid(
                        "recording has no target.modelRef; pass an explicit model handle for replay.live",
                    )
                })?;
                let resolved =
                    crate::ops::registry::resolve_recorded_model(ctx.owner, &entry, model_ref)?;
                if resolved.kind() != model_kind {
                    return Err(invalid(format!(
                        "target.modelRef method '{}' resolved {:?}, expected {:?}",
                        model_ref.method,
                        resolved.kind(),
                        model_kind
                    )));
                }
                let target_ref = Some(aimux_core::observation::CallTargetRef {
                    namespace: Arc::from(model_ref.namespace.as_str()),
                    key: Arc::from(model_ref.key.as_str()),
                    method: Arc::from(model_ref.method.as_str()),
                    model_id: Arc::from(model_ref.model_id.as_str()),
                });
                (resolved, target_ref)
            }
        };
        let replayability = recording.replayability(exchange_policy);
        if !replayability.live {
            return Err(OpsError::Replay(ReplayError::ReplayNotPossible {
                reasons: replayability.reasons,
            }));
        }
        let result = crate::owner_devtools::scope_owner_call(ctx.owner, target_ref, async {
            match resolved_entry {
                Entry::Language(model) => Ok::<_, OpsError>(ReplayLiveResult::Language(
                    replay_with_model(recording, model.as_ref(), None).await?,
                )),
                Entry::Decision(model) => Ok(ReplayLiveResult::Decision(
                    replay_decision_with_model(recording, model.as_ref()).await?,
                )),
                _ => {
                    Err(ProtocolError::InvalidState("unexpected replay target kind".into()).into())
                }
            }
        })
        .await?;
        serialize(result)
    })
}
