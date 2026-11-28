use super::{
    CliError, Configuration, failure,
    fixture::{Counts, LabelledInput},
};
use crate::args::BenchFormat;
use serde::Serialize;
use serde_json::Value;
use tiktoken_rs::CoreBPE;

#[derive(Serialize)]
pub(super) struct Report {
    pub format_version: u16,
    pub status: &'static str,
    pub scenario: &'static str,
    pub fixture_blake3: String,
    pub harness_blake3: String,
    pub cargo_lock_blake3: String,
    pub environment: Environment,
    pub configuration: Configuration,
    pub scopes: Vec<&'static str>,
    pub schema_cases: Vec<LabelledInput>,
    pub trials: Vec<Trial>,
    pub summary: Summary,
}
#[derive(Serialize)]
pub(super) struct Environment {
    pub reify_version: &'static str,
    pub started_at_utc: String,
    pub os: &'static str,
    pub architecture: &'static str,
    pub logical_cpus: Option<usize>,
    pub debug_assertions: bool,
    pub chromium: String,
    pub load_average_at_start: Option<String>,
    pub load_average_at_end: Option<String>,
}
#[derive(Serialize)]
pub(super) struct Trial {
    pub iteration: u16,
    pub order: [&'static str; 2],
    pub reify: Measurement,
    pub browser: Measurement,
}
#[derive(Serialize)]
pub(super) struct Measurement {
    pub cold_ns: u64,
    pub warm: Vec<Sample>,
    pub discovery_context: Context,
    pub input_schema: Value,
    pub schema_score: SchemaScore,
    pub work: Work,
}
#[derive(Serialize)]
pub(super) struct Sample {
    pub query: String,
    pub elapsed_ns: u64,
    pub response_blake3: String,
    pub response_bytes: usize,
    pub completed_upstream_calls: u64,
}
#[derive(Serialize)]
pub(super) struct Context {
    pub representation: &'static str,
    pub tokenizer: &'static str,
    pub bytes: usize,
    pub tokens: usize,
    pub blake3: String,
    pub text: String,
}
impl Context {
    pub fn new(representation: &'static str, text: String, tokenizer: &CoreBPE) -> Self {
        Self {
            representation,
            tokenizer: "cl100k_base/ordinary (tiktoken-rs 0.12.1)",
            bytes: text.len(),
            tokens: tokenizer.encode_ordinary(&text).len(),
            blake3: blake3::hash(text.as_bytes()).to_hex().to_string(),
            text,
        }
    }
}
#[derive(Serialize)]
pub(super) struct Work {
    pub discovery_api_calls: u64,
    pub warmup_api_calls: u64,
    pub timed_api_calls: u64,
    pub final_counts: Counts,
}
#[derive(Clone, Copy, Default, Serialize)]
pub(super) struct Classification {
    pub true_positive: usize,
    pub true_negative: usize,
    pub false_positive: usize,
    pub false_negative: usize,
}
impl Classification {
    pub(super) fn correct(&self) -> usize {
        self.true_positive + self.true_negative
    }
    pub(super) fn total(&self) -> usize {
        self.correct() + self.false_positive + self.false_negative
    }
    fn add(&mut self, other: Self) {
        self.true_positive += other.true_positive;
        self.true_negative += other.true_negative;
        self.false_positive += other.false_positive;
        self.false_negative += other.false_negative;
    }
}
#[derive(Serialize)]
pub(super) struct CaseOutcome {
    pub(super) name: String,
    pub(super) expected_accept: bool,
    pub(super) actual_accept: bool,
}
#[derive(Serialize)]
pub(super) struct SchemaScore {
    pub counts: Classification,
    pub accuracy: f64,
    pub cases: Vec<CaseOutcome>,
}
pub(super) fn classify(schema: &Value, cases: &[LabelledInput]) -> Result<SchemaScore, CliError> {
    if cases.is_empty() {
        return Err(failure("cannot score an empty schema corpus"));
    }
    let validator = jsonschema::validator_for(schema)
        .map_err(|error| failure(format!("benchmark received invalid input schema: {error}")))?;
    let mut counts = Classification::default();
    let mut outcomes = Vec::with_capacity(cases.len());
    for case in cases {
        let actual_accept = validator.is_valid(&case.arguments);
        match (case.accepted, actual_accept) {
            (true, true) => counts.true_positive += 1,
            (false, false) => counts.true_negative += 1,
            (false, true) => counts.false_positive += 1,
            (true, false) => counts.false_negative += 1,
        }
        outcomes.push(CaseOutcome {
            name: case.name.clone(),
            expected_accept: case.accepted,
            actual_accept,
        });
    }
    Ok(SchemaScore {
        counts,
        accuracy: counts.correct() as f64 / counts.total() as f64,
        cases: outcomes,
    })
}
#[derive(Serialize)]
pub(super) struct Statistics {
    pub count: usize,
    pub min: u64,
    pub max: u64,
    pub mean: f64,
    pub p50: u64,
    pub p95: u64,
}
pub(super) fn statistics(values: &[u64]) -> Result<Statistics, CliError> {
    let mut sorted = values.to_vec();
    sorted.sort_unstable();
    let min = *sorted
        .first()
        .ok_or_else(|| failure("benchmark has no completed samples"))?;
    let max = *sorted
        .last()
        .ok_or_else(|| failure("benchmark has no completed samples"))?;
    let rank = |percent: usize| -> Result<u64, CliError> {
        let index = sorted
            .len()
            .saturating_mul(percent)
            .div_ceil(100)
            .saturating_sub(1);
        sorted
            .get(index)
            .copied()
            .ok_or_else(|| failure("benchmark percentile rank is out of range"))
    };
    Ok(Statistics {
        count: sorted.len(),
        min,
        max,
        mean: sorted.iter().map(|value| *value as f64).sum::<f64>() / sorted.len() as f64,
        p50: rank(50)?,
        p95: rank(95)?,
    })
}
#[derive(Serialize)]
pub(super) struct LaneSummary {
    pub cold_ns: Statistics,
    pub warm_ns: Statistics,
    pub discovery_context_tokens: Statistics,
    pub schema_counts: Classification,
    pub schema_accuracy: f64,
    pub checked_timed_calls: u64,
    pub checked_warmup_calls: u64,
    pub discovery_api_calls: u64,
    pub errors: u64,
}
#[derive(Serialize)]
pub(super) struct Summary {
    pub reify: LaneSummary,
    pub browser: LaneSummary,
}
impl Summary {
    pub fn from_trials(trials: &[Trial]) -> Result<Self, CliError> {
        fn lane<'a>(
            measurements: impl Iterator<Item = &'a Measurement>,
        ) -> Result<LaneSummary, CliError> {
            let mut cold = Vec::new();
            let mut warm = Vec::new();
            let mut tokens = Vec::new();
            let mut schema_counts = Classification::default();
            let mut timed = 0;
            let mut warmup = 0;
            let mut discovery = 0;
            for measurement in measurements {
                cold.push(measurement.cold_ns);
                warm.extend(measurement.warm.iter().map(|sample| sample.elapsed_ns));
                tokens.push(measurement.discovery_context.tokens as u64);
                schema_counts.add(measurement.schema_score.counts);
                timed += measurement.work.timed_api_calls;
                warmup += measurement.work.warmup_api_calls;
                discovery += measurement.work.discovery_api_calls;
            }
            Ok(LaneSummary {
                cold_ns: statistics(&cold)?,
                warm_ns: statistics(&warm)?,
                discovery_context_tokens: statistics(&tokens)?,
                schema_counts,
                schema_accuracy: schema_counts.correct() as f64
                    / schema_counts.total().max(1) as f64,
                checked_timed_calls: timed,
                checked_warmup_calls: warmup,
                discovery_api_calls: discovery,
                errors: 0,
            })
        }
        Ok(Self {
            reify: lane(trials.iter().map(|trial| &trial.reify))?,
            browser: lane(trials.iter().map(|trial| &trial.browser))?,
        })
    }
}
impl Report {
    pub fn render(&self, format: BenchFormat) -> Result<String, CliError> {
        match format {
            BenchFormat::Json => Ok(format!("{}\n", serde_json::to_string_pretty(self)?)),
            BenchFormat::Markdown => self.markdown(),
        }
    }
    fn markdown(&self) -> Result<String, CliError> {
        let r = &self.summary.reify;
        let b = &self.summary.browser;
        let ms = |ns: u64| format!("{:.3}", ns as f64 / 1_000_000.0);
        let score = |lane: &LaneSummary| {
            format!(
                "{:.1}% ({}/{})",
                lane.schema_accuracy * 100.0,
                lane.schema_counts.correct(),
                lane.schema_counts.total()
            )
        };
        let mut text = format!(
            "# Reify reproducible benchmark\n\nScenario `{}`; fixture BLAKE3 `{}`.\n\n{}; {}/{}; Reify {}; debug assertions {}; {} logical CPUs.\n\n{} trials per side, {} checked warm calls per trial, {} ms pacing outside timing. Percentiles use nearest rank (ceil(p × n) − 1).\n\n| Metric | Reify HTTP MCP | Chromium form / DOM constraints |\n| --- | ---: | ---: |\n| Cold p50 (ms) | {} | {} |\n| Cold p95 (ms) | {} | {} |\n| Cold min–max (ms) | {}–{} | {}–{} |\n| Warm p50 (ms) | {} | {} |\n| Warm p95 (ms) | {} | {} |\n| Warm min–max (ms) | {}–{} | {}–{} |\n| Discovery context tokens, median | {} | {} |\n| Context tokens, min–max | {}–{} | {}–{} |\n| Input schema classification accuracy | {} | {} |\n| False accepts / false rejects | {} / {} | {} / {} |\n| Checked timed upstream calls | {} | {} |\n| Checked warmup upstream calls | {} | {} |\n| Discovery upstream calls | {} | {} |\n| Errors | 0 | 0 |\n\n## Independent trials\n\n| Trial | First side | Reify cold ms | Browser cold ms | Reify warm p50 ms | Browser warm p50 ms |\n| --- | --- | ---: | ---: | ---: | ---: |\n",
            self.scenario,
            self.fixture_blake3,
            self.environment.chromium,
            self.environment.os,
            self.environment.architecture,
            self.environment.reify_version,
            self.environment.debug_assertions,
            self.environment
                .logical_cpus
                .map(|n| n.to_string())
                .unwrap_or_else(|| "unknown".into()),
            self.configuration.iterations,
            self.configuration.warm_calls,
            self.configuration.pace_ms,
            ms(r.cold_ns.p50),
            ms(b.cold_ns.p50),
            ms(r.cold_ns.p95),
            ms(b.cold_ns.p95),
            ms(r.cold_ns.min),
            ms(r.cold_ns.max),
            ms(b.cold_ns.min),
            ms(b.cold_ns.max),
            ms(r.warm_ns.p50),
            ms(b.warm_ns.p50),
            ms(r.warm_ns.p95),
            ms(b.warm_ns.p95),
            ms(r.warm_ns.min),
            ms(r.warm_ns.max),
            ms(b.warm_ns.min),
            ms(b.warm_ns.max),
            r.discovery_context_tokens.p50,
            b.discovery_context_tokens.p50,
            r.discovery_context_tokens.min,
            r.discovery_context_tokens.max,
            b.discovery_context_tokens.min,
            b.discovery_context_tokens.max,
            score(r),
            score(b),
            r.schema_counts.false_positive,
            r.schema_counts.false_negative,
            b.schema_counts.false_positive,
            b.schema_counts.false_negative,
            r.checked_timed_calls,
            b.checked_timed_calls,
            r.checked_warmup_calls,
            b.checked_warmup_calls,
            r.discovery_api_calls,
            b.discovery_api_calls,
        );
        for trial in &self.trials {
            let rw = statistics(
                &trial
                    .reify
                    .warm
                    .iter()
                    .map(|sample| sample.elapsed_ns)
                    .collect::<Vec<_>>(),
            )?;
            let bw = statistics(
                &trial
                    .browser
                    .warm
                    .iter()
                    .map(|sample| sample.elapsed_ns)
                    .collect::<Vec<_>>(),
            )?;
            text.push_str(&format!(
                "| {} | {} | {} | {} | {} | {} |\n",
                trial.iteration,
                trial.order[0],
                ms(trial.reify.cold_ns),
                ms(trial.browser.cold_ns),
                ms(rw.p50),
                ms(bw.p50)
            ));
        }
        text.push_str("\n## Scope and interpretation\n\n");
        for scope in &self.scopes {
            text.push_str(&format!("- {scope}\n"));
        }
        text.push_str("\nJSON retains every raw sample, complete token input, hashes, schemas, labelled cases, classification outcomes, environment, and work counters. Any failed request, incorrect result, missing upstream work, or failed cleanup aborts the command without a successful report.\n");
        Ok(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn percentiles_are_nearest_rank_and_reject_empty_samples() {
        assert!(statistics(&[]).is_err());
        let one = statistics(&[17]).unwrap();
        assert_eq!((one.min, one.max, one.p50, one.p95), (17, 17, 17, 17));
        let values = [4, 1, 3, 2];
        let summary = statistics(&values).unwrap();
        assert_eq!(
            (summary.min, summary.max, summary.p50, summary.p95),
            (1, 4, 2, 4)
        );
        assert_eq!(summary.mean, 2.5);
        assert_eq!(values, [4, 1, 3, 2]);
        assert_eq!(
            statistics(&[u64::MAX, u64::MAX]).unwrap().mean,
            u64::MAX as f64
        );
    }
    #[test]
    fn classifier_reports_false_accepts_instead_of_training_fit() {
        let cases = super::super::fixture::labelled_inputs().unwrap();
        let score = classify(&json!({}), &cases).unwrap();
        assert_eq!(score.counts.true_positive, 10);
        assert_eq!(score.counts.false_positive, 10);
        assert_eq!(score.accuracy, 0.5);
        assert!(classify(&json!({"type":"nonsense"}), &cases).is_err());
        assert!(classify(&json!({}), &[]).is_err());
    }
    #[test]
    fn observed_search_form_constraints_classify_all_twenty_inputs() {
        let cases = super::super::fixture::labelled_inputs().unwrap();
        let schema = json!({
            "type":"object",
            "properties":{
                "q":{"type":"string","minLength":1,"maxLength":4096},
                "category":{"type":"string","enum":["all","science","arts"]}
            },
            "required":["q"],
            "additionalProperties":false
        });
        let score = classify(&schema, &cases).unwrap();
        assert_eq!(score.counts.correct(), 20);
        assert_eq!(score.counts.total(), 20);
        assert_eq!(score.counts.false_positive, 0);
        assert_eq!(score.counts.false_negative, 0);
    }

    #[test]
    fn bootstrap_schema_remains_under_a_small_token_budget() {
        let tokenizer = tiktoken_rs::cl100k_base().unwrap();
        let tool = reify_server::handler::meta_tool();
        let json = tool.to_mcp_json().unwrap();
        let context = Context::new("bootstrap tool", json.get().to_owned(), &tokenizer);
        assert!(context.tokens < 120, "{} tokens", context.tokens);
        let value: Value = serde_json::from_str(json.get()).unwrap();
        assert_eq!(
            value["inputSchema"]["properties"]["workflow"]["type"],
            "object"
        );
        assert!(
            value["description"]
                .as_str()
                .unwrap()
                .contains("reify://schemas/workflow-recipe")
        );
    }
    #[test]
    fn real_tokenizer_retains_exact_unicode_and_special_token_inputs() {
        let tokenizer = tiktoken_rs::cl100k_base().unwrap();
        let context = Context::new("test", "hello world".into(), &tokenizer);
        assert_eq!(context.tokens, 2);
        let text = "कला 猫 🌍 <|endoftext|>";
        let context = Context::new("test", text.into(), &tokenizer);
        assert_eq!(context.text, text);
        assert_eq!(context.bytes, text.len());
        assert!(context.tokens > 0);
        assert_eq!(
            context.blake3,
            blake3::hash(text.as_bytes()).to_hex().to_string()
        );
    }
}
