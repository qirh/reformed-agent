//! A forwarded canonical `session.resume` larger than the caller's reply budget is refused.
use super::*;

/// A child that answers each request with a JSON string `params.size` bytes long.
async fn sized_child() -> (u16, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let child = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
        while let Some(Ok(tungstenite::Message::Text(text))) = socket.next().await {
            let request: Value = serde_json::from_str(&text).unwrap();
            let size = request["params"]["size"].as_u64().unwrap() as usize;
            if request["method"] == "session.resume" {
                assert_eq!(request["reformed_resume_limit"], 100);
            }
            let reply = json!({"jsonrpc": "2.0", "id": request["id"],
                               "result": "a".repeat(size - 2)});
            socket
                .send(tungstenite::Message::text(reply.to_string()))
                .await
                .unwrap();
        }
    });
    (port, child)
}

#[tokio::test]
async fn only_a_canonical_resume_over_the_budget_is_refused() {
    use crate::rpc_authorize::RpcAuthGate;

    let root = tempfile::tempdir().unwrap();
    let profile = root.path().join("profiles").join("scripted");
    std::fs::create_dir_all(&profile).unwrap();
    std::fs::write(profile.join("config.yaml"), "").unwrap();
    let chat = Arc::new(Chat::new(
        hermes_config::load_config(root.path().to_str()).unwrap(),
    ));
    let children = Arc::new(Children {
        config: ChildGateways::new(root.path().join("must-not-dial")),
        root: root.path().to_path_buf(),
        state: Mutex::default(),
    });
    let (port, child) = sized_child().await;
    let lease = Lease {
        children: Arc::clone(&children),
        name: "scripted".into(),
        port,
        token: "t".into(),
    };
    let (outbox, _events) = mpsc::unbounded_channel();
    let link = Link::dial(lease, &Conn::new(1, outbox.clone(), false))
        .await
        .unwrap();
    let gate = RpcAuthGate::for_gateway_connection(false, Arc::default());
    let conn = Conn::with_gate(2, outbox, true, gate);
    let mut forwards = Forwards::new(chat, conn, None, Some(children));
    forwards
        .links
        .lock()
        .await
        .insert("scripted".into(), Arc::new(link));
    let refused = |message: &str| -> Result<usize, RpcError> { Err((4001, message.into())) };
    for (canonical, method, size, recovery, expected) in [
        (
            true,
            "session.resume",
            101,
            false,
            refused("saved_chat_too_large"),
        ),
        (
            true,
            "session.resume",
            101,
            true,
            refused("recovery_reply_too_large"),
        ),
        (true, "session.resume", 100, false, Ok(100)),
        (false, "session.resume", 101, false, Ok(101)),
        (true, "session.title", 101, false, Ok(101)),
    ] {
        forwards.conn.canonical = canonical;
        let mut params = json!({"profile": "scripted", "session_id": "s", "size": size});
        if recovery {
            params["submission_id"] = json!("op-1");
        }
        let reply = tokio::time::timeout(
            Duration::from_secs(10),
            crate::RESUME_BUDGET.scope(100, forwards.call(method, params)),
        )
        .await
        .expect("a reply within 10 s");
        let got = reply.map(|body| crate::json_len(&body));
        assert_eq!(got, expected, "{canonical} {method} {size} {recovery}");
    }
    child.abort();
}
