use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn test_client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("build loopback client")
}

/// Answers one request with `raw` and closes the connection.
async fn serve_raw(raw: Vec<u8>) -> reqwest::Response {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback listener");
    let addr = listener.local_addr().expect("listener local addr");
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.expect("accept test client");
        let mut request = vec![0u8; 65536];
        let _ = socket.read(&mut request).await;
        socket.write_all(&raw).await.expect("write raw response");
        socket.flush().await.expect("flush raw response");
    });
    test_client()
        .get(format!("http://{addr}/"))
        .send()
        .await
        .expect("fetch test response")
}

fn encode_chunk(data: &[u8]) -> Vec<u8> {
    [
        format!("{:x}\r\n", data.len()).into_bytes(),
        data.to_vec(),
        b"\r\n".to_vec(),
    ]
    .concat()
}

/// Sends chunked HTTP `status_line` responses, coalescing headers with chunk 0 so the first chunk
/// cannot race the client return, pacing later chunks by `gap`, then stalling until signalled.
async fn serve_stalled_chunks(
    status_line: &str,
    chunks: Vec<Vec<u8>>,
    gap: Duration,
) -> (reqwest::Response, tokio::sync::oneshot::Sender<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback listener");
    let addr = listener.local_addr().expect("listener local addr");
    let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
    let header = format!(
        "HTTP/1.1 {status_line}\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n"
    );
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.expect("accept test client");
        let mut request = vec![0u8; 65536];
        let _ = socket.read(&mut request).await;
        let mut iter = chunks.into_iter();
        let mut initial = header.into_bytes();
        if let Some(first) = iter.next() {
            initial.extend_from_slice(&encode_chunk(&first));
        }
        if socket.write_all(&initial).await.is_err() || socket.flush().await.is_err() {
            return;
        }
        for part in iter {
            if !gap.is_zero() {
                tokio::time::sleep(gap).await;
            }
            let frame = encode_chunk(&part);
            if socket.write_all(&frame).await.is_err() || socket.flush().await.is_err() {
                return;
            }
        }
        let _ = release_rx.await;
    });
    let response = test_client()
        .get(format!("http://{addr}/"))
        .send()
        .await
        .expect("fetch stalled response");
    (response, release_tx)
}

#[tokio::test]
async fn stalled_partial_error_body_times_out_promptly_and_keeps_bytes() {
    let (response, release_tx) = serve_stalled_chunks(
        "500 Internal Server Error",
        vec![b"partial-err".to_vec()],
        Duration::ZERO,
    )
    .await;
    let body = tokio::time::timeout(
        Duration::from_millis(500),
        read_bounded_error_body_with_deadline(response, 64, Duration::from_millis(50)),
    )
    .await
    .expect("partial stalled error body must time out promptly");
    assert_eq!(body, "partial-err...[truncated]");
    let _ = release_tx.send(());
}

#[tokio::test]
async fn stalled_empty_error_body_times_out_promptly_with_no_body() {
    let (response, release_tx) =
        serve_stalled_chunks("500 Internal Server Error", vec![], Duration::ZERO).await;
    let body = tokio::time::timeout(
        Duration::from_millis(500),
        read_bounded_error_body_with_deadline(response, 64, Duration::from_millis(50)),
    )
    .await
    .expect("empty stalled error body must time out promptly");
    assert_eq!(body, "<no body>");
    let _ = release_tx.send(());
}

#[tokio::test]
async fn error_body_deadline_reader_handles_exact_cap_and_utf8_truncation() {
    let deadline = Duration::from_secs(2);
    let exact = serve_raw(
        b"HTTP/1.1 500 Internal Server Error\r\ncontent-length: 8\r\n\r\n12345678".to_vec(),
    )
    .await;
    assert_eq!(
        read_bounded_error_body_with_deadline(exact, 8, deadline).await,
        "12345678"
    );

    let over = serve_raw(
        b"HTTP/1.1 500 Internal Server Error\r\ncontent-length: 9\r\n\r\n123456789".to_vec(),
    )
    .await;
    assert_eq!(
        read_bounded_error_body_with_deadline(over, 8, deadline).await,
        "12345678...[truncated]"
    );

    // "aé" is 3 bytes (`61 c3 a9`); capping at 2 bytes cuts inside `é` and must not panic.
    let mut utf8_raw = b"HTTP/1.1 500 Internal Server Error\r\ncontent-length: 3\r\n\r\n".to_vec();
    utf8_raw.extend_from_slice("a\u{00e9}".as_bytes());
    let utf8_resp = serve_raw(utf8_raw).await;
    assert_eq!(
        read_bounded_error_body_with_deadline(utf8_resp, 2, deadline).await,
        "a\u{fffd}...[truncated]"
    );
}

#[tokio::test]
async fn error_body_deadline_caps_across_chunks_and_zero_limit() {
    let (multi, release_tx) = serve_stalled_chunks(
        "500 Internal Server Error",
        vec![b"12345".to_vec(), b"6789".to_vec()],
        Duration::ZERO,
    )
    .await;
    let body = tokio::time::timeout(
        Duration::from_millis(500),
        read_bounded_error_body_with_deadline(multi, 8, Duration::from_secs(2)),
    )
    .await
    .expect("multi-chunk capped error body must return promptly");
    assert_eq!(body, "12345678...[truncated]");
    let _ = release_tx.send(());

    let zero =
        serve_raw(b"HTTP/1.1 500 Internal Server Error\r\ncontent-length: 1\r\n\r\nx".to_vec())
            .await;
    assert_eq!(
        read_bounded_error_body_with_deadline(zero, 0, Duration::from_secs(2)).await,
        "...[truncated]"
    );
}

#[tokio::test]
async fn error_body_deadline_is_whole_body_not_per_chunk() {
    let mut chunks = vec![b"c1".to_vec()];
    chunks.resize(10, b"x".to_vec());
    let (response, release_tx) = serve_stalled_chunks(
        "500 Internal Server Error",
        chunks,
        Duration::from_millis(100),
    )
    .await;
    let body = tokio::time::timeout(
        Duration::from_millis(800),
        read_bounded_error_body_with_deadline(response, 64, Duration::from_millis(150)),
    )
    .await
    .expect("whole-body deadline must fire before all paced chunks finish");
    assert!(body.starts_with("c1"), "{body:?}");
    assert!(body.ends_with("...[truncated]"), "{body:?}");
    assert!(!body.contains("xxxxxxxxx"), "{body:?}");
    let _ = release_tx.send(());
}

#[tokio::test]
async fn read_bounded_error_body_delegates_and_returns_short_body() {
    assert_eq!(DEFAULT_ERROR_BODY_READ_DEADLINE, Duration::from_secs(10));
    let response = serve_raw(
        b"HTTP/1.1 503 Service Unavailable\r\ncontent-length: 11\r\n\r\nshort error".to_vec(),
    )
    .await;
    assert_eq!(read_bounded_error_body(response, 64).await, "short error");
}
