//! Repeatable schema properties, independent of payload ordering and JSON syntax.
use reify_synth::schema;
use serde_json::{Value, json};

fn next(state: &mut u64) -> usize {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state as usize
}
fn value(state: &mut u64, depth: usize) -> Value {
    let kind = next(state) % if depth == 0 { 6 } else { 8 };
    match kind {
        0 => Value::Null,
        1 => json!(next(state).is_multiple_of(2)),
        2 => json!(next(state) as i64),
        3 => json!(u64::MAX),
        4 => json!((next(state) % 10000) as f64 / 7.0),
        5 => {
            const STRINGS: &[&str] = &[
                "",
                "\0\r\n\"",
                "世界🦀",
                "2026-11-27",
                "2026-02-30",
                "a@example.test",
                "a..b@example.test",
                "https://example.test/",
                "ordinary",
                "=?base64??=",
            ];
            json!(STRINGS[next(state) % STRINGS.len()])
        }
        6 => Value::Array(
            (0..next(state) % 4)
                .map(|_| value(state, depth - 1))
                .collect(),
        ),
        _ => {
            const KEYS: &[&str] = &["", "items", "type", "required", "__proto__", "/~\0", "世界"];
            Value::Object(
                (0..next(state) % 4)
                    .map(|_| {
                        (
                            KEYS[next(state) % KEYS.len()].to_owned(),
                            value(state, depth - 1),
                        )
                    })
                    .collect(),
            )
        }
    }
}

#[test]
fn generated_json_joins_accept_all_observations_and_ignore_permutations() {
    for seed in 1..=256_u64 {
        let mut state = seed;
        let mut samples: Vec<_> = (0..1 + next(&mut state) % 8)
            .map(|_| value(&mut state, 5))
            .collect();
        let schema = schema::induce(&samples).unwrap();
        jsonschema::meta::validate(&schema).unwrap();
        let validator = jsonschema::options()
            .should_validate_formats(true)
            .build(&schema)
            .unwrap();
        for sample in &samples {
            assert!(
                validator.is_valid(sample),
                "seed {seed}: {schema} rejects {sample}"
            );
        }
        samples.reverse();
        assert_eq!(schema, schema::induce(&samples).unwrap(), "seed {seed}");
        samples.rotate_left(1);
        assert_eq!(schema, schema::induce(&samples).unwrap(), "seed {seed}");
        samples.extend(samples.clone());
        assert_eq!(schema, schema::induce(&samples).unwrap(), "seed {seed}");
        assert_eq!(
            schema,
            schema::induce_refs(&samples.iter().collect::<Vec<_>>()).unwrap()
        );
    }
}

#[test]
fn heterogeneous_partitions_have_stable_order_and_no_loss_of_types() {
    let samples = [
        json!([]),
        json!(true),
        Value::Null,
        json!(u64::MAX),
        json!({}),
        json!("ordinary"),
    ];
    assert_eq!(
        schema::induce(&samples).unwrap(),
        json!({"anyOf":[
            {"type":"array","items":{}}, {"type":"boolean"}, {"type":"null"},
            {"type":"integer"}, {"type":"object","additionalProperties":false,"properties":{},"required":[]},
            {"type":"string"}
        ]})
    );
}

#[test]
fn in_memory_nesting_widens_at_the_documented_depth() {
    for object in [false, true] {
        let mut sample = json!("leaf");
        for _ in 0..128 {
            sample = if object {
                json!({"child":sample})
            } else {
                json!([sample])
            };
        }
        let schema = schema::induce(&[sample]).unwrap();
        let mut level = &schema;
        for _ in 0..64 {
            level = if object {
                &level["properties"]["child"]
            } else {
                &level["items"]
            };
        }
        assert_eq!(level, &json!({}));
    }
}

#[test]
fn adversarial_format_candidates_never_reject_their_own_samples() {
    for text in [
        "2026-02-30",
        "2026-11-27",
        "0000-01-01",
        "2026-11-27T23:59:60Z",
        "2026-11-27t12:00:00z",
        "mailto:a@example.test",
        "https://[::1]/🦀",
        "a@-example.test",
        "a..b@example.test",
        "a@example.test.",
        "\0https://example.test",
        "foo:\nbar",
        "🦀@example.test",
        "550e8400-e29b-41d4-a716-446655440000",
    ] {
        let sample = json!(text);
        let schema = schema::induce_refs(&[&sample, &sample]).unwrap();
        let validator = jsonschema::options()
            .should_validate_formats(true)
            .build(&schema)
            .unwrap();
        assert!(validator.is_valid(&sample), "{schema} rejects {sample}");
        let ordinary = json!("ordinary");
        let mixed = schema::induce_refs(&[&sample, &ordinary]).unwrap();
        assert_eq!(mixed, json!({"type":"string"}));
    }
}
