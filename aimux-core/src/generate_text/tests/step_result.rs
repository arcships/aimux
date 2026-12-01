use super::super::step_result::{OutputChunkTimingStats, StepResultPerformance, tokens_per_second};
use super::super::usage::LanguageModelUsage;

/// stream-language-model-call.ts:866-889: nearest-rank percentiles
/// (`sorted[ceil(p * n) - 1]`) and the arithmetic mean.
#[test]
fn chunk_timing_stats_use_nearest_rank_percentiles() {
    assert_eq!(OutputChunkTimingStats::from_gaps(&[]), None);
    let stats = OutputChunkTimingStats::from_gaps(&[30.0, 10.0, 20.0, 40.0]).unwrap();
    assert_eq!(
        stats,
        OutputChunkTimingStats {
            min: 10.0,
            p10: 10.0,
            median: 20.0,
            avg: 25.0,
            p90: 40.0,
            max: 40.0,
        }
    );
}

/// calculate-tokens-per-second.ts: `1000 * (tokens ?? 0) / durationMs`,
/// 0 when not finite.
#[test]
fn tokens_per_second_is_zero_when_not_finite() {
    assert_eq!(tokens_per_second(Some(50), 500.0), 100.0);
    assert_eq!(tokens_per_second(Some(5), 0.0), 0.0);
    assert_eq!(tokens_per_second(None, 0.0), 0.0);
    assert_eq!(tokens_per_second(None, 10.0), 0.0);
}

/// generate-text.ts:1382-1401: a generated (non-streamed) step has no
/// first-output timing, so the streaming-only rates are absent.
#[test]
fn generated_step_performance_has_no_streaming_rates() {
    let usage = LanguageModelUsage {
        input_tokens: Some(10),
        output_tokens: Some(20),
        ..LanguageModelUsage::default()
    };
    let performance = StepResultPerformance::new(&usage, 1000.0, 1200.0, None, &[]);
    assert_eq!(performance.effective_output_tokens_per_second, 20.0);
    assert_eq!(performance.effective_total_tokens_per_second, 30.0);
    assert_eq!(performance.output_tokens_per_second, None);
    assert_eq!(performance.input_tokens_per_second, None);
    assert_eq!(performance.step_time_ms, 1200.0);
    assert_eq!(performance.time_between_output_chunks_ms, None);

    // stream-language-model-call.ts:597-616
    let streamed = StepResultPerformance::new(&usage, 1000.0, 1000.0, Some(200.0), &[5.0]);
    assert_eq!(streamed.output_tokens_per_second, Some(25.0));
    assert_eq!(streamed.input_tokens_per_second, Some(50.0));
}
