#[path = "../../../test-support/environment.rs"]
mod environment;

use reify_core::domain::{SiteType, Target};
use reify_probe::ProbeEngine;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[tokio::test]
async fn interactive_static_search_uses_ssr_without_launching_chromium() {
    let Some(listener) = environment::loopback_listener().await else {
        return;
    };
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            request.push(socket.read_u8().await.unwrap());
        }
        let body = "<!doctype html><title>Book catalog</title><form action='/search'><input name='q' type='search'></form>";
        socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
    });
    let target = Target::new(&url, Some("search books".into())).unwrap();
    let output = ProbeEngine::with_chromium("/missing/reify-test-chromium")
        .probe(&target, Duration::from_secs(2))
        .await
        .unwrap();
    assert_eq!(output.site_type(), SiteType::StaticDocument);
    assert_eq!(output.page_title.as_deref(), Some("Book catalog"));
    assert_eq!(output.final_url, target.url);
    assert!(output.duration_ms < 500);
    server.await.unwrap();
}
