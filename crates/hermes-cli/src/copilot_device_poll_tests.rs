use super::*;

#[tokio::test]
async fn device_poll_keeps_http_400_when_the_body_breaks_or_stalls() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    for stall in [false, true] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let cfg = fixture_config(format!("http://{addr}"));
        let (_, _, endpoint) = build_device_flow_endpoints(&cfg.github_base).unwrap();
        let deadline = compute_deadline(Duration::from_millis(800)).unwrap();
        let server = async {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            assert_ne!(socket.read(&mut buf).await.unwrap(), 0);
            socket
                .write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 10\r\n\r\nabc")
                .await
                .unwrap();
            if !stall {
                socket.shutdown().await.unwrap();
            }
            // Hold the incomplete response open until the client returns.
            socket
        };
        let poll = poll_device_token(&endpoint, &cfg, "dev-1", Duration::ZERO, deadline);
        let (_, result) =
            tokio::time::timeout(Duration::from_secs(3), async { tokio::join!(server, poll) })
                .await
                .unwrap();
        let err = result.unwrap_err();
        assert!(
            err.to_string().contains("HTTP request failed (status 400)"),
            "{err}"
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(50), listener.accept())
                .await
                .is_err()
        );
    }
}

#[tokio::test]
async fn device_poll_backs_off_after_a_request_timeout() {
    let minimum = Duration::from_millis(200);
    for (interval, retry) in [(Duration::ZERO, minimum), (minimum, 2 * minimum)] {
        let server = MockServer::start().await;
        mount_poll_response(
            &server,
            1,
            ResponseTemplate::new(200).set_delay(Duration::from_secs(3)),
        )
        .await;
        mount_poll_response(
            &server,
            2,
            ResponseTemplate::new(200).set_body_json(json!({"access_token":"fixture-token"})),
        )
        .await;
        let mut cfg = fixture_config(server.uri());
        cfg.policy.total_timeout = Duration::from_millis(300);
        cfg.min_poll_interval = minimum;
        let (_, _, endpoint) = build_device_flow_endpoints(&cfg.github_base).unwrap();
        let deadline = compute_deadline(Duration::from_secs(6)).unwrap();
        let started = Instant::now();
        let token = poll_device_token(&endpoint, &cfg, "fixture&device", interval, deadline)
            .await
            .unwrap();
        assert_eq!(token, "fixture-token");
        assert!(started.elapsed() >= interval + cfg.policy.total_timeout + retry);
    }
}
