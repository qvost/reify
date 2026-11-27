use super::*;
use serde_json::json;
use tokio::net::TcpListener;
use tokio_tungstenite::accept_async;

fn event(id: usize) -> CdpEvent {
    CdpEvent {
        method: "Network.loadingFinished".into(),
        params: json!({"id": id}),
        session_id: Some("page".into()),
    }
}

#[tokio::test]
async fn exact_byte_limit_is_admitted_and_one_more_byte_is_rejected_whole() {
    let (sender, mut receiver) = mpsc::channel(8);
    let mut queue = EventQueue::new(sender, 10);
    queue.try_send(event(1), 4).unwrap();
    queue.try_send(event(2), 6).unwrap();
    assert!(matches!(
        queue.try_send(event(3), 1),
        Err(ReifyError::CapacityExceeded(_))
    ));
    assert_eq!(receiver.recv().await.unwrap().params["id"], 1);
    assert_eq!(receiver.recv().await.unwrap().params["id"], 2);
    assert!(receiver.try_recv().is_err());
    queue.try_send(event(4), 10).unwrap();
    assert_eq!(receiver.recv().await.unwrap().params["id"], 4);
}

#[tokio::test]
async fn consumed_prefix_releases_its_bytes_without_reordering_remaining_events() {
    let (sender, mut receiver) = mpsc::channel(8);
    let mut queue = EventQueue::new(sender, 10);
    queue.try_send(event(1), 6).unwrap();
    queue.try_send(event(2), 4).unwrap();
    assert_eq!(receiver.recv().await.unwrap().params["id"], 1);
    queue.try_send(event(3), 6).unwrap();
    assert!(queue.try_send(event(4), 1).is_err());
    assert_eq!(receiver.recv().await.unwrap().params["id"], 2);
    assert_eq!(receiver.recv().await.unwrap().params["id"], 3);
    queue.try_send(event(5), 10).unwrap();
    assert_eq!(receiver.recv().await.unwrap().params["id"], 5);
}

#[tokio::test]
async fn failed_count_admission_does_not_charge_bytes() {
    let (sender, mut receiver) = mpsc::channel(2);
    let mut queue = EventQueue::new(sender, 100);
    queue.try_send(event(1), 1).unwrap();
    queue.try_send(event(2), 1).unwrap();
    assert!(queue.try_send(event(3), 98).is_err());
    receiver.recv().await.unwrap();
    queue.try_send(event(4), 99).unwrap();
    assert_eq!(receiver.recv().await.unwrap().params["id"], 2);
    assert_eq!(receiver.recv().await.unwrap().params["id"], 4);
}

#[tokio::test]
async fn production_count_limit_still_applies_to_tiny_events() {
    let (sender, mut receiver) = mpsc::channel(MAX_EVENT_COUNT);
    let mut queue = EventQueue::new(sender, MAX_EVENT_BYTES);
    for id in 0..MAX_EVENT_COUNT {
        queue.try_send(event(id), 1).unwrap();
    }
    assert!(queue.try_send(event(MAX_EVENT_COUNT), 1).is_err());
    for id in 0..MAX_EVENT_COUNT {
        assert_eq!(receiver.recv().await.unwrap().params["id"], id);
    }
    queue.try_send(event(MAX_EVENT_COUNT), 1).unwrap();
    assert_eq!(receiver.recv().await.unwrap().params["id"], MAX_EVENT_COUNT);
}

#[tokio::test]
async fn oversized_event_and_closed_receiver_are_rejected() {
    let (sender, receiver) = mpsc::channel(2);
    let mut queue = EventQueue::new(sender, 10);
    assert!(matches!(
        queue.try_send(event(1), usize::MAX),
        Err(ReifyError::CapacityExceeded(_))
    ));
    drop(receiver);
    assert!(queue.try_send(event(2), 10).is_err());
}

#[tokio::test]
async fn byte_accounting_does_not_overflow_at_usize_max() {
    let (sender, mut receiver) = mpsc::channel(2);
    let mut queue = EventQueue::new(sender, usize::MAX);
    queue.try_send(event(1), usize::MAX - 1).unwrap();
    assert!(queue.try_send(event(2), 2).is_err());
    queue.try_send(event(3), 1).unwrap();
    receiver.recv().await.unwrap();
    receiver.recv().await.unwrap();
    queue.try_send(event(4), usize::MAX).unwrap();
    assert!(queue.try_send(event(5), 1).is_err());
}

#[tokio::test]
async fn generated_queue_operations_match_an_independent_fifo_budget_model() {
    let (sender, mut receiver) = mpsc::channel(7);
    let mut queue = EventQueue::new(sender, 31);
    let mut model = VecDeque::new();
    let mut seed = 0x5eed_u64;
    for id in 0..4096 {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        if seed.is_multiple_of(3) {
            let expected = model.pop_front().map(|(id, _)| id);
            let actual = receiver
                .try_recv()
                .ok()
                .map(|event| event.params["id"].as_u64().unwrap() as usize);
            assert_eq!(actual, expected);
        } else {
            let weight = ((seed >> 32) % 40) as usize;
            let fits = model.len() < 7
                && model.iter().map(|(_, weight)| weight).sum::<usize>() + weight <= 31;
            assert_eq!(
                queue.try_send(event(id), weight).is_ok(),
                fits,
                "operation {id}"
            );
            if fits {
                model.push_back((id, weight));
            }
        }
    }
    for (id, _) in model {
        assert_eq!(receiver.recv().await.unwrap().params["id"], id);
    }
    assert!(receiver.try_recv().is_err());
}

