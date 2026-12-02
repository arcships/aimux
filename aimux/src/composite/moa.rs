//! `MoaModel` — Mixture-of-Agents single-fanout aggregation (RFC-0022).
//!
//! Reference models run in parallel (non-streaming) → their text outputs are
//! spliced into the aggregator prompt → the aggregator runs and its output is
//! returned. This all happens inside a single `do_generate` / `do_stream`,
//! with **no agent loop**. `MoaModel` implements [`LanguageModel`], so it drops
//! into `generate_text` / `stream_text` and every binding unchanged.
//!
//! See [`crate::composite`] for the shared skeleton (`ChildModel`, `add_usage`,
//! `build_aggregator_prompt`).

use std::sync::Mutex;

use async_trait::async_trait;
use futures::{StreamExt, future::join_all};
use serde::Deserialize;

use crate::composite::{
    ChildModel, add_usage, build_aggregator_prompt, child_max_retries, extract_text, step_scope,
};
use crate::retry;
use aimux_provider::error::AiMuxError;
use aimux_provider::language_model::LanguageModel;
use aimux_provider::options::CallOptions;
use aimux_provider::result::{GenerateResult, StreamResult};
use aimux_provider::stream_part::StreamPart;
use aimux_provider::types::{Usage, Warning};
use aimux_provider_utils::DiagnosticScope;

/// Reference-failure policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum MoaFailMode {
    /// Drop a failed reference + emit a `Warning::Other`; keep going (default).
    #[default]
    BestEffort,
    /// Fail the whole call as soon as any reference errors.
    FailFast,
}

/// MoA configuration, camelCase JSON with every field optional. Unknown keys
/// are rejected, so aimux 0.5's `fail_mode` is an error naming it rather than
/// the default policy.
#[derive(Debug, Clone, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MoaConfig {
    /// `provider()` value (default `"moa"`).
    #[serde(default = "default_moa_provider")]
    pub provider_name: String,
    /// `model_id()` value (default `"moa"`).
    #[serde(default = "default_moa_provider")]
    pub model_id: String,
    /// Optional aggregator system instruction prepended to the reference user
    /// message. `None` uses a built-in default.
    #[serde(default)]
    pub aggregator_instructions: Option<String>,
    /// Strip `tools` / `tool_choice` from reference calls so references stay
    /// cheap (Hermes: references don't carry tool schemas). Default `true`.
    #[serde(default = "default_strip_reference_tools")]
    pub strip_reference_tools: bool,
    /// Reference-failure policy.
    #[serde(default)]
    pub fail_mode: MoaFailMode,
}

fn default_moa_provider() -> String {
    "moa".into()
}

fn default_strip_reference_tools() -> bool {
    true
}

// Manual `Default`: `strip_reference_tools` must default to `true` (a derived
// Default would give `false`, contradicting the documented behavior).
impl Default for MoaConfig {
    fn default() -> Self {
        Self {
            provider_name: "moa".into(),
            model_id: "moa".into(),
            aggregator_instructions: None,
            strip_reference_tools: true,
            fail_mode: MoaFailMode::BestEffort,
        }
    }
}

/// Mixture-of-Agents single-fanout aggregation model.
///
/// References fan out in parallel (non-streaming) → outputs are spliced into
/// the aggregator prompt → the aggregator produces the final result. One
/// `generate_text` / `stream_text` call, no agent loop.
pub struct MoaModel {
    references: Vec<ChildModel>,
    aggregator: ChildModel,
    config: MoaConfig,
}

impl MoaModel {
    pub fn new(references: Vec<ChildModel>, aggregator: ChildModel, config: MoaConfig) -> Self {
        Self {
            references,
            aggregator,
            config,
        }
    }

    /// Build reference call options from the user's options. When
    /// `strip_reference_tools` is set, `tools` is cleared and `tool_choice` is
    /// cleared so references don't carry tool schemas.
    pub(super) fn reference_options(&self, options: &CallOptions) -> CallOptions {
        let mut o = options.clone();
        if self.config.strip_reference_tools {
            o.tools = None;
            o.tool_choice = None;
        }
        o
    }

    /// The diagnostic scope of the aggregator step.
    fn aggregator_scope(&self) -> Option<DiagnosticScope> {
        step_scope(
            format!(
                "moa.aggregator:{}/{}",
                self.aggregator.provider(),
                self.aggregator.model_id()
            ),
            self.aggregator.as_ref(),
        )
    }

