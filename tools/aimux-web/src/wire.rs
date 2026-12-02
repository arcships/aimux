//! Wire schema: the frontend-friendly message/options format (RFC-0029 §5.3)
//! and its conversion into aimux user-facing types (`ModelMessage` /
//! `GenerateTextOptions`).
//!
//! DTO declarations live in the `aimux-web` lib. The TypeScript emitter writes
//! them to `web/src/types/generated/`. Never edit those files by hand.

use aimux_core::generate::GenerateTextOptions;
use aimux_core::output::Output;
use aimux_provider::ErrorCause;
use aimux_provider::content::{
    AssistantContentPart, ToolContentPart, ToolResultOutput, ToolResultPart, UserContentPart,
};
use aimux_provider::error::AiMuxError;
use aimux_provider::options::ResponseFormat;
use aimux_provider::tool::{FunctionTool, Tool};
use aimux_provider_utils::message::{ModelMessage, ModelPrompt};

pub use aimux_web::{
    WireCallRequest, WireCallResponse, WireContentPart, WireMessage, WireMeta, WireOptions,
    WireTool,
};

// ─────────────────────────────────────────────────────────────────────────────
// Conversions
// ─────────────────────────────────────────────────────────────────────────────

/// Wire tool result → user-facing tool result part.
fn to_tool_result(
    tool_call_id: &str,
    tool_name: &str,
    output: &ToolResultOutput,
) -> ToolResultPart {
    ToolResultPart {
        tool_call_id: tool_call_id.to_owned(),
        tool_name: Some(tool_name.to_owned()),
        output: output.clone(),
        provider_options: None,
    }
}

/// Wire content part → assistant content part.
fn to_assistant_part(p: &WireContentPart) -> AssistantContentPart {
    match p {
        WireContentPart::Text { text } => AssistantContentPart::Text {
            text: text.clone(),
            provider_options: None,
        },
        WireContentPart::ToolCall {
            tool_call_id,
            tool_name,
            input,
            provider_executed,
        } => AssistantContentPart::ToolCall {
            tool_call_id: tool_call_id.clone(),
            tool_name: tool_name.clone(),
            input: input.clone(),
            provider_executed: *provider_executed,
            provider_options: None,
        },
        WireContentPart::ToolResult {
            tool_call_id,
            tool_name,
            output,
        } => AssistantContentPart::ToolResult(to_tool_result(tool_call_id, tool_name, output)),
    }
}

/// Wire messages → user-facing `ModelPrompt`.
pub fn to_model_prompt(messages: &[WireMessage]) -> Result<ModelPrompt, AiMuxError> {
    let mut out = Vec::with_capacity(messages.len());
    for m in messages {
        let invalid =
            |what: &str| AiMuxError::invalid_prompt(format!("{} message: {what}", m.role));
        let message = match m.role.as_str() {
            "system" => {
                let [WireContentPart::Text { text }] = m.content.as_slice() else {
                    return Err(invalid("content must be plain text"));
                };
                ModelMessage::system(text.clone())
            }
            "user" => ModelMessage::user_parts(
                m.content
                    .iter()
                    .map(|part| match part {
                        WireContentPart::Text { text } => Ok(UserContentPart::Text {
                            text: text.clone(),
                            provider_options: None,
                        }),
                        _ => Err(invalid("only text parts are allowed")),
                    })
                    .collect::<Result<_, _>>()?,
            ),
            "assistant" => {
                ModelMessage::assistant_parts(m.content.iter().map(to_assistant_part).collect())
            }
            "tool" => ModelMessage::tool(
                m.content
                    .iter()
                    .map(|part| match part {
                        WireContentPart::ToolResult {
                            tool_call_id,
                            tool_name,
                            output,
                        } => Ok(ToolContentPart::ToolResult(to_tool_result(
                            tool_call_id,
                            tool_name,
                            output,
                        ))),
                        _ => Err(invalid("only tool-result parts are allowed")),
                    })
                    .collect::<Result<_, _>>()?,
            ),
            other => {
                return Err(AiMuxError::invalid_argument(format!(
                    "unknown message role '{other}' (expected system/user/assistant/tool)"
                )));
            }
        };
        out.push(message);
    }
    Ok(ModelPrompt::Messages(out))
}

