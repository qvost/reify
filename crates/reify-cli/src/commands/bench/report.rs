use super::{
    CliError, Configuration, failure,
    fixture::{Counts, LabelledInput},
};
use crate::args::BenchFormat;
use reify_probe::ProbeDiagnostics;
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
    pub mount: Mount,
    pub warm: Vec<Sample>,
    pub discovery_context: Context,
    pub input_schema: Value,
    pub schema_score: SchemaScore,
    pub work: Work,
}
impl Measurement {
    pub fn new(
        mount: Mount,
        warm: Vec<Sample>,
        discovery_context: Context,
        input_schema: Value,
        cases: &[LabelledInput],
        work: Work,
    ) -> Result<Self, CliError> {
        let schema_score = classify(&input_schema, cases)?;
        Ok(Self {
            mount,
            warm,
            discovery_context,
            input_schema,
            schema_score,
            work,
        })
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Readiness {
    StartupInclusive,
    PooledBrowserFreshContext,
    NoBrowser,
}
impl Readiness {
    fn label(self) -> &'static str {
        match self {
            Self::StartupInclusive => "Startup-inclusive",
            Self::PooledBrowserFreshContext => "Pooled browser, fresh context",
            Self::NoBrowser => "No browser",
        }
    }
}
#[derive(Serialize)]
pub(super) struct Mount {
    pub elapsed_ns: u64,
    pub readiness: Readiness,
    pub browser_work: ProbeDiagnostics,
}
impl Mount {
    pub fn new(elapsed_ns: u64, browser_work: ProbeDiagnostics) -> Self {
        let readiness = if browser_work.browser_launches > 0 {
            Readiness::StartupInclusive
        } else if browser_work.browser_reuses > 0 {
            Readiness::PooledBrowserFreshContext
        } else {
            Readiness::NoBrowser
        };
        Self {
            elapsed_ns,
            readiness,
            browser_work,
        }
    }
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
    pub mount_ns: ReadinessSummary,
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
pub(super) struct ReadinessSummary {
    pub startup_inclusive: Option<Statistics>,
    pub pooled_browser_fresh_context: Option<Statistics>,
    pub no_browser: Option<Statistics>,
}
impl ReadinessSummary {
    fn get(&self, readiness: Readiness) -> Option<&Statistics> {
        match readiness {
            Readiness::StartupInclusive => self.startup_inclusive.as_ref(),
            Readiness::PooledBrowserFreshContext => self.pooled_browser_fresh_context.as_ref(),
            Readiness::NoBrowser => self.no_browser.as_ref(),
        }
    }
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
            let mut startup = Vec::new();
            let mut pooled = Vec::new();
            let mut no_browser = Vec::new();
            let mut warm = Vec::new();
            let mut tokens = Vec::new();
            let mut schema_counts = Classification::default();
            let mut timed = 0;
            let mut warmup = 0;
            let mut discovery = 0;
            for measurement in measurements {
                match measurement.mount.readiness {
                    Readiness::StartupInclusive => &mut startup,
                    Readiness::PooledBrowserFreshContext => &mut pooled,
                    Readiness::NoBrowser => &mut no_browser,
                }
                .push(measurement.mount.elapsed_ns);
                warm.extend(measurement.warm.iter().map(|sample| sample.elapsed_ns));
                tokens.push(measurement.discovery_context.tokens as u64);
                schema_counts.add(measurement.schema_score.counts);
                timed += measurement.work.timed_api_calls;
                warmup += measurement.work.warmup_api_calls;
                discovery += measurement.work.discovery_api_calls;
            }
            Ok(LaneSummary {
                mount_ns: ReadinessSummary {
                    startup_inclusive: (!startup.is_empty())
                        .then(|| statistics(&startup))
                        .transpose()?,
                    pooled_browser_fresh_context: (!pooled.is_empty())
                        .then(|| statistics(&pooled))
                        .transpose()?,
                    no_browser: (!no_browser.is_empty())
                        .then(|| statistics(&no_browser))
                        .transpose()?,
                },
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
            "# Reify reproducible benchmark\n\nReport format {}. Scenario `{}`; fixture BLAKE3 `{}`.\n\n{}; {}/{}; Reify {}; debug assertions {}; {} logical CPUs.\n\nChromium sandbox requested for both sides: `{}`. This records launch policy, not runtime attestation.\n\n{} paired trials, {} checked warm calls per trial, {} ms pacing outside timing. Percentiles use nearest rank (ceil(p * n) - 1). Readiness groups perform different work; no startup speed ratio is implied.\n\n## Mount readiness\n\n| Readiness | Reify count | Reify p50 ms | Reify p95 ms | Reify min to max ms | Browser count | Browser p50 ms | Browser p95 ms | Browser min to max ms |\n| --- | ---: | ---: | ---: | --- | ---: | ---: | ---: | --- |\n",
            self.format_version,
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
            self.configuration.chromium_sandbox_requested,
            self.configuration.iterations,
            self.configuration.warm_calls,
            self.configuration.pace_ms,
        );
        for readiness in [
            Readiness::StartupInclusive,
            Readiness::PooledBrowserFreshContext,
            Readiness::NoBrowser,
        ] {
            let cells = |lane: &LaneSummary| match lane.mount_ns.get(readiness) {
                Some(stats) => format!(
                    "{} | {} | {} | {} to {}",
                    stats.count,
                    ms(stats.p50),
                    ms(stats.p95),
                    ms(stats.min),
                    ms(stats.max)
                ),
                None => "0 | n/a | n/a | n/a".into(),
            };
            text.push_str(&format!(
                "| {} | {} | {} |\n",
                readiness.label(),
                cells(r),
                cells(b)
            ));
        }
        text.push_str(&format!(
            "\n## Warm calls and quality\n\n| Metric | Reify HTTP MCP | Chromium form / DOM constraints |\n| --- | ---: | ---: |\n| Warm p50 (ms) | {} | {} |\n| Warm p95 (ms) | {} | {} |\n| Warm min to max (ms) | {} to {} | {} to {} |\n| Discovery context tokens, median | {} | {} |\n| Context tokens, min to max | {} to {} | {} to {} |\n| Input schema classification accuracy | {} | {} |\n| False accepts / false rejects | {} / {} | {} / {} |\n| Checked timed upstream calls | {} | {} |\n| Checked warmup upstream calls | {} | {} |\n| Discovery upstream calls | {} | {} |\n| Errors | 0 | 0 |\n\n## Paired trials\n\n| Trial | First side | Reify readiness | Reify mount ms | Browser readiness | Browser mount ms | Reify warm p50 ms | Browser warm p50 ms |\n| --- | --- | --- | ---: | --- | ---: | ---: | ---: |\n",
            ms(r.warm_ns.p50), ms(b.warm_ns.p50),
            ms(r.warm_ns.p95), ms(b.warm_ns.p95),
            ms(r.warm_ns.min), ms(r.warm_ns.max), ms(b.warm_ns.min), ms(b.warm_ns.max),
            r.discovery_context_tokens.p50, b.discovery_context_tokens.p50,
            r.discovery_context_tokens.min, r.discovery_context_tokens.max,
            b.discovery_context_tokens.min, b.discovery_context_tokens.max,
            score(r), score(b),
            r.schema_counts.false_positive, r.schema_counts.false_negative,
            b.schema_counts.false_positive, b.schema_counts.false_negative,
            r.checked_timed_calls, b.checked_timed_calls,
            r.checked_warmup_calls, b.checked_warmup_calls,
            r.discovery_api_calls, b.discovery_api_calls,
        ));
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
                "| {} | {} | {} | {} | {} | {} | {} | {} |\n",
                trial.iteration,
                trial.order[0],
                trial.reify.mount.readiness.label(),
                ms(trial.reify.mount.elapsed_ns),
                trial.browser.mount.readiness.label(),
                ms(trial.browser.mount.elapsed_ns),
                ms(rw.p50),
                ms(bw.p50)
            ));
        }
        text.push_str("\n## Scope and interpretation\n\n");
        for scope in &self.scopes {
            text.push_str(&format!("- {scope}\n"));
        }
        text.push_str("\nJSON retains every raw sample, complete token input, hashes, schemas, labelled cases, classification outcomes, environment, browser acquisitions, and work counters. Oversized contexts and imperfect schema classifications remain measured quality results. Any failed request, incorrect result, missing upstream work, or failed cleanup aborts the command without a successful report.\n");
        Ok(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn measurement(elapsed_ns: u64, browser_work: ProbeDiagnostics) -> Measurement {
        let tokenizer = tiktoken_rs::cl100k_base().unwrap();
        let cases = super::super::fixture::labelled_inputs().unwrap();
        Measurement::new(
            Mount::new(elapsed_ns, browser_work),
            vec![Sample {
                query: "checked".into(),
                elapsed_ns: 7,
                response_blake3: "checked".into(),
                response_bytes: 1,
                completed_upstream_calls: 1,
            }],
            Context::new(
                "test tools JSON",
                json!([{
                    "name":"search", "description":"extra context ".repeat(400), "inputSchema":{}
                }])
                .to_string(),
                &tokenizer,
            ),
            json!({}),
            &cases,
            Work {
                discovery_api_calls: 2,
                warmup_api_calls: 1,
                timed_api_calls: 1,
                final_counts: Counts {
                    pages: 2,
                    api_requests: 4,
                    api_successes: 4,
                    api_errors: 0,
                },
            },
        )
        .unwrap()
    }

    #[test]
    fn readiness_distributions_keep_counts_values_and_quantiles_separate() {
        let trials: Vec<_> = [1000, 40, 10, 30, 20, 5]
            .into_iter()
            .enumerate()
            .map(|(i, elapsed)| {
                let work = match i {
                    0 => ProbeDiagnostics {
                        browser_launches: 1,
                        browser_reuses: 1,
                    },
                    5 => ProbeDiagnostics::default(),
                    _ => ProbeDiagnostics {
                        browser_launches: 0,
                        browser_reuses: 1,
                    },
                };
                Trial {
                    iteration: i as u16 + 1,
                    order: ["reify", "browser"],
                    reify: measurement(elapsed, work),
                    browser: measurement(
                        (i as u64 + 1) * 100,
                        ProbeDiagnostics {
                            browser_launches: 1,
                            browser_reuses: 0,
                        },
                    ),
                }
            })
            .collect();
        assert_eq!(trials[0].reify.mount.readiness, Readiness::StartupInclusive);
        let summary = Summary::from_trials(&trials).unwrap();
        let startup = summary.reify.mount_ns.startup_inclusive.as_ref().unwrap();
        assert_eq!(
            (
                startup.count,
                startup.min,
                startup.max,
                startup.p50,
                startup.p95
            ),
            (1, 1000, 1000, 1000, 1000)
        );
        let pooled = summary
            .reify
            .mount_ns
            .pooled_browser_fresh_context
            .as_ref()
            .unwrap();
        assert_eq!(
            (pooled.count, pooled.min, pooled.max, pooled.p50, pooled.p95),
            (4, 10, 40, 20, 40)
        );
        assert_eq!(pooled.mean, 25.0);
        let no_browser = summary.reify.mount_ns.no_browser.as_ref().unwrap();
        assert_eq!((no_browser.count, no_browser.p50), (1, 5));
        let baseline = summary.browser.mount_ns.startup_inclusive.as_ref().unwrap();
        assert_eq!(
            (
                baseline.count,
                baseline.min,
                baseline.max,
                baseline.p50,
                baseline.p95
            ),
            (6, 100, 600, 300, 600)
        );
        assert!(
            summary
                .browser
                .mount_ns
                .pooled_browser_fresh_context
                .is_none()
        );
        assert!(summary.browser.mount_ns.no_browser.is_none());
        assert_eq!(summary.reify.warm_ns.count, 6);
    }

    #[test]
    fn measurement_collection_retains_oversized_context_and_imperfect_quality_on_both_lanes() {
        let trials = vec![Trial {
            iteration: 1,
            order: ["reify", "browser"],
            reify: measurement(
                17,
                ProbeDiagnostics {
                    browser_launches: 1,
                    browser_reuses: 0,
                },
            ),
            browser: measurement(
                23,
                ProbeDiagnostics {
                    browser_launches: 1,
                    browser_reuses: 0,
                },
            ),
        }];
        let expected_tokens = trials[0].reify.discovery_context.tokens;
        assert!(expected_tokens >= 280);
        let summary = Summary::from_trials(&trials).unwrap();
        let report = Report {
            format_version: 2,
            status: "complete",
            scenario: "catalog-v1",
            fixture_blake3: "test".into(),
            harness_blake3: "test".into(),
            cargo_lock_blake3: "test".into(),
            environment: Environment {
                reify_version: "test",
                started_at_utc: "test".into(),
                os: "test",
                architecture: "test",
                logical_cpus: None,
                debug_assertions: true,
                chromium: "test".into(),
                load_average_at_start: None,
                load_average_at_end: None,
            },
            configuration: Configuration {
                iterations: 1,
                warm_calls: 1,
                pace_ms: 0,
                operation_timeout_ms: 1000,
                warm_browser_pool_reuse: true,
                chromium_sandbox_requested: "enabled",
            },
            scopes: Vec::new(),
            schema_cases: super::super::fixture::labelled_inputs().unwrap(),
            trials,
            summary,
        };
        let json: Value = serde_json::from_str(&report.render(BenchFormat::Json).unwrap()).unwrap();
        assert_eq!(
            json["configuration"]["chromium_sandbox_requested"],
            "enabled"
        );
        for lane in ["reify", "browser"] {
            assert_eq!(
                json["trials"][0][lane]["discovery_context"]["tokens"],
                expected_tokens
            );
            assert_eq!(
                json["trials"][0][lane]["schema_score"]["cases"]
                    .as_array()
                    .unwrap()
                    .len(),
                20
            );
            assert_eq!(json["summary"][lane]["schema_accuracy"], 0.5);
            assert_eq!(json["summary"][lane]["schema_counts"]["false_positive"], 10);
            assert_eq!(
                json["summary"][lane]["discovery_context_tokens"]["p50"],
                expected_tokens
            );
        }
        let markdown = report.render(BenchFormat::Markdown).unwrap();
        assert!(markdown.contains("Chromium sandbox requested for both sides: `enabled`"));
        assert!(markdown.contains("50.0% (10/20)"));
        assert!(markdown.contains(&format!(
            "| Discovery context tokens, median | {expected_tokens} | {expected_tokens} |"
        )));
        assert!(markdown.contains(
            "| Pooled browser, fresh context | 0 | n/a | n/a | n/a | 0 | n/a | n/a | n/a |"
        ));
        assert!(!markdown.contains("Cold"));
    }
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
