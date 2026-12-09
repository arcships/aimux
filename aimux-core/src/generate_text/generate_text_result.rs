//! Result type for `generate_text` and consumed `stream_text`.

use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

use super::content_part::{ContentPart, GeneratedFile, ReasoningPart, TypedToolResult};
#[cfg(doc)]
use super::options::GenerateTextOptions;
use super::output::Output;
use super::step_result::{StepResponse, StepResult};
use super::tool_call::ToolCall;
use super::usage::{LanguageModelUsage, add_language_model_usage};
use aimux_provider::error::AiMuxError;
use aimux_provider::result::Source;
use aimux_provider::shared::RequestInfo;
use aimux_provider::types::{FinishReasonUnified, ProviderMetadata, Warning};
use aimux_provider_utils::message::ModelMessage;

/// Result of `generate_text` and of a consumed `stream_text`: the AI SDK's
/// `GenerateTextResult` (ai@7.0.127 `generate-text/generate-text-result.ts`).
///
/// It stores the steps, the usage summed over them and the parsed output, as
/// `DefaultGenerateTextResult` does (`generate-text.ts:1691-1808`); every
/// other value is derived from the steps by an accessor. The wire form carries
/// `steps`, `totalUsage`, optional `output` (when explicitly parsed), and
/// optional `outputParsed: false` (when no output was generated).
#[derive(Debug, Clone, Deserialize)]
#[serde(try_from = "GenerateTextResultFacts")]
#[derive(JsonSchema)]
#[schemars(schema_with = "text_result_schema")]
pub struct GenerateTextResult {
    steps: Vec<StepResult>,
    total_usage: LanguageModelUsage,
    output: OutputState,
}

/// The output of a result.
#[derive(Debug, Clone)]
pub(crate) enum OutputState {
    /// Parsed by the default text output, which is implicit on the wire.
    PlainText(Value),
    /// Parsed by an explicit output specification.
    Parsed(Value),
    /// Not parsed: `generate_text` parses only a final step that finished
    /// with `stop`, or with text and not with tool calls
    /// (`generate-text.ts:1599-1612`).
    NotParsed,
    /// Parsing a streamed final step failed. Only reading the output fails,
    /// as only `StreamTextResult.output` rejects upstream
    /// (`stream-text.ts:3419-3439`).
    Failed(AiMuxError),
}

impl GenerateTextResult {
    /// Aggregate the steps of a call with the usage summed over them
    /// (`generate-text.ts:1526-1544`).
    pub(crate) fn from_steps(steps: Vec<StepResult>, output: OutputState) -> Self {
        let total_usage = steps
            .iter()
            .fold(LanguageModelUsage::default(), |total, step| {
                add_language_model_usage(&total, &step.usage)
            });
        Self::with_total_usage(steps, total_usage, output)
    }

    pub(super) fn with_total_usage(
        steps: Vec<StepResult>,
        total_usage: LanguageModelUsage,
        output: OutputState,
    ) -> Self {
        assert!(!steps.is_empty(), "a text result has at least one step");
        Self {
            steps,
            total_usage,
            output,
        }
    }

    /// Every step of the call, in order. Aimux runs one step per call.
    #[must_use]
    pub fn steps(&self) -> &[StepResult] {
        &self.steps
    }

    /// The last step.
    #[must_use]
    pub fn final_step(&self) -> &StepResult {
        self.steps
            .last()
            .expect("a text result has at least one step")
    }

    /// The content of every step.
    #[must_use]
    pub fn content(&self) -> Vec<&ContentPart> {
        self.steps.iter().flat_map(|step| &step.content).collect()
    }

    /// The text of the last step.
    #[must_use]
    pub fn text(&self) -> String {
        self.final_step().text()
    }

    /// The reasoning of the last step in output form.
    #[deprecated(note = "use `final_step().reasoning()`, as the AI SDK deprecates \
                         `GenerateTextResult.reasoning` for `finalStep.reasoning`")]
    #[must_use]
    pub fn reasoning(&self) -> Vec<ReasoningPart> {
        self.final_step().reasoning_outputs()
    }