// A real peer sends individually permitted messages before replying to a fence
// command. The consumer deliberately leaves its event queue alone until then.
async fn burst(
    filter: Option<&'static [&'static str]>,
    count: usize,
) -> (Result<Value, ReifyError>, Vec<usize>) {
    let messages = (0..count)
        .map(|id| {
            json!({
                "method": "Network.loadingFinished",
                "params": {"payload": "x".repeat(6 * 1024 * 1024), "id": id},
                "sessionId": "page"
            })
            .to_string()
        })
        .collect();
    burst_wire(filter, messages).await
}

async fn burst_wire(
    filter: Option<&'static [&'static str]>,
    messages: Vec<String>,
) -> (Result<Value, ReifyError>, Vec<usize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut socket = accept_async(stream).await.unwrap();
        let Message::Text(command) = socket.next().await.unwrap().unwrap() else {
            panic!("expected fence command");
        };
        let command: Value = serde_json::from_str(&command).unwrap();
        for event in messages {
            if socket.send(Message::Text(event)).await.is_err() {
                return;
            }
        }
        let _ = socket
            .send(Message::Text(
                json!({"id": command["id"], "result": {"fence": true}}).to_string(),
            ))
            .await;
    });
    let mut client = CdpClient::connect_with_filter(&format!("ws://{address}"), filter)
        .await
        .unwrap();
    let mut events = client.take_events().unwrap();
    let result = client.command("fence", json!({}), None).await;
    server.await.unwrap();
    let mut retained = Vec::new();
    while let Some(event) = events.recv().await {
        retained.push(event.params["id"].as_u64().unwrap() as usize);
    }
    assert!(
        client
            .command("after-close", json!({}), None)
            .await
            .is_err()
    );
    (result, retained)
}

#[tokio::test]
async fn stalled_consumer_cannot_retain_over_sixteen_mib() {
    let (result, retained) = burst(None, 3).await;
    assert!(
        result.is_err(),
        "oversized backlog must stop the socket before the fence reply"
    );
    assert_eq!(retained, [0, 1]);
    let error = result.unwrap_err().to_string();
    assert!(error.contains("event queue overflowed"));
    assert!(error.len() < 128);
}

#[tokio::test]
async fn filtered_probe_events_obey_the_same_byte_budget() {
    let (result, retained) = burst(Some(&["Network.loadingFinished"]), 3).await;
    assert!(result.is_err());
    assert_eq!(retained, [0, 1]);
}

#[tokio::test]
async fn ignored_events_do_not_consume_the_probe_byte_budget() {
    let (result, retained) = burst(Some(&["Page.loadEventFired"]), 3).await;
    assert_eq!(result.unwrap(), json!({"fence": true}));
    assert!(retained.is_empty());
}

#[tokio::test]
async fn admitted_large_events_preserve_order_and_command_replies() {
    let (result, retained) = burst(None, 2).await;
    assert_eq!(result.unwrap(), json!({"fence": true}));
    assert_eq!(retained, [0, 1]);
}

#[tokio::test]
async fn actual_wire_exact_sixteen_mib_is_retained_and_next_event_is_rejected() {
    let messages = (0..3)
        .map(|id| {
            let mut event = json!({
                "method": "Network.loadingFinished", "params": {"id": id},
                "unused": "", "sessionId": "page"
            });
            let size = if id < 2 { 8 * 1024 * 1024 } else { 256 };
            let padding = size - event.to_string().len();
            event["unused"] = json!("x".repeat(padding));
            let wire = event.to_string();
            assert_eq!(wire.len(), size);
            wire
        })
        .collect();
    let (result, retained) = burst_wire(None, messages).await;
    assert!(result.is_err());
    assert_eq!(retained, [0, 1]);
}

#[tokio::test]
async fn wire_budget_counts_encoded_bytes_before_unicode_escape_decoding() {
    let messages = (0..3)
        .map(|id| {
            format!(
                r#"{{"method":"Network.loadingFinished","params":{{"id":{id},"payload":"{}"}}}}"#,
                "\\u0073".repeat(1024 * 1024)
            )
        })
        .collect();
    // The three decoded payloads together are only 3 MiB. Their source JSON
    // exceeds 18 MiB; counting only retained string lengths would admit all three.
    let (result, retained) = burst_wire(None, messages).await;
    assert!(result.is_err());
    assert_eq!(retained, [0, 1]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn concurrent_receives_reclaim_bytes_and_preserve_every_accepted_event() {
    let (sender, mut receiver) = mpsc::channel(7);
    let mut queue = EventQueue::new(sender, 31);
    let consumer = tokio::spawn(async move {
        let mut ids = Vec::new();
        while let Some(event) = receiver.recv().await {
            ids.push(event.params["id"].as_u64().unwrap() as usize);
            tokio::task::yield_now().await;
        }
        ids
    });
    for id in 0..4096 {
        let weight = id % 31 + 1;
        while queue.try_send(event(id), weight).is_err() {
            tokio::task::yield_now().await;
        }
    }
    drop(queue);
    assert_eq!(consumer.await.unwrap(), (0..4096).collect::<Vec<_>>());
}
