//! Admit the loopback DevTools discovery body before decoding its endpoint.
use crate::failure;
use reify_core::ReifyError;
use serde::Deserialize;
use std::time::Duration;

const MAX_DISCOVERY_BYTES: usize = 64 * 1024;

#[derive(Deserialize)]
struct DiscoveryDocument {
    #[serde(rename = "webSocketDebuggerUrl")]
    endpoint: String,
}

pub(super) async fn endpoint(port: u16) -> Result<String, ReifyError> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(|_| failure("DevTools HTTP client", "initialization failed"))?;
    let mut response = client
        .get(format!("http://127.0.0.1:{port}/json/version"))
        .send()
        .await
        .map_err(|_| failure("DevTools discovery", "HTTP request failed"))?;
    if !response.status().is_success() {
        return Err(failure("DevTools discovery", "unsuccessful HTTP status"));
    }
    let length = response.content_length();
    if length.is_some_and(|length| length > MAX_DISCOVERY_BYTES as u64) {
        return Err(ReifyError::CapacityExceeded(
            "DevTools discovery body bytes",
        ));
    }
    let mut body = Vec::with_capacity(length.unwrap_or(0) as usize);
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| failure("DevTools discovery", "HTTP body read failed"))?
    {
        // Check before extending, including responses with no Content-Length.
        if chunk.len() > MAX_DISCOVERY_BYTES - body.len() {
            return Err(ReifyError::CapacityExceeded(
                "DevTools discovery body bytes",
            ));
        }
        body.extend_from_slice(&chunk);
    }
    // Ignore unrelated browser metadata without building a generic JSON tree.
    // Duplicate/missing/non-string endpoint fields are ambiguous and rejected.
    let document: DiscoveryDocument = serde_json::from_slice(&body)
        .map_err(|_| failure("DevTools discovery JSON", "invalid discovery document"))?;
    Ok(document.endpoint)
}
