use reify_bindings::{Transport, TransportOptions, public_error};

// Isolate process-wide saturation from the other integration test executables.
#[test]
fn ownership_follows_accepted_work_through_close_cancellation_and_drop()
-> Result<(), Box<dyn std::error::Error>> {
    let clients: Vec<_> = (0..64)
        .map(|_| Transport::new(TransportOptions::default()))
        .collect::<Result<_, _>>()?;
    let error = Transport::new(TransportOptions::default())
        .err()
        .ok_or("client cap")?;
    assert_eq!(public_error(&error).0, "REIFY_CAPACITY");
    let mut pending = Vec::new();
    for _ in 0..64 {
        pending.push(clients[0].prepare("GET", "http://127.0.0.1:1", "[]", None)?);
    }
    assert!(
        clients[1]
            .prepare("GET", "http://127.0.0.1:1", "[]", None)
            .is_err()
    );
    let accepted = pending.pop().ok_or("accepted request")?;
    let unpolled_future = accepted.execute();
    clients[0].close()?;
    assert!(
        Transport::new(TransportOptions::default()).is_err(),
        "closed pool is still owned by accepted requests"
    );
    drop(pending);
    assert!(
        Transport::new(TransportOptions::default()).is_err(),
        "unpolled future owns its slot"
    );
    drop(unpolled_future);
    let replacement = Transport::new(TransportOptions::default())?;
    let pending: Vec<_> = (0..64)
        .map(|_| replacement.prepare("GET", "http://127.0.0.1:1", "[]", None))
        .collect::<Result<_, _>>()?;
    assert!(
        replacement
            .prepare("GET", "http://127.0.0.1:1", "[]", None)
            .is_err()
    );
    drop(pending);
    replacement.close()?;
    for client in &clients {
        client.close()?;
    }
    // Close, not GC, releases an idle physical pool even if wrappers survive.
    let replacements: Vec<_> = (0..64)
        .map(|_| Transport::new(TransportOptions::default()))
        .collect::<Result<_, _>>()?;
    drop(replacements);

    // Keep a real exchange suspended in its body, proving admission remains
    // owned after the async function has been polled and headers are available.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        use tokio::{io::{AsyncReadExt, AsyncWriteExt}, net::TcpListener};
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let first = Transport::new(TransportOptions::default())?;
        let second = Transport::new(TransportOptions::default())?;
        let url = format!("http://{}", listener.local_addr()?);
        let mut running = Box::pin(first.prepare("GET", &url, "[]", None)?.execute());
        let (mut socket, _) = tokio::select! {
            result = &mut running => { result?; return Err("exchange completed without fixture headers".into()); }
            accepted = listener.accept() => accepted?,
        };
        let mut request = [0; 4096];
        let _ = tokio::select! {
            result = &mut running => { result?; return Err("exchange completed before fixture read".into()); }
            count = socket.read(&mut request) => count?,
        };
        socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\n").await?;
        let held: Vec<_> = (0..63).map(|_| second.prepare("GET", &url, "[]", None)).collect::<Result<_,_>>()?;
        assert!(second.prepare("GET", &url, "[]", None).is_err());
        first.close()?;
        // Poll through header delivery and remain suspended on the body.
        tokio::select! {
            result = &mut running => { result?; return Err("exchange completed without body".into()); }
            _ = tokio::time::sleep(std::time::Duration::from_millis(20)) => {}
        }
        assert!(second.prepare("GET", &url, "[]", None).is_err());
        drop(running);
        let recovered = second.prepare("GET", &url, "[]", None)?;
        assert!(second.prepare("GET", &url, "[]", None).is_err());
        drop((recovered, held));
        second.close()?;
        Ok::<_, Box<dyn std::error::Error>>(())
    })?;
    Ok(())
}
