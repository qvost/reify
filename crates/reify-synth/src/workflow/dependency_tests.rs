//! Differential oracle retains the pre-reuse dependency loop.
use super::*;
use reify_core::domain::ResourceType;
use std::cell::RefCell;

#[derive(Default, Debug, PartialEq, Eq)]
struct Walks {
    nodes: usize,
    roots: Vec<usize>,
}

thread_local! {
    static WALKS: RefCell<Walks> = RefCell::new(Walks::default());
}

pub(super) fn record_response_visit(value: &Value, depth: usize) {
    WALKS.with(|walks| {
        let mut walks = walks.borrow_mut();
        walks.nodes += 1;
        if depth == 0 {
            walks.roots.push(value as *const Value as usize);
        }
    });
}

fn measured<T>(run: impl FnOnce() -> T) -> (T, Walks) {
    WALKS.with(|walks| *walks.borrow_mut() = Walks::default());
    let result = run();
    (
        result,
        WALKS.with(|walks| std::mem::take(&mut *walks.borrow_mut())),
    )
}

fn reference_dependencies(
    previous: &[CapturedStep<'_>],
    next: &CapturedStep<'_>,
) -> Result<Option<Dependencies>, ReifyError> {
    let request = request_fields(next)?;
    let mut result = Dependencies::new();
    for field in request {
        let mut matches = Vec::new();
        for (index, step) in previous.iter().enumerate() {
            if step.frame.url.origin() != next.frame.url.origin() {
                continue;
            }
            let Some(body) = &step.frame.response_body else {
                continue;
            };
            let mut response = Vec::new();
            collect_response_leaves(body, "$".into(), Vec::new(), 0, &mut response)?;
            matches.extend(response.into_iter().filter_map(|leaf| {
                let score = relationship_score(&leaf.names, &field.names);
                (same_observed_value(&leaf.value, &field.value) && score > 0)
                    .then_some((score, index, leaf.path))
            }));
        }
        let best = matches.iter().map(|(score, _, _)| *score).max();
        let best_matches: Vec<_> = matches
            .into_iter()
            .filter(|(score, _, _)| Some(*score) == best)
            .collect();
        if let [(_, source, path)] = best_matches.as_slice()
            && !result.contains_key(&field.target)
        {
            result.insert(field.target, (*source, path.clone()));
        }
    }
    Ok((!result.is_empty()).then_some(result))
}

fn frame(path: &str, request: Option<Value>, response: Option<Value>) -> CapturedFrame {
    CapturedFrame {
        id: uuid::Uuid::nil(),
        url: format!("https://example.test{path}").parse().unwrap(),
        method: if request.is_some() { "POST" } else { "GET" }.into(),
        request_headers: std::collections::HashMap::from([(
            "content-type".into(),
            "application/json".into(),
        )]),
        request_body: request,
        status_code: 200,
        response_headers: std::collections::HashMap::from([(
            "content-type".into(),
            "application/json".into(),
        )]),
        response_body: response,
        timestamp: chrono::DateTime::from_timestamp(0, 0).unwrap(),
        resource_type: ResourceType::Fetch,
    }
}

fn tool(frame: &CapturedFrame, name: &str) -> CompiledTool {
    let clusters = crate::cluster::cluster_frames(std::slice::from_ref(frame));
    crate::compiler::compile(&clusters[0], &Default::default(), name.into()).unwrap()
}

fn outcome(
    result: Result<Option<Dependencies>, ReifyError>,
) -> Result<Option<Dependencies>, String> {
    result.map_err(|error| error.to_string())
}

#[test]
fn response_walks_are_reused_per_prior_step_with_identical_dependencies() {
    let source = frame(
        "/source",
        None,
        Some(json!({"items":[{"id":7,"code":"RF7"}]})),
    );
    let mut other = frame("/other", None, Some(json!({"id":7})));
    other.url = "https://other.test/other".parse().unwrap();
    let absent = frame("/absent", None, None);
    // An empty leaf vector must also be cached.
    let empty = frame("/empty", None, Some(json!({"ignored":[true,null]})));
    let next = frame(
        "/next",
        Some(json!({"item_id":"7","code":"RF7","missing":"x"})),
        Some(json!({"ok":true})),
    );
    let frames = [source, other, absent, empty];
    let tools: Vec<_> = frames
        .iter()
        .enumerate()
        .map(|(i, f)| tool(f, &format!("source_{i}")))
        .collect();
    let next_tool = tool(&next, "next");
    let previous: Vec<_> = frames
        .iter()
        .zip(&tools)
        .map(|(frame, tool)| CapturedStep { frame, tool })
        .collect();
    let next = CapturedStep {
        frame: &next,
        tool: &next_tool,
    };
    let fields = request_fields(&next).unwrap().len();
    assert_eq!(fields, 3);
    let (expected, old_walks) = measured(|| outcome(reference_dependencies(&previous, &next)));
    let (actual, new_walks) = measured(|| outcome(dependencies(&previous, &next)));
    assert_eq!(actual, expected);
    assert_eq!(actual.unwrap().unwrap().len(), 2);
    assert_eq!(new_walks.roots.len(), 2);
    assert_eq!(new_walks.nodes, 9);
    assert_eq!(old_walks.nodes, 27);
    assert_eq!(old_walks.nodes, fields * new_walks.nodes);
    assert_eq!(old_walks.roots, new_walks.roots.repeat(fields));
}

#[test]
fn differential_matching_preserves_ambiguity_names_values_and_bounds() {
    let mut deep = json!(7);
    for _ in 0..66 {
        deep = json!({"nested":deep});
    }
    let mut bounded = json!({"id":7});
    for _ in 0..62 {
        bounded = json!({"nested":bounded});
    }
    let long_key = "x".repeat(1024);
    for response in [
        json!({"id":7,"other":{"id":7}}),
        json!({"items":[{"id":7},{"id":8}],"itemId":"7","label":false}),
        json!({"a/b~c":{"item-id":7},"雪":{"code":"RF7"}}),
        json!({"unrelated":7,"id":null,"code":true}),
        json!({"id":7,"tooDeep":deep,"tooLong":{(long_key):7},"atLimit":bounded}),
        json!([]),
    ] {
        let source = frame("/source", None, Some(response));
        let source_tool = tool(&source, "source");
        let mut duplicate = source.clone();
        duplicate.url = "https://example.test/duplicate".parse().unwrap();
        let duplicate_tool = tool(&duplicate, "duplicate");
        for request in [
            json!({"item_id":"7","code":"RF7"}),
            json!({"item_id":7,"code":7}),
            json!({"item_id":"07"}),
        ] {
            let next = frame("/next", Some(request), Some(json!({"ok":true})));
            let next_tool = tool(&next, "next");
            let next = CapturedStep {
                frame: &next,
                tool: &next_tool,
            };
            for count in [1, 2] {
                let previous = [
                    CapturedStep {
                        frame: &source,
                        tool: &source_tool,
                    },
                    CapturedStep {
                        frame: &duplicate,
                        tool: &duplicate_tool,
                    },
                ];
                assert_eq!(
                    outcome(dependencies(&previous[..count], &next)),
                    outcome(reference_dependencies(&previous[..count], &next))
                );
            }
        }
    }
}

#[test]
fn no_request_fields_do_not_walk_prior_responses() {
    let source = frame("/source", None, Some(json!({"id":7})));
    let source_tool = tool(&source, "source");
    let next = frame("/next", None, Some(json!({"ok":true})));
    let next_tool = tool(&next, "next");
    let previous = [CapturedStep {
        frame: &source,
        tool: &source_tool,
    }];
    let next = CapturedStep {
        frame: &next,
        tool: &next_tool,
    };
    let (actual, walks) = measured(|| outcome(dependencies(&previous, &next)));
    assert_eq!(actual, outcome(reference_dependencies(&previous, &next)));
    assert_eq!(walks, Walks::default());
}

#[test]
fn compiled_plan_schema_and_provenance_match_reference_dependencies() {
    let mut frames = [
        frame(
            "/source",
            None,
            Some(json!({"items":[{"id":"7","code":"RF7"}]})),
        ),
        frame(
            "/next",
            Some(json!({"item_id":"7","code":"RF7","title":"captured title"})),
            Some(json!({"saved":true})),
        ),
    ];
    frames[1].timestamp += chrono::Duration::seconds(1);
    let tools = [tool(&frames[0], "source"), tool(&frames[1], "next")];
    let chain: Vec<_> = frames
        .iter()
        .zip(&tools)
        .map(|(frame, tool)| CapturedStep { frame, tool })
        .collect();
    let expected_edges = reference_dependencies(&chain[..1], &chain[1])
        .unwrap()
        .unwrap();
    let actual_edges = dependencies(&chain[..1], &chain[1]).unwrap().unwrap();
    let expected = compile_captured_chain(&chain, &[expected_edges], &tools)
        .unwrap()
        .unwrap();
    let actual = compile_captured_chain(&chain, &[actual_edges], &tools)
        .unwrap()
        .unwrap();
    assert_eq!(actual, expected);
    assert_eq!(
        serde_json::to_vec(&actual).unwrap(),
        serde_json::to_vec(&expected).unwrap()
    );
    assert_eq!(
        synthesize_captured(&frames, &tools).unwrap(),
        vec![expected]
    );
    let prepared = PreparedTool::new(&actual).unwrap();
    prepared
        .validate_arguments(&json!({"next":{"body":{"title":"fresh title"}}}))
        .unwrap();
    let pipeline = prepared.pipeline().unwrap();
    let arguments = pipeline
        .arguments(
            1,
            &json!({"next":{"body":{"title":"fresh title"}}}),
            &[json!({"items":[{"id":"fresh-id","code":"fresh-code"}]})],
        )
        .unwrap();
    assert_eq!(
        arguments,
        json!({"body":{"item_id":"fresh-id","code":"fresh-code","title":"fresh title"}})
    );
}

#[test]
fn path_and_repeated_query_fields_keep_reference_binding_order() {
    let source = frame("/source", None, Some(json!({"id":7,"code":"RF7"})));
    let source_tool = tool(&source, "source");
    let next = frame(
        "/items/7?code=RF7&code=OTHER&item_id=7",
        None,
        Some(json!({"ok":true})),
    );
    let next_tool = tool(&next, "next");
    let previous = [CapturedStep {
        frame: &source,
        tool: &source_tool,
    }];
    let next = CapturedStep {
        frame: &next,
        tool: &next_tool,
    };
    assert_eq!(request_fields(&next).unwrap().len(), 4);
    let (expected, old_walks) = measured(|| outcome(reference_dependencies(&previous, &next)));
    let (actual, new_walks) = measured(|| outcome(dependencies(&previous, &next)));
    assert_eq!(actual, expected);
    assert_eq!(actual.unwrap().unwrap().len(), 3);
    assert_eq!(new_walks.roots.len(), 1);
    assert_eq!(new_walks.nodes, 3);
    assert_eq!(old_walks.nodes, 12);
    assert_eq!(old_walks.nodes, 4 * new_walks.nodes);
}
