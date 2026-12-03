//! Explicit remote-gateway cache reuse over the modern stateless MCP envelope.
use crate::{CliError, failure};
use reify_core::mcp::{McpRequest, PROTOCOL_VERSION, RequestId, encode_header_value};
use serde_json::{Value, json};
use std::{net::SocketAddr, time::Duration};
use url::Url;
/// Display a usable loopback endpoint for wildcard-bound local listeners.
pub fn endpoint(address: SocketAddr) -> String {
    let address = if address.ip().is_unspecified() {
        SocketAddr::new(
            if address.is_ipv4() {
                std::net::Ipv4Addr::LOCALHOST.into()
            } else {
                std::net::Ipv6Addr::LOCALHOST.into()
            },
            address.port(),
        )
    } else {
        address
    };
    format!("http://{address}/mcp")
}
async fn rpc(
    client: &reqwest::Client,
    endpoint: &Url,
    id: u64,
    params: Value,
    method: &str,
    bearer: Option<&str>,
) -> Result<Value, CliError> {
    let name_header = params["name"]
        .as_str()
        .map(encode_header_value)
        .transpose()?;
    let message = McpRequest::new(RequestId::Number(id.into()), method, Some(params))?;
    let mut request = client
        .post(endpoint.clone())
        .header("Accept", "application/json, text/event-stream")
        .header("MCP-Protocol-Version", PROTOCOL_VERSION)
        .header("Mcp-Method", method);
    if let Some(name) = name_header {
        request = request.header("Mcp-Name", name);
    }
    if let Some(token) = bearer {
        request = request.bearer_auth(token);
    }
    let response =
        request.json(&message).send().await.map_err(|_| {
            failure("cannot reach gateway; check --gateway and start 'reify serve'")
        })?;
    let status = response.status();
    let sse = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value
                .split(';')
                .next()
                .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("text/event-stream"))
        });
    let mut response = response;
    if response
        .content_length()
        .is_some_and(|n| n > 8 * 1024 * 1024)
    {
        return Err(failure("gateway response exceeds 8 MiB"));
    }
    let mut bytes =
        Vec::with_capacity(response.content_length().unwrap_or(0).min(8 * 1024 * 1024) as usize);
    let mut decoder = SseDecoder::default();
    let mut received = 0;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| failure("gateway response read failed"))?
    {
        received += chunk.len();
        if received > 8 * 1024 * 1024 {
            return Err(failure("gateway response exceeds 8 MiB"));
        }
        if sse {
            if let Some(value) = decoder.feed(&chunk, id)? {
                return rpc_result(status, id, value);
            }
        } else {
            bytes.extend_from_slice(&chunk);
        }
    }
    let value = if sse {
        return Err(failure(
            "gateway event stream returned no matching response",
        ));
    } else {
        serde_json::from_slice(&bytes)?
    };
    rpc_result(status, id, value)
}

fn rpc_result(status: reqwest::StatusCode, id: u64, mut value: Value) -> Result<Value, CliError> {
    if !status.is_success() || value.get("error").is_some() {
        return Err(failure(format!(
            "gateway rejected request (HTTP {status}, RPC code {})",
            value["error"]["code"]
        )));
    }
    if value["jsonrpc"] != "2.0" || value["id"] != id {
        return Err(failure("gateway returned a mismatched JSON-RPC response"));
    }
    value
        .as_object_mut()
        .and_then(|value| value.remove("result"))
        .ok_or_else(|| failure("gateway returned no result"))
}

#[derive(Default)]
struct SseDecoder {
    line: Vec<u8>,
    data: Vec<String>,
    started: bool,
    skip_lf: bool,
}

impl SseDecoder {
    // Decode each line once, retaining split UTF-8 and CRLF across chunks.
    fn feed(&mut self, bytes: &[u8], id: u64) -> Result<Option<Value>, CliError> {
        for &byte in bytes {
            if self.skip_lf {
                self.skip_lf = false;
                if byte == b'\n' {
                    continue;
                }
            }
            if matches!(byte, b'\r' | b'\n') {
                self.skip_lf = byte == b'\r';
                let result = self.finish_line(id)?;
                self.line.clear();
                if result.is_some() {
                    return Ok(result);
                }
            } else {
                self.line.push(byte);
            }
        }
        Ok(None)
    }

    fn finish_line(&mut self, id: u64) -> Result<Option<Value>, CliError> {
        let text = std::str::from_utf8(&self.line)
            .map_err(|_| failure("gateway event stream is not UTF-8"))?;
        let line = if self.started {
            text
        } else {
            self.started = true;
            text.trim_start_matches('\u{feff}')
        };
        if line.is_empty() {
            if !self.data.is_empty() {
                let value: Value = serde_json::from_str(&self.data.join("\n"))
                    .map_err(|_| failure("gateway event stream contains invalid JSON"))?;
                self.data.clear();
                if value["id"] == id {
                    return Ok(Some(value));
                }
            }
        } else if let Some(value) = line.strip_prefix("data:") {
            self.data
                .push(value.strip_prefix(' ').unwrap_or(value).to_owned());
        }
        Ok(None)
    }
}
fn meta() -> Value {
    json!({"io.modelcontextprotocol/protocolVersion":PROTOCOL_VERSION,"io.modelcontextprotocol/clientInfo":{"name":"reify-cli","version":env!("CARGO_PKG_VERSION")},"io.modelcontextprotocol/clientCapabilities":{}})
}
/// Bootstrap a cache-backed remote mount, then invoke its exact tool without retries.
pub async fn call_remote(
    endpoint: &Url,
    url: &Url,
    goal: Option<String>,
    name: &str,
    arguments: Value,
) -> Result<Value, CliError> {
    call_remote_with_fresh(endpoint, url, goal, name, arguments, false).await
}
/// Bootstrap a remote mount, optionally forcing live discovery instead of a profile.
pub async fn call_remote_with_fresh(
    endpoint: &Url,
    url: &Url,
    goal: Option<String>,
    name: &str,
    arguments: Value,
    fresh: bool,
) -> Result<Value, CliError> {
    invoke(
        endpoint,
        url,
        goal,
        Some(name),
        arguments,
        RemoteOptions {
            fresh,
            ..RemoteOptions::default()
        },
    )
    .await
}

