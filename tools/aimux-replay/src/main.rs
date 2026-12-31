//! aimux-replay — Schema 3 recording inspection, offline transport replay, and
//! live replay CLI (RFC-0048 §7).

mod mock;

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use clap::{Parser, ValueEnum};
use tokio::runtime::Runtime;

use aimux_core::provider_registry::ProviderRegistry;
use aimux_devtools::recording::{Recording, RecordingOperation};
use aimux_devtools::replay::{
    ExchangeMatcher, ReplayLimits, ReplayOverrides, ReplaySet, replay_decision_with_model,
    replay_with_model,
};
use aimux_provider::language_model_message::{AssistantPart, LanguageModelMessage, UserPart};
use aimux_provider::provider::LanguageApi;

#[derive(Clone, Copy, ValueEnum)]
enum CliMatcher {
    Exact,
    Sequential,
}

impl From<CliMatcher> for ExchangeMatcher {
    fn from(value: CliMatcher) -> Self {
        match value {
            CliMatcher::Exact => Self::Exact,
            CliMatcher::Sequential => Self::Sequential,
        }
    }
}

#[derive(Parser)]
#[command(
    name = "aimux-replay",
    version,
    about = "Schema 3 recording inspection, offline transport replay, and live replay CLI"
)]
struct Cli {
    /// Schema 3 recording JSONL file.
    file: PathBuf,
    /// Replay only this call_id (default: all recordings in file).
    #[arg(long)]
    call_id: Option<String>,
    /// Run offline transport replay via ReplaySession without network calls.
    #[arg(long)]
    mock: bool,
    /// Transport exchange matcher for --mock (default: exact).
    #[arg(long, value_enum, default_value_t = CliMatcher::Exact)]
    matcher: CliMatcher,
    /// Explicit provider key (required for live replay when recording has no target.modelRef).
    #[arg(long)]
    provider: Option<String>,
    /// Explicit API key for live replay; defaults to the provider's environment variable.
    #[arg(long)]
    api_key: Option<String>,
    /// Override prompt text for language-model replay.
    #[arg(long)]
    prompt: Option<String>,
    /// Print target, recomputed replayability, and input summary without sending requests.
    #[arg(long)]
    dry_run: bool,
}

fn main() -> Result<()> {
    aimux_devtools::logging::auto_init_from_env();
    let cli = Cli::parse();
    let set = load_recordings(&cli.file)?;

    let mut matched = 0usize;
    let mut failures = 0usize;
    for rec in set.recordings() {
        if let Some(want) = &cli.call_id
            && &rec.call_id != want
        {
            continue;
        }
        matched += 1;
        let result = if cli.dry_run {
            run_dry(rec)
        } else if cli.mock {
            mock::run_mock(
                rec,
                cli.provider.as_deref(),
                cli.matcher.into(),
                cli.prompt.as_deref(),
                truncate,
            )
        } else {
            run_replay(
                rec,
                cli.provider.as_deref(),
                cli.api_key.as_deref(),
                cli.prompt.as_deref(),
            )
        };
        if let Err(e) = result {
            failures += 1;
            eprintln!("[{}] error: {e:#}", rec.call_id);
        }
    }

    if matched == 0 {
        bail!("no matching recordings in '{}'", cli.file.display());
    }
    if failures > 0 {
        bail!("{failures}/{matched} recordings failed");
    }
    Ok(())
}

fn load_recordings(path: &PathBuf) -> Result<ReplaySet> {
    let content = std::fs::read_to_string(path)
        .with_context(|| format!("read recording file '{}'", path.display()))?;
    ReplaySet::load(&content, ReplayLimits::default())
        .with_context(|| format!("load Schema 3 recordings from '{}'", path.display()))
}

fn run_dry(rec: &Recording) -> Result<()> {
    let replayability = rec.replayability(aimux_providers::exchange_policy);
    println!("call_id: {}", rec.call_id);
    println!(
        "  operation: {:?} / provider: {} / model: {}",
        rec.operation, rec.target.model.provider, rec.target.model.model_id
    );
    if let Some(model_ref) = &rec.target.model_ref {
        println!(
            "  model_ref: namespace={:?} key={} method={} model_id={}",
            model_ref.namespace, model_ref.key, model_ref.method, model_ref.model_id
        );
    }
    println!(
        "  replayability: mock={} live={} reasons={:?}",
        replayability.mock, replayability.live, replayability.reasons
    );
    match rec.input.as_captured() {
        Some(input) => {
            if rec.operation == RecordingOperation::Decision {
                println!(
                    "  decision: {} question(s)",
                    input.options["questions"]
                        .as_object()
                        .map_or(0, serde_json::Map::len)
                );
            }
            println!("  prompt: {} message(s)", input.prompt.len());
            if let Some(text) = input.prompt.first().and_then(prompt_text) {
                println!("  first message: {text:?}");
            }
        }
        None => println!("  input: unavailable ({})", rec.input.reason_slug()),
    }
    println!("  (dry-run — no request sent)");
    Ok(())
}