/// Wire tool → aimux function tool.
fn to_function_tool(t: &WireTool) -> Tool {
    Tool::Function(FunctionTool {
        name: t.name.clone(),
        description: t.description.clone(),
        input_schema: t.parameters.clone(),
        strict: None,
        provider_options: None,
        input_examples: None,
    })
}

/// Wire options → `GenerateTextOptions` (session id + tools included).
pub fn to_generate_options(
    o: &WireOptions,
    session_id: Option<&str>,
) -> Result<GenerateTextOptions, AiMuxError> {
    // The console's `responseFormat` selects the core output: `{"type":"text"}`
    // (the default format) is unset, a JSON format with a schema is an object
    // output, one without is the JSON output.
    let output = match &o.response_format {
        None => None,
        Some(v) => match serde_json::from_value::<ResponseFormat>(v.clone()) {
            Ok(ResponseFormat::Text) => None,
            Ok(ResponseFormat::Json {
                schema: Some(schema),
                name,
                description,
            }) => Some(Output::Object {
                schema,
                name,
                description,
            }),
            Ok(ResponseFormat::Json {
                schema: None,
                name,
                description,
            }) => Some(Output::Json { name, description }),
            Err(e) => {
                return Err(AiMuxError::InvalidArgument {
                    message: format!("invalid responseFormat: {e}"),
                    cause: Some(ErrorCause::source(&e)),
                });
            }
        },
    };

    Ok(GenerateTextOptions {
        max_output_tokens: o.max_output_tokens,
        temperature: o.temperature,
        stop_sequences: o.stop_sequences.clone(),
        top_p: o.top_p,
        tools: o
            .tools
            .as_ref()
            .map(|ts| ts.iter().map(to_function_tool).collect()),
        output,
        headers: o.headers.clone(),
        max_retries: o.max_retries,
        session_id: session_id.map(str::to_string),
        include_raw_chunks: o.include_raw_chunks,
        ..Default::default()
    })
}

