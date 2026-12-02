//! User-facing options for `generate_text` and `stream_text`.

use std::collections::HashMap;
use std::sync::Arc;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::output::Output;
#[cfg(doc)]
use crate::generate_text::GenerateTextResult;
use crate::operation::OperationSettings;
use crate::parse_tool_call::ToolCallRepair;
use crate::prompt::{ToolChoice, prepare_tool_choice};
#[cfg(doc)]
use crate::util::download::create_default_download_function;
use aimux_provider::AbortSignal;
use aimux_provider::download::DownloadFunction;
use aimux_provider::options::CallOptions;
use aimux_provider::shared::SharedProviderOptions;
use aimux_provider::tool::Tool;
use aimux_provider::types::ReasoningEffort;

/// Controls which raw body fields are exposed in generation results.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct IncludeOptions {
    /// Whether to return the request body. Defaults to false.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_body: Option<bool>,
    /// Whether to return the response body. Defaults to false.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_body: Option<bool>,
}

impl IncludeOptions {
    pub(super) fn request_body(self) -> bool {
        self.request_body.unwrap_or(false)
    }

    pub(super) fn response_body(self) -> bool {
        self.response_body.unwrap_or(false)
    }
}

/// User-facing options for `generate_text` and `stream_text`.
///
/// Unlike `CallOptions` (provider-facing), this does not include `prompt`
/// (passed separately) and defaults are more ergonomic.
///
/// Unknown keys are rejected (RFC-0042 §7.2): a host still writing aimux
/// 0.5's snake_case keys (`max_retries`, `timeout.total_ms`) gets an error
/// naming the key instead of the default it would silently fall back to.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GenerateTextOptions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_sequences: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top_p: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top_k: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presence_penalty: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frequency_penalty: Option<f64>,
    /// The structured output to generate, the AI SDK's `output`
    /// (`generate-text/output.ts`). It sets the model call's
    /// `response_format` and parses the final text into
    /// [`GenerateTextResult::output`]. `None` sends no response format and
    /// takes the text as the output.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<Output>,
    /// Controls the raw bodies exposed in the result. Both default to `false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include: Option<IncludeOptions>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<Arc<[Tool]>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_choice: Option<ToolChoice>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headers: Option<HashMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_options: Option<SharedProviderOptions>,
    /// Top-level reasoning effort.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<ReasoningEffort>,
    /// System instructions prepended to the prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    /// Maximum number of retries, the AI SDK's `maxRetries`; `Some(0)` disables
    /// retrying. `None` uses 2, the AI SDK default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_retries: Option<u32>,
    /// Per-call timeout configuration (total / first-chunk / chunk idle).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<aimux_provider::options::TimeoutConfiguration>,
    /// Session identifier, for grouping consecutive calls into a session
    /// (observability, see RFC-0024). Orthogonal to RFC-0019 session-affinity
    /// headers. When `None` and the optional session inferer is enabled, one
    /// may be inferred from prompt-prefix continuation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// Abort signal for cancelling the call.
    ///
    /// Runtime handle — never crosses the JSON boundary. Rust callers set it
    /// directly; the Node binding bridges a JS `AbortSignal` natively.
    #[serde(skip)]
    pub abort_signal: Option<AbortSignal>,
    /// Emit raw provider stream chunks as `StreamPart::Raw` (debugging aid).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_raw_chunks: Option<bool>,
    /// Strict stream mode: end the stream with a terminal error when
    /// the protocol's evidence of a complete reply is missing (the stream
    /// ends without its terminal event, a block delta arrives outside a
    /// started block, a block starts twice). Client tool calls are delivered
    /// only right before the finish. Off by default, as in the AI SDK.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strict_stream: Option<bool>,
    /// Optional one-shot repair callback for unknown, malformed, or
    /// schema-invalid tool calls.
    #[serde(skip)]
    pub repair_tool_call: Option<ToolCallRepair>,
    /// The download of the prompt's file URLs, the AI SDK's
    /// `experimental_download` (ai@7.0.127 `generate-text.ts:382-386`,
    /// `stream-text.ts:439`). Before the model call it receives every file
    /// URL of the prompt, each marked with whether the model's
    /// `supported_urls` cover it; the files it returns are sent inline.
    /// `None` downloads the URLs the model does not fetch itself with the
    /// guarded download
    /// ([`create_default_download_function`]).
    ///
    /// Runtime handle; never crosses the JSON boundary.
    #[serde(skip)]
    pub download: Option<DownloadFunction>,
}

impl GenerateTextOptions {
    /// The operation settings of these options: the retry count, the timeout
    /// and the session id, which the model call options do not carry.
    #[must_use]
    pub fn operation_settings(&self) -> OperationSettings {
        OperationSettings {
            max_retries: self.max_retries,
            timeout: self.timeout,
            session_id: self.session_id.clone(),
        }
    }

    /// Build the provider-facing `CallOptions` from user-facing options.
    /// The operation settings ([`Self::operation_settings`]) are left out.
    #[must_use]
    pub fn into_call_options(
        self,
        prompt: aimux_provider::language_model_message::LanguageModelPrompt,
    ) -> CallOptions {
        // `generateText` / `streamText` always send the prepared choice,
        // `{type:"auto"}` when none is given (ai@7.0.127
        // src/generate-text/generate-text.ts:953-955, stream-text.ts:2382-2384).
        let tool_choice = Some(prepare_tool_choice(self.tool_choice));
        CallOptions {
            prompt,
            max_output_tokens: self.max_output_tokens,
            temperature: self.temperature,
            stop_sequences: self.stop_sequences,
            top_p: self.top_p,
            top_k: self.top_k,
            presence_penalty: self.presence_penalty,
            frequency_penalty: self.frequency_penalty,
            // `responseFormat: await output?.responseFormat`
            // (generate-text.ts:1048, stream-language-model-call.ts:361).
            response_format: self.output.as_ref().map(Output::response_format),
            seed: self.seed,
            tools: self.tools,
            tool_choice,
            headers: self.headers,
            provider_options: self.provider_options,
            reasoning: self.reasoning,
            abort_signal: self.abort_signal,
            include_raw_chunks: self.include_raw_chunks,
            strict_stream: self.strict_stream,
        }
    }
}