    /// Fan out references in parallel (non-streaming), accumulate usage, and
    /// collect `(model_id, text)` for the successful ones. Failures are handled
    /// per `fail_mode`. Returns the reference texts, accumulated usage, and any
    /// drop warnings. Errors if all references fail (and references were
    /// configured).
    async fn run_references_nonstream(
        &self,
        options: &CallOptions,
    ) -> Result<(Vec<(String, String)>, Usage, Vec<Warning>), AiMuxError> {
        if self.references.is_empty() {
            return Ok((Vec::new(), Usage::default(), Vec::new()));
        }
        let ref_opts = self.reference_options(options);
        let results =
            join_all(self.references.iter().enumerate().map(|(i, m)| {
                let scope = step_scope(
                    format!("moa.ref[{i}]:{}/{}", m.provider(), m.model_id()),
                    m.as_ref(),
                );
                let ref_opts = &ref_opts;
                let retries =
                    retry::prepare_retries(child_max_retries(), ref_opts.abort_signal.clone());
                async move {
                    DiagnosticScope::scope(scope, retries.retry(|| m.do_generate(ref_opts))).await
                }
            }))
            .await;

        let mut usage = Usage::default();
        let mut warnings = Vec::new();
        let mut texts: Vec<(String, String)> = Vec::new();
        for (i, r) in results.into_iter().enumerate() {
            match r {
                Ok(res) => {
                    usage = add_usage(usage, &res.usage);
                    let mid = res
                        .response
                        .as_ref()
                        .and_then(|response| response.model_id.clone())
                        .unwrap_or_else(|| format!("ref-{i}"));
                    texts.push((mid, extract_text(&res.content)));
                }
                Err(e) => {
                    if self.config.fail_mode == MoaFailMode::FailFast {
                        return Err(e);
                    }
                    warnings.push(Warning::Other {
                        message: format!("moa reference {i} failed: {e}"),
                    });
                }
            }
        }
        if texts.is_empty() {
            return Err(AiMuxError::other("moa: all reference models failed"));
        }
        Ok((texts, usage, warnings))
    }
}

#[async_trait]
impl LanguageModel for MoaModel {
    fn provider(&self) -> &str {
        &self.config.provider_name
    }

    fn model_id(&self) -> &str {
        &self.config.model_id
    }

    async fn do_generate(&self, options: &CallOptions) -> Result<GenerateResult, AiMuxError> {
        // 1. Fan out references (non-streaming).
        let (texts, ref_usage, warnings) = self.run_references_nonstream(options).await?;

        // 2. Build the aggregator prompt + options.
        let agg_prompt = build_aggregator_prompt(
            &options.prompt,
            self.config.aggregator_instructions.as_deref(),
            &texts,
        );
        let mut agg_opts = options.clone();
        agg_opts.prompt = agg_prompt;

        // 3. Run the aggregator.
        let retries = retry::prepare_retries(child_max_retries(), agg_opts.abort_signal.clone());
        let scope = self.aggregator_scope();
        let mut agg = DiagnosticScope::scope(
            scope,
            retries.retry(|| self.aggregator.do_generate(&agg_opts)),
        )
        .await?;

        // 4. Fold reference usage + drop warnings into the aggregator result.
        agg.usage = add_usage(agg.usage, &ref_usage);
        agg.warnings.extend(warnings);
        Ok(agg)
    }

    async fn do_stream(&self, options: &CallOptions) -> Result<StreamResult, AiMuxError> {
        // 1. Fan out references (non-streaming, blocking until done — MoA
        //    inherent latency). Errors surface as `Err` from `do_stream`.
        let (texts, ref_usage, drop_warnings) = self.run_references_nonstream(options).await?;

        // 2. Aggregator prompt + options.
        let agg_prompt = build_aggregator_prompt(
            &options.prompt,
            self.config.aggregator_instructions.as_deref(),
            &texts,
        );
        let mut agg_opts = options.clone();
        agg_opts.prompt = agg_prompt;

        // 3. Aggregator streams; we emit our own StreamStart and add reference
        //    usage onto its Finish. We swallow the aggregator's StreamStart
        //    (we've already emitted ours).
        let retries = retry::prepare_retries(child_max_retries(), agg_opts.abort_signal.clone());
        let scope = self.aggregator_scope();
        let winning_scope = Mutex::new(scope.clone());
        let agg = DiagnosticScope::scope(
            scope,
            retries.retry(|| {
                if let Some(current) = DiagnosticScope::current() {
                    *winning_scope
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(current);
                }
                self.aggregator.do_stream(&agg_opts)
            }),
        )
        .await?;
        let stream_scope = winning_scope
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut agg_stream = DiagnosticScope::scope_stream(stream_scope, agg.stream);

        let stream = async_stream::stream! {
            yield Ok(StreamPart::StreamStart { warnings: drop_warnings });
            while let Some(part) = agg_stream.next().await {
                match part {
                    Ok(StreamPart::StreamStart { .. }) => { /* swallow */ }
                    Ok(StreamPart::Finish { finish_reason, usage, provider_metadata }) => {
                        yield Ok(StreamPart::Finish {
                            finish_reason,
                            usage: add_usage(usage, &ref_usage),
                            provider_metadata,
                        });
                    }
                    Ok(other) => yield Ok(other),
                    Err(e) => {
                        let recoverable = e.is_recoverable_stream_error();
                        yield Err(e);
                        if !recoverable {
                            // A transport/Core failure is terminal. Retrying or
                            // replaying the synthesized aggregator request after
                            // output has escaped would duplicate visible data.
                            break;
                        }
                    }
                }
            }
        };

        // RFC-0022 §3.4: return None for request/response. The
        // aggregator's request body is a synthesized prompt (references
        // spliced in), not the user's original — exposing it would mislead
        // cache probing (RFC-0015 fingerprinting).
        Ok(StreamResult {
            stream: Box::pin(stream),
            request: None,
            response: None,
        })
    }
}