/// Validate and resolve the wire `apiKey` field for one call (RFC-0029 §5.5).
///
/// Priority:
/// 1. **explicit request spec** — `Some("env:VAR")` reads the environment
///    variable, which must be the provider's registered key variable
///    ([`registered_key_env`]); a plaintext literal is accepted only when the
///    console is loopback-bound (`allow_plaintext`, one-shot Playground use);
/// 2. **Settings key store** — a key saved for this provider in the console
///    Settings page (`store.get(provider)`);
/// 3. `None` — the provider reads its registered env var.
///
/// Plaintext literals stay rejected on non-loopback bindings (any LAN client
/// could otherwise ship keys through the request body).
///
/// `custom_base_url` ([`crate::model_builder::is_custom_base_url`]): the call
/// goes to a base URL the caller chose. Then only a key carried in the request
/// itself is used: no Settings key, no environment variable (`env:` is
/// refused), and with no key the call is sent without one (`Some("")`), so
/// the provider does not fall back to its env var either. Providers that read
/// other credentials from the environment
/// ([`crate::model_builder::reads_ambient_credentials`]) are refused.
pub fn resolve_api_key(
    spec: Option<&str>,
    provider: &str,
    store: &crate::settings::KeyStore,
    allow_plaintext: bool,
    custom_base_url: bool,
) -> Result<Option<String>, AiMuxError> {
    if custom_base_url && crate::model_builder::reads_ambient_credentials(provider) {
        return Err(AiMuxError::invalid_argument(format!(
            "provider '{provider}' reads credentials from the server environment, so the \
             console does not call it at a custom base_url — leave base_url empty"
        )));
    }
    let blank = spec.is_none_or(|s| s.trim().is_empty());
    if custom_base_url && blank {
        return Ok(Some(String::new()));
    }
    if custom_base_url && spec.is_some_and(|s| s.starts_with("env:")) {
        return Err(AiMuxError::invalid_argument(
            "env: key references are not sent to a custom base_url — pass that endpoint's \
             own key in the request (loopback binds only) or leave api_key empty",
        ));
    }
    if custom_base_url && !allow_plaintext {
        return Err(AiMuxError::invalid_argument(
            "a custom base_url only takes a key carried in the request, and plaintext keys \
             are accepted only while the console is bound to a loopback address — leave \
             api_key empty to call that endpoint without a key",
        ));
    }
    match spec {
        None => Ok(store.get(provider)),
        // An empty/whitespace-only field is "unset", not an empty key — fall
        // through to the stored key / provider's registered env var.
        Some(s) if s.trim().is_empty() => Ok(store.get(provider)),
        Some(s) if s.starts_with("env:") => {
            let var = &s[4..];
            if var.is_empty() {
                return Err(AiMuxError::invalid_argument(
                    "empty env: reference (use env:VAR_NAME)",
                ));
            }
            // Only the provider's own key variable: any other name would let a
            // caller read an arbitrary server environment variable (and send
            // it wherever the request points).
            match registered_key_env(provider) {
                Some(allowed) if allowed == var => {}
                Some(allowed) => {
                    return Err(AiMuxError::invalid_argument(format!(
                        "env:{var} is not allowed for provider '{provider}' — only its \
                         registered key variable can be referenced (env:{allowed})"
                    )));
                }
                None => {
                    return Err(AiMuxError::invalid_argument(format!(
                        "provider '{provider}' has no registered key variable, so env: \
                         references are not accepted for it"
                    )));
                }
            }
            match std::env::var(var) {
                Ok(v) => Ok(Some(v)),
                Err(_) => Err(AiMuxError::invalid_argument(format!(
                    "environment variable `{var}` is not set"
                ))),
            }
        }
        Some(s) if allow_plaintext => Ok(Some(s.to_string())),
        Some(_) => Err(AiMuxError::invalid_argument(
            "plaintext API keys are only accepted while the console is bound to a loopback \
             address — use env:VAR_NAME, save the key in Settings, or leave empty (the \
             provider's registered env var is read automatically)",
        )),
    }
}

