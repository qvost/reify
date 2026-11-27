use base64::{Engine, engine::general_purpose::STANDARD};
use reify_core::domain::{AuthContext, CapturedFrame, ResourceType, Target, grpc_web::Format};
use reify_probe::protocol::{decode_request, decode_response};
use serde_json::{Value, json};
use std::collections::HashMap;

fn headers(mime: &str) -> HashMap<String, String> {
    HashMap::from([("content-type".into(), mime.into())])
}
#[test]
fn binary_browser_entries_and_text_flushes_survive_capture_and_synthesis() {
    for text in [false, true] {
        for json_mode in [false, true] {
            let format = Format {
                text,
                json: json_mode,
            };
            let expected = if json_mode {
                json!({"id":7,"active":true})
            } else {
                json!({"fields":[{"number":1,"wireType":0,"value":"18446744073709551615"},{"number":2,"wireType":2,"value":"AP+A"}]})
            };
            let bytes = format.encode_request(&expected).unwrap();
            let request = json!({"postData":"lossy fallback must not be used","postDataEntries":bytes.chunks(3).map(|part|json!({"bytes":STANDARD.encode(part)})).collect::<Vec<_>>()});
            let request_body = decode_request(&request, &headers(format.content_type()))
                .unwrap()
                .unwrap();
            assert_eq!(request_body, expected);
            let mut raw_format = format;
            raw_format.text = false;
            let mut response = raw_format.encode_request(&expected).unwrap();
            let trailer = b"grpc-status: 0\r\n";
            response.push(128);
            response.extend_from_slice(&(trailer.len() as u32).to_be_bytes());
            response.extend_from_slice(trailer);
            if text {
                response = response
                    .chunks(7)
                    .map(|part| STANDARD.encode(part))
                    .collect::<String>()
                    .into_bytes();
            }
            let response_body = decode_response(
                &json!({"body":STANDARD.encode(response),"base64Encoded":true}),
                &headers(format.content_type()),
            )
            .unwrap();
            assert_eq!(response_body["messages"], json!([expected]));
            let target = Target::new("https://example.com", None).unwrap();
            let frame = CapturedFrame {
                id: uuid::Uuid::new_v4(),
                url: "https://example.com/catalog.BookService/GetBook"
                    .parse()
                    .unwrap(),
                method: "POST".into(),
                request_headers: headers(format.content_type()),
                request_body: Some(request_body),
                status_code: 200,
                response_headers: headers(format.content_type()),
                response_body: Some(response_body),
                timestamp: chrono::Utc::now(),
                resource_type: ResourceType::Other,
            };
            assert!(reify_probe::filter::is_api(&frame, format.content_type()));
            let tools = reify_synth::SynthEngine::new()
                .synthesize(&target, &[frame], &AuthContext::default())
                .unwrap()
                .tools;
            assert!(
                tools[0]
                    .definition
                    .metadata
                    .as_ref()
                    .unwrap()
                    .tags
                    .contains(&"grpc_web".into())
            );
            let rendered =
                reify_synth::compiler::render(&tools[0], &json!({"body":expected})).unwrap();
            assert_eq!(
                format
                    .encode_request(rendered.body.as_ref().unwrap())
                    .unwrap(),
                bytes
            );
        }
    }
}
#[test]
fn raw_graphql_and_graphql_sse_are_decoded() {
    assert_eq!(
        decode_request(
            &json!({"postData":"query Catalog { books { id } }"}),
            &headers("application/graphql")
        )
        .unwrap(),
        Some(json!({"query":"query Catalog { books { id } }"}))
    );
    let response=decode_response(&json!({"body":"event: next\ndata: {\"data\":{\"bookChanged\":{\"id\":\"7\"}}}\n\nevent: complete\n\n"}),&headers("text/event-stream")).unwrap();
    assert_eq!(response["messages"][0]["data"]["bookChanged"]["id"], "7");
}
#[test]
fn unavailable_and_malformed_browser_bytes_do_not_become_replayable_bodies() {
    for request in [
        json!({"hasPostData":true}),
        json!({"postDataEntries":[{}]}),
        json!({"postDataEntries":[{"bytes":"%%%%"}]}),
        json!({"postDataEntries":false}),
        json!({"postData":"AAAAAQU="}),
    ] {
        assert!(decode_request(&request, &headers("application/grpc-web-text")).is_err());
    }
    assert!(
        decode_response(
            &json!({"body":"%%%","base64Encoded":true}),
            &headers("application/grpc-web")
        )
        .is_err()
    );
    assert!(
        decode_request(
            &json!({"postData":"x".repeat(1024*1024+1)}),
            &headers("application/json")
        )
        .is_err()
    );
    assert_eq!(
        decode_request(&json!({}), &headers("application/json")).unwrap(),
        None
    );
    let _: Value = serde_json::from_str(include_str!(
        "../../../tests/fixtures/graphql-introspection.json"
    ))
    .unwrap();
}