    /// The reasoning text of the last step, `None` when it is empty.
    #[deprecated(
        note = "use `final_step().reasoning_text()`, as the AI SDK deprecates \
                         `GenerateTextResult.reasoningText` for `finalStep.reasoningText`"
    )]
    #[must_use]
    pub fn reasoning_text(&self) -> Option<String> {
        self.final_step().reasoning_text()
    }

    /// The files of every step.
    #[must_use]
    pub fn files(&self) -> Vec<&GeneratedFile> {
        self.steps.iter().flat_map(StepResult::files).collect()
    }

    /// The sources of every step.
    #[must_use]
    pub fn sources(&self) -> Vec<&Source> {
        self.steps.iter().flat_map(StepResult::sources).collect()
    }

    /// The tool calls of every step.
    #[must_use]
    pub fn tool_calls(&self) -> Vec<&ToolCall> {
        self.steps.iter().flat_map(StepResult::tool_calls).collect()
    }

    /// The tool calls of tools known in advance, from every step.
    #[must_use]
    pub fn static_tool_calls(&self) -> Vec<&ToolCall> {
        self.steps
            .iter()
            .flat_map(StepResult::static_tool_calls)
            .collect()
    }

    /// The tool calls of dynamic tools, from every step.
    #[must_use]
    pub fn dynamic_tool_calls(&self) -> Vec<&ToolCall> {
        self.steps
            .iter()
            .flat_map(StepResult::dynamic_tool_calls)
            .collect()
    }

    /// The tool results of every step.
    #[must_use]
    pub fn tool_results(&self) -> Vec<&TypedToolResult> {
        self.steps
            .iter()
            .flat_map(StepResult::tool_results)
            .collect()
    }

    /// The tool results of tools known in advance, from every step.
    #[must_use]
    pub fn static_tool_results(&self) -> Vec<&TypedToolResult> {
        self.steps
            .iter()
            .flat_map(StepResult::static_tool_results)
            .collect()
    }

    /// The tool results of dynamic tools, from every step.
    #[must_use]
    pub fn dynamic_tool_results(&self) -> Vec<&TypedToolResult> {
        self.steps
            .iter()
            .flat_map(StepResult::dynamic_tool_results)
            .collect()
    }

    /// Why the last step finished.
    #[must_use]
    pub fn finish_reason(&self) -> FinishReasonUnified {
        self.final_step().finish_reason
    }

    /// The provider's own finish reason of the last step.
    #[must_use]
    pub fn raw_finish_reason(&self) -> Option<&str> {
        self.final_step().raw_finish_reason.as_deref()
    }

    /// The usage summed over every step.
    #[must_use]
    pub fn usage(&self) -> &LanguageModelUsage {
        &self.total_usage
    }

    /// The usage summed over every step.
    #[deprecated(note = "use `usage()`, as the AI SDK deprecates \
                         `GenerateTextResult.totalUsage` for `usage`")]
    #[must_use]
    pub fn total_usage(&self) -> &LanguageModelUsage {
        &self.total_usage
    }

    /// The warnings of every step.
    #[must_use]
    pub fn warnings(&self) -> Vec<&Warning> {
        self.steps.iter().flat_map(|step| &step.warnings).collect()
    }

    /// The request of the last step.
    #[deprecated(note = "use `final_step().request`, as the AI SDK deprecates \
                         `GenerateTextResult.request` for `finalStep.request`")]
    #[must_use]
    pub fn request(&self) -> &RequestInfo {
        &self.final_step().request
    }

    /// The response of the last step.
    #[deprecated(note = "use `final_step().response`, as the AI SDK deprecates \
                         `GenerateTextResult.response` for `finalStep.response`")]
    #[must_use]
    pub fn response(&self) -> &StepResponse {
        &self.final_step().response
    }

    /// The response messages of every step, ready to append to the prompt of
    /// the next call.
    #[must_use]
    pub fn response_messages(&self) -> Vec<&ModelMessage> {
        self.steps
            .iter()
            .flat_map(|step| &step.response.messages)
            .collect()
    }

    /// The provider metadata of the last step.
    #[deprecated(
        note = "use `final_step().provider_metadata`, as the AI SDK deprecates \
                         `GenerateTextResult.providerMetadata` for `finalStep.providerMetadata`"
    )]
    #[must_use]
    pub fn provider_metadata(&self) -> Option<&ProviderMetadata> {
        self.final_step().provider_metadata.as_ref()
    }

    /// The output parsed by [`GenerateTextOptions::output`] (the text when
    /// no output is configured).
    ///
    /// # Errors
    ///
    /// `NoOutputGenerated` ("No output generated.", the AI SDK's
    /// `NoOutputGeneratedError`) when the output was not parsed; for a
    /// streamed result, the parse error when parsing failed.
    pub fn output(&self) -> Result<&Value, AiMuxError> {
        match &self.output {
            OutputState::Parsed(value) | OutputState::PlainText(value) => Ok(value),
            OutputState::NotParsed => Err(AiMuxError::no_output_generated("No output generated.")),
            OutputState::Failed(error) => Err(error.clone()),
        }
    }

    pub(crate) fn steps_mut(&mut self) -> &mut [StepResult] {
        &mut self.steps
    }
}