/// Options shared by remote calls and the local production-handler adapter.
pub struct RemoteOptions<'a> {
    /// Force live discovery when bootstrapping.
    pub fresh: bool,
    /// An existing mount, skipping bootstrap.
    pub mount: Option<&'a str>,
    /// Return tools/list instead of executing a tool.
    pub list: bool,
    /// Whole HTTP exchange budget.
    pub timeout: Duration,
    /// Explicit gateway bearer identity.
    pub bearer: Option<&'a str>,
    /// Explicit API host rules passed to the bootstrap tool.
    pub allowed_api_hosts: &'a [String],
}
impl Default for RemoteOptions<'_> {
    fn default() -> Self {
        Self {
            fresh: false,
            mount: None,
            list: false,
            timeout: Duration::from_secs(50),
            bearer: None,
            allowed_api_hosts: &[],
        }
    }
}

/// Bootstrap or reuse a mount, then list or call through the production handler.
pub async fn invoke(
    endpoint: &Url,
    url: &Url,
    goal: Option<String>,
    name: Option<&str>,
    arguments: Value,
    options: RemoteOptions<'_>,
) -> Result<Value, CliError> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(options.timeout)
        .build()
        .map_err(|_| failure("cannot construct gateway client"))?;
    let token = if let Some(token) = options.mount {
        token.to_owned()
    } else {
        let mounted = rpc(
        &client,
        endpoint,
        1,
        json!({"name":"reify","arguments":{"url":url,"goal":goal,"fresh":options.fresh,"allowedApiHosts":options.allowed_api_hosts},"_meta":meta()}),
        "tools/call", options.bearer,
    )
    .await?;
        if mounted["isError"] == true {
            let messages = mounted["content"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|block| block["text"].as_str())
                .collect::<Vec<_>>()
                .join("; ");
            return Err(failure(format!(
                "gateway could not compile the target: {}",
                ui_message(&messages)
            )));
        }
        mounted["structuredContent"]["mount"]
            .as_str()
            .ok_or_else(|| failure("gateway returned no mount token"))?
            .to_owned()
    };
    let mut meta = meta();
    meta["reify/mount"] = json!(token);
    rpc(
        &client,
        endpoint,
        2,
        if options.list { json!({"_meta":meta}) } else {
            json!({"name":name.ok_or_else(|| failure("a tool name is required"))?,"arguments":arguments,"_meta":meta})
        },
        if options.list { "tools/list" } else { "tools/call" }, options.bearer,
    )
    .await
}

fn ui_message(message: &str) -> String {
    crate::ui::safe_terminal(&message.chars().take(4096).collect::<String>())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sse_response(bytes: &[u8], id: u64) -> Result<Option<Value>, CliError> {
        SseDecoder::default().feed(bytes, id)
    }

    #[test]
    fn sse_joins_data_lines_and_skips_notifications_until_matching_response() {
        for ending in ["\n", "\r\n", "\r"] {
            let stream = concat!(
                "\u{feff}: heartbeat\n\n",
                "event: message\ndata: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\"}\n\n",
                "data: {\"jsonrpc\":\"2.0\",\n",
                "data: \"id\":2,\"result\":{\"text\":\"café\"}}\n\n"
            ).replace('\n', ending);
            let bytes = stream.as_bytes();
            for length in 0..bytes.len() - ending.len() {
                assert!(sse_response(&bytes[..length], 2).unwrap().is_none());
            }
            let value = sse_response(bytes, 2).unwrap().unwrap();
            assert_eq!(
                rpc_result(reqwest::StatusCode::OK, 2, value).unwrap(),
                json!({"text":"café"})
            );
            let mut decoder = SseDecoder::default();
            let responses: Vec<_> = bytes
                .iter()
                .filter_map(|byte| decoder.feed(&[*byte], 2).unwrap())
                .collect();
            assert_eq!(responses.len(), 1);
            assert_eq!(responses[0]["result"]["text"], "café");
        }
    }

    #[test]
    fn malformed_and_mismatched_gateway_responses_fail_cleanly() {
        assert!(sse_response(b"data: not-json\n\n", 1).is_err());
        assert!(sse_response(b"data: \xff\n\n", 1).is_err());
        assert!(
            rpc_result(
                reqwest::StatusCode::OK,
                1,
                json!({"jsonrpc":"2.0","id":2,"result":{}})
            )
            .is_err()
        );
        assert!(rpc_result(reqwest::StatusCode::UNAUTHORIZED, 1, json!({})).is_err());
    }
}
