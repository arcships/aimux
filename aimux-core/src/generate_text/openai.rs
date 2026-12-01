//! OpenAI Chat Completions output adapters for [`generate_text`] and [`stream_text`].

use super::call::generate_text;
use super::generate_text_result::GenerateTextResult;
use super::options::GenerateTextOptions;
use super::stream_text::stream_text;
use crate::openai_output::{
    ChatCompletion, ChatCompletionStream, OpenAiStreamOptions, ResponseIdentity,
    to_chat_completion_stream_with_identity,
};
use aimux_provider::error::AiMuxError;
use aimux_provider::language_model::LanguageModel;
use aimux_provider_utils::message::ModelPrompt;

/// Generate text and return the result as an OpenAI Chat Completion.
///
/// This is the OpenAI-compatible equivalent of [`generate_text`]. Internally
/// it calls `generate_text`, then converts the result with
/// [`generate_text_result_to_chat_completion`]. Tool calls reflect Core
/// parsing and any configured repair.
///
/// Works with **any** provider (OpenAI, Anthropic, Google, …) — the output is
/// always standard OpenAI Chat Completions JSON.
///
/// # Example
///
/// ```no_run
/// use aimux_core::prelude::*;
/// use aimux_provider::prelude::*;
///
/// # async fn example(model: &dyn LanguageModel) -> Result<(), AiMuxError> {
/// let completion = generate_text_as_openai(
///     model,
///     "What is Rust?",
///     GenerateTextOptions::default(),
/// ).await?;
///
/// println!("{}", completion.choices[0].message.content.as_deref().unwrap());
/// println!("{}", completion.usage.prompt_tokens);
/// # Ok(())
/// # }
/// ```
///
/// # Errors
///
/// Propagates any error from the underlying `generate_text` call.
pub async fn generate_text_as_openai(
    model: &dyn LanguageModel,
    prompt: impl Into<ModelPrompt>,
    options: GenerateTextOptions,
) -> Result<ChatCompletion, AiMuxError> {
    let result = generate_text(model, prompt, options).await?;
    Ok(generate_text_result_to_chat_completion(
        &result,
        model.model_id(),
    ))
}

/// Convert a [`GenerateTextResult`] into an OpenAI [`ChatCompletion`].
///
/// The pure half of [`generate_text_as_openai`]: the message is built from
/// the content of the result's steps, so tool calls reflect Core parsing and
/// any repair already applied to the result; the finish reason, id, model and
/// logprobs come from the last step and the usage is the result's total.
/// Hosts that repair a result themselves (RFC-0035) convert it with this
/// afterwards.
///
/// `model_id` is the fallback for `ChatCompletion.model` when the response
/// carries no model id.
#[must_use]
pub fn generate_text_result_to_chat_completion(
    result: &GenerateTextResult,
    model_id: &str,
) -> ChatCompletion {
    crate::openai_output::text_result_to_chat_completion(result, model_id)
}

/// Stream text and return the result as a stream of OpenAI Chat Completion chunks.
///
/// This is the OpenAI-compatible equivalent of [`stream_text`]. Internally
/// it calls `stream_text`, then converts the `StreamPart` stream into a
/// `ChatCompletionChunk` stream via [`to_chat_completion_stream_with_identity`].
/// The chunks carry the provider's response id and model when the provider
/// reports them (RFC-0026 §4.4).
///
/// Works with **any** provider (OpenAI, Anthropic, Google, …) — the output is
/// always standard OpenAI Chat Completions streaming chunks.
///
/// Tool-call argument deltas are the provider's text, forwarded verbatim as it
/// arrives, so this stream does **not** reflect tool-call repair — aligned
/// with the AI SDK, which likewise never withholds input deltas. Use
/// [`generate_text_as_openai`] or the native `stream_text` when repaired calls
/// are required.
///
/// # Example
///
/// ```no_run
/// use aimux_core::prelude::*;
/// use aimux_provider::prelude::*;
/// use futures::StreamExt;
///
/// # async fn example(model: &dyn LanguageModel) -> Result<(), AiMuxError> {
/// let result = stream_text_as_openai(
///     model,
///     "Write a haiku about Rust.",
///     GenerateTextOptions::default(),
///     OpenAiStreamOptions::default(),
/// ).await?;
///
/// let mut stream = result.stream;
/// while let Some(chunk) = stream.next().await {
///     let chunk = chunk?;
///     if let Some(delta) = chunk.choices.first()
///         && let Some(content) = &delta.delta.content {
///         print!("{}", content);
///     }
/// }
/// # Ok(())
/// # }
/// ```
///
/// # Errors
///
/// Propagates any error from the underlying `stream_text` call.
pub async fn stream_text_as_openai(
    model: &dyn LanguageModel,
    prompt: impl Into<ModelPrompt>,
    options: GenerateTextOptions,
    stream_options: OpenAiStreamOptions,
) -> Result<ChatCompletionStream, AiMuxError> {
    let identity = ResponseIdentity::default();
    let result = stream_text(&identity.observe(model), prompt, options).await?;
    Ok(to_chat_completion_stream_with_identity(
        result.stream,
        model.model_id(),
        stream_options,
        identity,
    ))
}
