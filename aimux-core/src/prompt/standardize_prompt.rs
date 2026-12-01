use aimux_provider::error::AiMuxError;
use aimux_provider_utils::message::{ModelMessage, ModelPrompt};

/// Split a `ModelPrompt` into messages + optional instructions.
///
/// If the prompt is a plain string, it becomes a single user message.
/// If the prompt is messages, they are used as-is.
/// Instructions are passed through separately (they get prepended by
/// `convert_to_language_model_prompt`).
/// The AI SDK's `standardizePrompt` (`ai` `prompt/standardize-prompt.ts:34-112`)
/// for the prompt forms aimux takes.
///
/// - A text prompt becomes one user message (`:67-68`).
/// - An empty message list is rejected: `messages must not be empty`
///   (`:78-83`).
/// - `prompt` and `messages` cannot both be given and the messages match
///   the `ModelMessage` schema by construction (`ModelPrompt` is one or the
///   other, and parts are checked by role when they are parsed).
///
/// Not ported yet: upstream rejects system messages in the messages unless
/// `allowSystemInMessages` is set (`:85-96`), and accepts system messages as
/// `instructions` (`:55-65`). The bindings, CLI and web tool still send
/// system messages in the messages, and `instructions` is a string here.
///
/// # Errors
///
/// `InvalidPrompt` when there are no messages.
pub(crate) fn standardize_prompt(
    prompt: ModelPrompt,
    instructions: Option<&str>,
) -> Result<(Vec<ModelMessage>, Option<&str>), AiMuxError> {
    let (messages, instructions) = split_prompt(prompt, instructions);
    if messages.is_empty() {
        return Err(AiMuxError::invalid_prompt("messages must not be empty"));
    }
    Ok((messages, instructions))
}

pub(crate) fn split_prompt(
    prompt: ModelPrompt,
    instructions: Option<&str>,
) -> (Vec<ModelMessage>, Option<&str>) {
    match prompt {
        ModelPrompt::Text(text) => (vec![ModelMessage::user(text)], instructions),
        ModelPrompt::Messages(msgs) => (msgs, instructions),
    }
}