/// The environment variable a provider's key is registered under: the
/// vendor package's key variable or the registry row's `env_var`
/// ([`aimux_providers::provider_api_key_env`]). The only name an `env:`
/// reference may use for that provider.
pub fn registered_key_env(provider: &str) -> Option<&'static str> {
    aimux_providers::provider_api_key_env(provider)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::KeyStore;

    /// Sets (or, with `None`, removes) a registry provider's key variable for
    /// one test and restores the previous value on drop. Each test uses its
    /// own provider, so the variables never overlap.
    struct KeyVar(&'static str, Option<std::ffi::OsString>);

    impl KeyVar {
        fn set(provider: &str, value: Option<&str>) -> Self {
            let name = registered_key_env(provider).expect("a registry row with a key variable");
            let previous = std::env::var_os(name);
            // SAFETY: no other test reads or writes this provider's variable.
            unsafe {
                match value {
                    Some(value) => std::env::set_var(name, value),
                    None => std::env::remove_var(name),
                }
            }
            Self(name, previous)
        }
    }

    impl Drop for KeyVar {
        fn drop(&mut self) {
            // SAFETY: as in `set`.
            unsafe {
                match &self.1 {
                    Some(value) => std::env::set_var(self.0, value),
                    None => std::env::remove_var(self.0),
                }
            }
        }
    }

    #[test]
    fn empty_spec_resolves_as_unset() {
        // Empty/whitespace spec behaves exactly like None: fall through to
        // the stored key, then the provider's registered env var.
        let store = KeyStore::from_path(None);
        store.set("openai", "sk-from-store", false).unwrap();
        assert_eq!(
            resolve_api_key(Some(""), "openai", &store, true, false).unwrap(),
            Some("sk-from-store".to_string())
        );
        assert_eq!(
            resolve_api_key(Some("   "), "unknown-provider", &store, true, false).unwrap(),
            None
        );
    }

    #[test]
    fn resolve_key_priority_explicit_env_over_store() {
        let store = KeyStore::from_path(None);
        store.set("xpersona", "sk-from-store", false).unwrap();
        let _var = KeyVar::set("xpersona", Some("k-123"));
        assert_eq!(
            resolve_api_key(
                Some("env:XPERSONA_API_KEY"),
                "xpersona",
                &store,
                true,
                false
            )
            .unwrap(),
            Some("k-123".to_string())
        );
    }

    #[test]
    fn resolve_key_falls_back_to_store_then_none() {
        let store = KeyStore::from_path(None);
        // Tier 3: empty store → provider's registered env var.
        assert_eq!(
            resolve_api_key(None, "openai", &store, false, false).unwrap(),
            None
        );
        // Tier 2: stored key used when no explicit spec.
        store.set("openai", "sk-from-store", false).unwrap();
        assert_eq!(
            resolve_api_key(None, "openai", &store, false, false).unwrap(),
            Some("sk-from-store".to_string())
        );
        // Store lookup is per-provider.
        assert_eq!(
            resolve_api_key(None, "anthropic", &store, false, false).unwrap(),
            None
        );
    }

    #[test]
    fn resolve_key_plaintext_only_on_loopback() {
        let store = KeyStore::from_path(None);
        store.set("openai", "sk-from-store", false).unwrap();

        // Loopback: explicit plaintext wins (one-shot use, not saved).
        assert_eq!(
            resolve_api_key(Some("sk-literal"), "openai", &store, true, false).unwrap(),
            Some("sk-literal".to_string())
        );
        // Non-loopback: plaintext rejected, even over a stored key.
        let err = resolve_api_key(Some("sk-literal"), "openai", &store, false, false).unwrap_err();
        assert!(err.to_string().contains("loopback"), "err: {err}");
        // env: references still work on non-loopback.
        let _var = KeyVar::set("the_grid_ai", Some("k-lan"));
        assert_eq!(
            resolve_api_key(
                Some("env:THEGRIDAI_API_KEY"),
                "the_grid_ai",
                &store,
                false,
                false
            )
            .unwrap(),
            Some("k-lan".to_string())
        );
    }

    #[test]
    fn env_reference_is_limited_to_the_providers_key_variable() {
        let store = KeyStore::from_path(None);
        // Any other server variable is refused before it is read.
        for spec in ["env:HOME", "env:PATH", "env:ANTHROPIC_API_KEY"] {
            let err = resolve_api_key(Some(spec), "openai", &store, true, false).unwrap_err();
            assert!(err.to_string().contains("not allowed"), "{spec}: {err}");
            assert!(err.to_string().contains("env:OPENAI_API_KEY"), "{err}");
        }
        assert!(resolve_api_key(Some("env:HOME"), "groq", &store, false, false).is_err());
        // A provider without a registered variable accepts no env: reference.
        let err =
            resolve_api_key(Some("env:HOME"), "no-such-provider", &store, true, false).unwrap_err();
        assert!(
            err.to_string().contains("no registered key variable"),
            "{err}"
        );

        assert_eq!(registered_key_env("groq"), Some("GROQ_API_KEY"));
        assert_eq!(
            registered_key_env("google"),
            Some("GOOGLE_GENERATIVE_AI_API_KEY")
        );
        assert_eq!(registered_key_env("openrouter"), Some("OPENROUTER_API_KEY"));
    }

    #[test]
    fn custom_base_url_only_takes_a_key_from_the_request() {
        let store = KeyStore::from_path(None);
        store.set("openai", "sk-from-store", false).unwrap();
        // No key in the request: no stored key, and Some("") so the provider
        // does not read its env var either.
        for spec in [None, Some(""), Some("  ")] {
            assert_eq!(
                resolve_api_key(spec, "openai", &store, true, true).unwrap(),
                Some(String::new())
            );
        }
        // env: references stay on the server.
        let err =
            resolve_api_key(Some("env:OPENAI_API_KEY"), "openai", &store, true, true).unwrap_err();
        assert!(err.to_string().contains("custom base_url"), "{err}");
        // A key in the request: on loopback only, as everywhere else.
        assert_eq!(
            resolve_api_key(Some("sk-literal"), "openai", &store, true, true).unwrap(),
            Some("sk-literal".to_string())
        );
        assert!(resolve_api_key(Some("sk-literal"), "openai", &store, false, true).is_err());
        // A provider that also reads other credentials from the environment
        // is not called at a custom base_url at all.
        for provider in ["amazon_bedrock", "google_vertex", "codex"] {
            let err = resolve_api_key(Some("k"), provider, &store, true, true).unwrap_err();
            assert!(err.to_string().contains("server environment"), "{err}");
            assert!(resolve_api_key(None, provider, &store, true, false).is_ok());
        }
    }

    #[test]
    fn resolve_key_rejects_plaintext_and_missing_env() {
        let store = KeyStore::from_path(None);
        assert!(resolve_api_key(Some("sk-literal"), "openai", &store, false, false).is_err());
        // The provider's own variable, unset.
        let _var = KeyVar::set("siliconflow", None);
        let err = resolve_api_key(
            Some("env:SILICONFLOW_API_KEY"),
            "siliconflow",
            &store,
            true,
            false,
        )
        .unwrap_err();
        assert!(err.to_string().contains("is not set"), "{err}");
        assert!(resolve_api_key(Some("env:"), "openai", &store, true, false).is_err());
    }

    #[test]
    fn messages_round_trip_with_tool_parts() {
        let msgs = vec![
            WireMessage {
                role: "user".into(),
                content: vec![WireContentPart::Text { text: "hi".into() }],
            },
            WireMessage {
                role: "assistant".into(),
                content: vec![
                    WireContentPart::Text { text: "ok".into() },
                    WireContentPart::ToolCall {
                        tool_call_id: "c1".into(),
                        tool_name: "calc".into(),
                        input: serde_json::json!({"expr": "1+1"}),
                        provider_executed: None,
                    },
                ],
            },
            WireMessage {
                role: "tool".into(),
                content: vec![WireContentPart::ToolResult {
                    tool_call_id: "c1".into(),
                    tool_name: "calc".into(),
                    output: ToolResultOutput::Json {
                        value: serde_json::json!({"value": 2}),
                        provider_options: None,
                    },
                }],
            },
        ];
        let prompt = to_model_prompt(&msgs).unwrap();
        let ModelPrompt::Messages(list) = prompt else {
            panic!("expected messages");
        };
        assert_eq!(list.len(), 3);
        assert_eq!(list[1].role(), "assistant");
        assert_eq!(list[2].role(), "tool");
    }

    #[test]
    fn unknown_role_is_rejected() {
        let msgs = vec![WireMessage {
            role: "moderator".into(),
            content: vec![WireContentPart::Text { text: "x".into() }],
        }];
        assert!(to_model_prompt(&msgs).is_err());
    }

    #[test]
    fn options_map_tools_and_session() {
        let o = WireOptions {
            temperature: Some(0.5),
            tools: Some(vec![WireTool {
                name: "calc".into(),
                description: Some("calc".into()),
                parameters: serde_json::json!({"type": "object"}),
            }]),
            ..Default::default()
        };
        let g = to_generate_options(&o, Some("sess-1")).unwrap();
        assert_eq!(g.temperature, Some(0.5));
        assert_eq!(g.session_id.as_deref(), Some("sess-1"));
        assert_eq!(g.tools.as_ref().unwrap().len(), 1);
    }
}
