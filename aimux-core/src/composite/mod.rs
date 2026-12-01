//! Composite-model shared infrastructure (RFC-0021 / RFC-0022).
//!
//! A *composite model* implements [`LanguageModel`] by composing one or more
//! child models. The two concrete composite models are:
//!
//! - [`crate::router::RouterModel`] (RFC-0021): route to one child + fallback.
//! - [`crate::moa::MoaModel`] (RFC-0022): fan-out to all references + aggregate.
//!
//! This module holds the pieces both share:
//! - [`ChildModel`] — the child-handle shape (`Arc<dyn LanguageModel>`).
//! - `step_context` — the recording context of one child step.
//! - `child_max_retries` — the operation's retry count for a child call.
//! - `add_usage` — per-field `Usage` accumulation.
//! - `extract_text` — pull text out of a `GenerateContent` list.
//! - `build_aggregator_prompt` — assemble the MoA aggregator prompt.
//!
//! See [`crate::trace::layer::TraceLayer`] for the established decorator pattern
//! (`inner: Arc<dyn LanguageModel>` implementing `LanguageModel`); composite
//! models follow the same shape.

use std::sync::Arc;

use crate::operation::OperationSettings;
use crate::recording::RecordingContext;
use aimux_provider::language_model::LanguageModel;
use aimux_provider::language_model_message::{LanguageModelMessage, LanguageModelPrompt};
use aimux_provider::result::GenerateContent;
use aimux_provider::types::{InputTokenUsage, OutputTokenUsage, Usage};

/// Composite-model child handle. `Arc` (not `Box`) so children are `Clone`,
/// match the FFI/Node registry shape, and stay alive after a child handle is
/// dropped (shared by registry + composite).
pub type ChildModel = Arc<dyn LanguageModel>;

/// The recording context of one composite child step (Router child, MoA
/// reference or aggregator): a child of the current context labeled `step`,
/// so the child's exchanges and retry attempts are recorded as their own step
/// instead of blending into the parent operation's. The child call runs in
/// [`RecordingContext::scope`] of it. `None` when nothing is recorded.
pub(crate) fn step_context(step: impl Into<String>) -> Option<RecordingContext> {
    RecordingContext::current().map(|context| context.child(step))
}

/// The retry count of a child call: the `max_retries` of the operation the
/// composite runs in ([`OperationSettings::current`]). `None` outside an
/// operation, or when the operation sets none, retries twice, the AI SDK
/// default.
pub(crate) fn child_max_retries() -> Option<u32> {
    OperationSettings::current().and_then(|settings| settings.max_retries)
}

/// Add two `Usage` values field-by-field. `Usage::raw` (provider-opaque) is
/// dropped — summing raw maps across providers is meaningless.
///
/// Each usage detail field is `Option<u32>`; `None` is treated as zero so a
/// child that doesn't report a breakdown doesn't erase the other child's data.
#[must_use]
pub(crate) fn add_usage(a: Usage, b: &Usage) -> Usage {
    Usage {
        input_tokens: InputTokenUsage {
            total: opt_add(a.input_tokens.total, b.input_tokens.total),
            no_cache: opt_add(a.input_tokens.no_cache, b.input_tokens.no_cache),
            cache_read: opt_add(a.input_tokens.cache_read, b.input_tokens.cache_read),
            cache_write: opt_add(a.input_tokens.cache_write, b.input_tokens.cache_write),
        },
        output_tokens: OutputTokenUsage {
            total: opt_add(a.output_tokens.total, b.output_tokens.total),
            text: opt_add(a.output_tokens.text, b.output_tokens.text),
            reasoning: opt_add(a.output_tokens.reasoning, b.output_tokens.reasoning),
        },
        raw: None,
    }
}

fn opt_add(a: Option<u32>, b: Option<u32>) -> Option<u32> {
    match (a, b) {
        (None, None) => None,
        (Some(x), None) => Some(x),
        (None, Some(y)) => Some(y),
        (Some(x), Some(y)) => Some(x + y),
    }
}

/// Extract concatenated text from a `GenerateContent` list. Only `Text` parts
/// are kept; `Reasoning` / `ToolCall` / `Source` / `File` are dropped (MoA
/// thin version — references contribute analysis text, not tool calls).
#[must_use]
pub(crate) fn extract_text(content: &[GenerateContent]) -> String {
    let mut out = String::new();
    for c in content {
        if let GenerateContent::Text { text, .. } = c {
            out.push_str(text);
        }
    }
    out
}

/// Build the aggregator prompt for MoA: the original prompt verbatim, with one
/// extra `Role::User` message appended that carries the aggregation instruction
/// and the reference responses under `## {model_id}` headings.
///
/// `instructions` is the (optional) aggregator system instruction prepended to
/// the user message; when `None`, a default aggregation instruction is used.
/// The reference list may be empty — in that case the aggregator just runs the
/// original prompt (degenerates to a single-model call).
#[must_use]
pub(crate) fn build_aggregator_prompt(
    prompt: &LanguageModelPrompt,
    instructions: Option<&str>,
    references: &[(String, String)],
) -> LanguageModelPrompt {
    // Original messages, cloned verbatim.
    let mut out: LanguageModelPrompt = prompt.to_vec();

    // With no references, append nothing — the aggregator just runs the
    // original prompt (degenerate MoA = single model). Injecting an empty
    // "Reference model responses" heading would confuse the aggregator and
    // waste tokens.
    if references.is_empty() {
        return out;
    }

    let instruction = instructions.unwrap_or(
        "You are an aggregation assistant. Synthesize the reference model \
         responses below into a single high-quality answer. Resolve conflicts \
         by preferring the most accurate reasoning; do not mention the \
         reference models unless asked.",
    );

    let mut body = String::new();
    body.push_str(instruction);
    body.push_str("\n\n# Reference model responses\n");
    for (model_id, text) in references {
        body.push_str("\n## ");
        body.push_str(model_id);
        body.push('\n');
        body.push_str(text);
        body.push('\n');
    }

    out.push(LanguageModelMessage::user_text(body));
    out
}

pub mod moa;
pub mod router;

#[cfg(test)]
mod tests;