fn prompt_text(m: &LanguageModelMessage) -> Option<String> {
    match m {
        LanguageModelMessage::System { content, .. } => Some(content.clone()),
        LanguageModelMessage::User { content, .. } => match content.first() {
            Some(UserPart::Text(part)) => Some(part.text.clone()),
            _ => None,
        },
        LanguageModelMessage::Assistant { content, .. } => match content.first() {
            Some(AssistantPart::Text(part)) => Some(part.text.clone()),
            _ => None,
        },
        LanguageModelMessage::Tool { .. } => None,
    }
}

fn resolve_target<'a>(
    rec: &'a Recording,
    provider_arg: Option<&'a str>,
) -> Result<(&'a str, Option<&'a str>, &'a str)> {
    if let Some(provider_id) = provider_arg.filter(|s| !s.trim().is_empty()) {
        return Ok((provider_id, None, &rec.target.model.model_id));
    }
    if let Some(model_ref) = &rec.target.model_ref {
        return Ok((&model_ref.key, Some(&model_ref.method), &model_ref.model_id));
    }
    bail!(
        "recording '{}' has no target.modelRef; pass --provider <name> for live replay",
        rec.call_id
    )
}

fn run_replay(
    rec: &Recording,
    provider_arg: Option<&str>,
    api_key: Option<&str>,
    prompt: Option<&str>,
) -> Result<()> {
    let (provider_id, method, model_id) = resolve_target(rec, provider_arg)?;
    let registry = replay_registry(provider_id, api_key)?;
    let provider = registry
        .provider(provider_id)
        .with_context(|| format!("lookup provider '{provider_id}'"))?;

    if rec.operation == RecordingOperation::Decision {
        if prompt.is_some() {
            bail!(
                "--prompt applies to language recordings; decision replay preserves state/questions"
            );
        }
        let model: Arc<dyn aimux_provider::DecisionModel> = provider
            .decision_model(model_id)
            .ok_or_else(|| {
                anyhow::anyhow!("provider '{provider_id}' does not offer decision models")
            })?
            .with_context(|| format!("build decision model '{provider_id}/{model_id}'"))?;
        let result = Runtime::new()?.block_on(replay_decision_with_model(rec, model.as_ref()))?;
        println!(
            "[{}] {} / {} → {}",
            rec.call_id,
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

    let model: Arc<dyn aimux_provider::LanguageModel> = match method {
        Some("chat") => provider
            .language_model_with_api(LanguageApi::Chat, model_id)
            .ok_or_else(|| anyhow::anyhow!("provider '{provider_id}' does not offer chat API"))??,
        Some("responses") => provider
            .language_model_with_api(LanguageApi::Responses, model_id)
            .ok_or_else(|| {
                anyhow::anyhow!("provider '{provider_id}' does not offer responses API")
            })??,
        Some("completion") => provider
            .language_model_with_api(LanguageApi::Completion, model_id)
            .ok_or_else(|| {
                anyhow::anyhow!("provider '{provider_id}' does not offer completion API")
            })??,
        Some("messages") => provider
            .language_model_with_api(LanguageApi::Messages, model_id)
            .ok_or_else(|| {
                anyhow::anyhow!("provider '{provider_id}' does not offer messages API")
            })??,
        _ => provider
            .language_model(model_id)
            .with_context(|| format!("build language model '{provider_id}/{model_id}'"))?,
    };

    let overrides = prompt.map(|text| ReplayOverrides {
        prompt: Some(vec![LanguageModelMessage::user_text(text)]),
        ..Default::default()
    });

    let runtime = Runtime::new().context("create tokio runtime")?;
    let result = runtime
        .block_on(async { replay_with_model(rec, model.as_ref(), overrides.as_ref()).await })?;

    println!(
        "[{}] {} / {} → finish={:?}",
        rec.call_id,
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

fn replay_registry(provider_id: &str, api_key: Option<&str>) -> Result<ProviderRegistry> {
    let mut providers = aimux_providers::default_providers();
    if provider_id == "jev" {
        let config = match api_key {
            Some(key) => aimux_providers::JevConfig::new(key),
            None => aimux_providers::JevConfig::from_env()?,
        };
        providers.insert(
            provider_id.to_string(),
            Arc::new(aimux_providers::JevProvider::new(config)),
        );
    } else if provider_id == "typesafe" {
        providers.insert(
            provider_id.to_string(),
            Arc::new(aimux_providers::create_typesafe_ai(
                aimux_providers::TypeSafeAiProviderSettings {
                    api_key: api_key.map(|key| key.to_string().into()),
                    ..Default::default()
                },
            )?),
        );
    } else if let Some(key) = api_key {
        providers.insert(
            provider_id.to_string(),
            aimux_providers::create_provider(
                provider_id,
                aimux_providers::PresetSettings {
                    api_key: Some(key.to_string().into()),
                    ..Default::default()
                },
            )?,
        );
    }
    Ok(aimux_core::create_provider_registry(
        providers,
        Default::default(),
    ))
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let cut: String = s.chars().take(max).collect();
        format!("{cut}…(truncated)")
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    use aimux_core::decide::{DecideOptions, decide};
    use aimux_devtools::recording::{RecordingOperation, RingRecorder};
    use aimux_provider::Provider;
    use aimux_providers::{OpenAIProviderSettings, create_openai};
    use serde_json::Value;

    use super::*;

    const OPENAI_DECISIONS: &str =
        include_str!("../../../aimux-providers/tests/fixtures/openai_decisions.json");

    fn serve(body: String) -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = seen.clone();
        std::thread::spawn(move || {
            for mut socket in listener.incoming().flatten() {
                let mut raw = Vec::new();
                let mut buf = [0u8; 4096];
                loop {
                    let n = socket.read(&mut buf).unwrap_or(0);
                    raw.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&raw).to_string();
                    let complete = text.split_once("\r\n\r\n").is_some_and(|(head, rest)| {
                        let length = head
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                            })
                            .unwrap_or(0);
                        rest.len() >= length
                    });
                    if n == 0 || complete {
                        break;
                    }
                }
                sink.lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&raw).to_string());
                let reply = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(reply.as_bytes());
            }
        });
        (url, seen)
    }

    struct EnvVar(&'static str, Option<std::ffi::OsString>);
    impl EnvVar {
        fn set(name: &'static str, value: &str) -> Self {
            let previous = std::env::var_os(name);
            // SAFETY: the only test in this crate that touches the variable.
            unsafe { std::env::set_var(name, value) };
            Self(name, previous)
        }
    }
    impl Drop for EnvVar {
        fn drop(&mut self) {
            // SAFETY: Restoring the variable requires exclusive access to the environment.
            unsafe {
                match &self.1 {
                    Some(value) => std::env::set_var(self.0, value),
                    None => std::env::remove_var(self.0),
                }
            }
        }
    }

    #[test]
    fn an_openai_decision_recording_replays_live_with_explicit_provider() {
        let fixture: Value = serde_json::from_str(OPENAI_DECISIONS).unwrap();
        let (base_url, seen) = serve(fixture["response"].to_string());

        let recorder = Arc::new(RingRecorder::new());
        let devtools = aimux_devtools::devtools::Devtools::builder()
            .recorder(recorder.clone())
            .build();
        let model = create_openai(OpenAIProviderSettings {
            api_key: Some("record-key".into()),
            base_url: Some(base_url.clone()),
            ..Default::default()
        })
        .unwrap()
        .decision_model("gpt-6-luna")
        .expect("OpenAI provides decision models")
        .unwrap();
        let options: DecideOptions = serde_json::from_value(fixture["options"].clone()).unwrap();
        Runtime::new()
            .unwrap()
            .block_on(devtools.scope(decide(model.as_ref(), options)))
            .unwrap();
        let rec = recorder.completed().pop().expect("one recording");
        assert_eq!(rec.operation, RecordingOperation::Decision);
        assert_eq!(rec.target.model.provider, "openai");
        assert!(run_replay(&rec, None, Some("replay-key"), None).is_err());

        let _base_url = EnvVar::set("OPENAI_BASE_URL", &base_url);
        run_replay(&rec, Some("openai"), Some("replay-key"), None).unwrap();

        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 2, "the recorded call and its replay");
        assert!(seen[1].starts_with("POST /v1/decisions"), "{}", seen[1]);
        assert!(
            seen[1].to_ascii_lowercase().contains("bearer replay-key"),
            "the replay uses the caller's key"
        );
    }

    #[test]
    fn the_replay_registry_holds_every_decision_provider() {
        let registry = replay_registry("ollama", None).unwrap();
        assert!(
            registry
                .provider("ollama")
                .unwrap()
                .decision_model("m")
                .is_some_and(|model| model.is_ok())
        );
        let registry = replay_registry("jev", Some("k")).unwrap();
        assert!(
            registry
                .provider("jev")
                .unwrap()
                .decision_model("m")
                .is_some_and(|model| model.is_ok())
        );
        let registry = replay_registry("typesafe", Some("k")).unwrap();
        assert!(
            registry
                .provider("typesafe")
                .unwrap()
                .decision_model("m")
                .is_some_and(|model| model.is_ok())
        );
        let registry = replay_registry("no-such", None).unwrap();
        assert!(registry.provider("no-such").is_err());
    }
}
