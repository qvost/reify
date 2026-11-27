//! Checked local schema/synthesis fixture. Timings exclude equality/validation.
//! The same source runs on either side of the fallible-induction API change.
use reify_core::{
    ReifyError,
    domain::{AuthContext, CapturedFrame, ResourceType, Target},
};
use reify_synth::{SynthEngine, schema};
use serde_json::{Value, json};
use std::{collections::HashMap, hint::black_box, time::Instant};

trait SchemaResult {
    fn checked(self) -> Result<Value, ReifyError>;
}
impl SchemaResult for Value {
    fn checked(self) -> Result<Value, ReifyError> {
        Ok(self)
    }
}
impl SchemaResult for Result<Value, ReifyError> {
    fn checked(self) -> Result<Value, ReifyError> {
        self
    }
}

fn stats(mut times: Vec<u128>) -> Value {
    times.sort_unstable();
    json!({"operations":times.len(),"mean_ns":times.iter().sum::<u128>() / times.len() as u128,
        "p50_ns":times[times.len()/2],"p95_ns":times[times.len()*95/100]})
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let iterations: usize = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "1000".into())
        .parse()?;
    if iterations == 0 || iterations > 1_000_000 {
        return Err("iterations must be between 1 and 1,000,000".into());
    }
    let samples: Vec<Value> = (0..12).map(|sample| {
        let fields = (0..16).map(|field| (format!("field_{field}"), json!({
            "label":format!("item-{sample}-{field}"), "date":"2026-11-27",
            "values":[null, true, sample * field, "ordinary"],
            "nested":{"count":field,"optional":if sample % 2 == 0 {json!("present")} else {Value::Null}}
        }))).collect();
        Value::Object(fields)
    }).collect();
    let expected = schema::induce(&samples).checked()?;
    let validator = jsonschema::options()
        .should_validate_formats(true)
        .build(&expected)?;
    for sample in &samples {
        if !validator.is_valid(sample) {
            return Err("inference rejected an observed sample".into());
        }
    }
    let target = Target::new("https://fixture.example/", Some("search items".into()))?;
    let frames: Vec<_> = samples
        .iter()
        .enumerate()
        .map(|(i, body)| -> Result<_, Box<dyn std::error::Error>> {
            Ok(CapturedFrame {
                id: uuid::Uuid::from_u128(i as u128 + 1),
                url: target.url.join(&format!("api/items/search/{i}?limit=10"))?,
                method: "POST".into(),
                request_headers: HashMap::from([(
                    "content-type".into(),
                    "application/json".into(),
                )]),
                request_body: Some(body.clone()),
                status_code: 200,
                response_headers: HashMap::from([(
                    "content-type".into(),
                    "application/json".into(),
                )]),
                response_body: Some(json!({"items":[{"id":i}]})),
                timestamp: chrono::DateTime::from_timestamp(0, 0).ok_or("fixture clock")?,
                resource_type: ResourceType::Fetch,
            })
        })
        .collect::<Result<_, _>>()?;
    let auth = AuthContext::default();
    let engine = SynthEngine::new();
    let expected_tools = engine.synthesize(&target, &frames, &auth)?.tools;
    if expected_tools.len() != 1
        || expected_tools[0].definition.input_schema["properties"]["body"] != expected
    {
        return Err("synthesis did not compile the expected real request body schema".into());
    }
    let mut inference = Vec::with_capacity(iterations);
    let mut synthesis = Vec::with_capacity(iterations);
    for _ in 0..iterations {
        let start = Instant::now();
        let actual = schema::induce(black_box(&samples)).checked()?;
        inference.push(start.elapsed().as_nanos());
        if black_box(actual) != expected {
            return Err("inference output changed".into());
        }
        let start = Instant::now();
        let actual = engine.synthesize(black_box(&target), black_box(&frames), &auth)?;
        synthesis.push(start.elapsed().as_nanos());
        if black_box(actual.tools) != expected_tools {
            return Err("synthesis output changed".into());
        }
    }
    println!(
        "{}",
        json!({"fixture":"nested-json-request-v1","samples":samples.len(),
        "sample_bytes":serde_json::to_vec(&samples)?.len(),"errors":0,
        "schema_digest":blake3::hash(&serde_json::to_vec(&expected)?).to_hex().to_string(),
        "tools_digest":blake3::hash(&serde_json::to_vec(&expected_tools)?).to_hex().to_string(),
        "induction":stats(inference),"synthesis":stats(synthesis)})
    );
    Ok(())
}