/// Facts shared by the output and input wire contracts.
#[derive(Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
struct GenerateTextResultWire<'a> {
    #[schemars(length(min = 1))]
    steps: &'a [StepResult],
    total_usage: &'a LanguageModelUsage,
    /// An explicit parsed output, including JSON `null`. When absent and
    /// `outputParsed` is not `false`, bindings expose the final step's text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("x-aimux-codec" = "presence"))]
    output: Option<&'a Value>,
    /// Present and `false` when no output was generated (for example, a final
    /// `tool-calls` step without an output spec). Omitted when an output was
    /// produced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    output_parsed: Option<bool>,
}

fn text_result_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
    GenerateTextResultWire::json_schema(generator)
}

impl Serialize for GenerateTextResult {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let (output, output_parsed) = match &self.output {
            OutputState::Parsed(value) => (Some(value), None),
            OutputState::PlainText(_) => (None, None),
            OutputState::NotParsed | OutputState::Failed(_) => (None, Some(false)),
        };
        GenerateTextResultWire {
            steps: &self.steps,
            total_usage: &self.total_usage,
            output,
            output_parsed,
        }
        .serialize(serializer)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GenerateTextResultFacts {
    steps: Vec<StepResult>,
    total_usage: LanguageModelUsage,
    #[serde(default, deserialize_with = "present_value")]
    output: Option<Value>,
    #[serde(default)]
    output_parsed: Option<bool>,
}

/// A present `output` is `Some`, JSON `null` included.
fn present_value<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(deserializer).map(Some)
}

impl TryFrom<GenerateTextResultFacts> for GenerateTextResult {
    type Error = String;

    fn try_from(facts: GenerateTextResultFacts) -> Result<Self, Self::Error> {
        let step = facts
            .steps
            .last()
            .ok_or("a text result has at least one step")?;
        let output = match (facts.output, facts.output_parsed) {
            (Some(_), Some(false)) => {
                return Err("a text result cannot carry output when outputParsed is false".into());
            }
            (Some(value), _) => OutputState::Parsed(value),
            (None, Some(false)) => OutputState::NotParsed,
            (None, _) => OutputState::PlainText(Value::String(step.text())),
        };
        Ok(Self::with_total_usage(
            facts.steps,
            facts.total_usage,
            output,
        ))
    }
}

/// Parse the output of a generated final step: only a step that finished with
/// `stop`, or with text and not with tool calls, is parsed, and a parse
/// failure fails the call (`generate-text.ts:1599-1612`).
pub(super) fn generate_output(
    step: &StepResult,
    output: Option<&Output>,
    structured_output_text: Option<&str>,
) -> Result<OutputState, AiMuxError> {
    let text = step.text();
    if step.finish_reason == FinishReasonUnified::Stop
        || (step.finish_reason != FinishReasonUnified::ToolCalls && !text.is_empty())
    {
        // A JSON output parses the provider's selected text when it supplies
        // one, without changing the step's text or content (`generate-text.ts:1631-1640`).
        let text_for_output = match output.map(Output::response_format) {
            Some(aimux_provider::options::ResponseFormat::Json { .. }) => {
                structured_output_text.unwrap_or(&text)
            }
            _ => &text,
        };
        match output {
            Some(spec) => spec
                .parse_complete_output(text_for_output)
                .map(OutputState::Parsed),
            None => Ok(OutputState::PlainText(Value::String(text))),
        }
    } else {
        Ok(OutputState::NotParsed)
    }
}

/// Parse the output of a streamed final step: always parsed, and a failure
/// only fails reading the output (`stream-text.ts:3419-3435`).
pub(super) fn stream_output(step: &StepResult, output: Option<&Output>) -> OutputState {
    let text = step.text();
    match output {
        Some(spec) => match spec.parse_complete_output(&text) {
            Ok(value) => OutputState::Parsed(value),
            Err(error) => OutputState::Failed(error),
        },
        None => OutputState::PlainText(Value::String(text)),
    }
}
