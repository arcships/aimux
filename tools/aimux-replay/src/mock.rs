//! Offline `--mock` transport replay for `aimux-replay` (RFC-0048 §7).

use anyhow::{Context, Result, bail};
use tokio::runtime::Runtime;

use aimux_devtools::recording::{Recording, RecordingOperation};
use aimux_devtools::replay::{
    ExchangeMatcher, ReplayOverrides, ReplaySession, replay_decision_with_model_with_input,
    replay_with_model_with_input,
};
use aimux_provider::language_model_message::LanguageModelMessage;
use aimux_provider::provider::LanguageApi;

pub(crate) fn run_mock(
    rec: &Recording,
    provider_arg: Option<&str>,
    matcher: ExchangeMatcher,
    prompt: Option<&str>,
    truncate: fn(&str, usize) -> String,
) -> Result<()> {
    if rec.model_calls.iter().any(|mc| mc.parent.is_some()) {
        bail!(
            "recording '{}' is a composite call (sub-calls have parent); offline CLI replay requires single-model recordings",
            rec.call_id
        );
    }
    let session = ReplaySession::new(rec.clone(), matcher, aimux_providers::exchange_policy)
        .with_context(|| format!("initialize offline replay session for '{}'", rec.call_id))?;
    let pkg = match provider_arg.map(str::trim).filter(|s| !s.is_empty()) {
        Some(name) => name,
        None => {
            aimux_providers::offline_provider_name(&rec.target.model.provider).ok_or_else(|| {
                anyhow::anyhow!(
                    "no built-in offline provider mapping for '{}'; pass --provider <name>",
                    rec.target.model.provider
                )
            })?
        }
    };
    let provider = aimux_providers::create_offline_provider(pkg, session.fetch())
        .with_context(|| format!("build offline provider '{pkg}'"))?;

    let runtime = Runtime::new().context("create tokio runtime")?;
    if rec.operation == RecordingOperation::Decision {
        if prompt.is_some() {
            bail!(
                "--prompt applies to language recordings; decision replay preserves state/questions"
            );
        }
        let model = provider
            .decision_model(&rec.target.model.model_id)
            .ok_or_else(|| anyhow::anyhow!("provider '{pkg}' does not offer decision models"))?
            .with_context(|| {
                format!(
                    "build offline decision model '{pkg}/{}'",
                    rec.target.model.model_id
                )
            })?;
        if model.provider() != rec.target.model.provider {
            bail!(
                "offline model provider '{}' does not match recorded '{}'",
                model.provider(),
                rec.target.model.provider
            );
        }
        let result = match runtime.block_on(replay_decision_with_model_with_input(
            rec,
            model.as_ref(),
            None,
            None,
            true,
        )) {
            Ok(res) => res,
            Err(err) => {
                if let Some(engine_err) = session.first_error() {
                    return Err(engine_err).context("offline replay engine error");
                }
                return Err(err).context("offline decision replay failed");
            }
        };
        let summary = session.verify_consumed().context("verify_consumed")?;
        println!(
            "[{}] (mock, {}/{}, {}) {} / {} → {}",
            rec.call_id,
            summary.consumed,
            summary.total,
            summary.normalizer,
            model.provider(),
            result
                .response
                .model_id
                .as_deref()
                .unwrap_or(model.model_id()),
            serde_json::to_string(&result.answers)?
        );
        return Ok(());
    }

    let recorded_provider = rec.target.model.provider.as_str();
    let model_id = rec.target.model.model_id.as_str();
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
    let model = if let Some(api) = preferred_api
        && let Some(res) = provider.language_model_with_api(api, model_id)
    {
        res?
    } else {
        provider.language_model(model_id)?
    };
    if model.provider() != rec.target.model.provider {
        bail!(
            "offline model provider '{}' does not match recorded '{}'",
            model.provider(),
            rec.target.model.provider
        );
    }

    let overrides = prompt.map(|text| ReplayOverrides {
        prompt: Some(vec![LanguageModelMessage::user_text(text)]),
        ..Default::default()
    });
    let result = match runtime.block_on(replay_with_model_with_input(
        rec,
        model.as_ref(),
        overrides.as_ref(),
        None,
        None,
        true,
    )) {
        Ok(res) => res,
        Err(err) => {
            if let Some(engine_err) = session.first_error() {
                return Err(engine_err).context("offline replay engine error");
            }
            return Err(err).context("offline language replay failed");
        }
    };
    let summary = session.verify_consumed().context("verify_consumed")?;
    println!(
        "[{}] (mock, {}/{}, {}) {} / {} → finish={:?}",
        rec.call_id,
        summary.consumed,
        summary.total,
        summary.normalizer,
        rec.target.model.provider,
        rec.target.model.model_id,
        result.finish_reason()
    );
    let text = result.text();
    if !text.is_empty() {
        println!("  text: {}", truncate(&text, 300));
    }
    Ok(())
}
