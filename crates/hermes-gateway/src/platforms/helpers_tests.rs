use super::*;

struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl AbortOnDrop {
    async fn finish(mut self) {
        tokio::time::timeout(std::time::Duration::from_secs(5), &mut self.0)
            .await
            .expect("mock server timed out")
            .expect("mock server task panicked");
    }
}

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn spawn_single_http_response(
    raw_response: &'static str,
) -> (std::net::SocketAddr, AbortOnDrop) {
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = AbortOnDrop(tokio::spawn(async move {
        let (mut sock, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept())
            .await
            .expect("accept timed out")
            .unwrap();
        let mut buf = [0u8; 1024];
        let _ = tokio::time::timeout(Duration::from_secs(5), sock.read(&mut buf)).await;
        let _ = sock.write_all(raw_response.as_bytes()).await;
        let _ = sock.shutdown().await;
    }));
    (addr, server)
}

fn proxy_adapter(addr: std::net::SocketAddr) -> BasePlatformAdapter {
    BasePlatformAdapter::new("token").with_proxy(crate::adapter::AdapterProxyConfig {
        http_proxy: Some(format!("http://{addr}")),
        socks_proxy: None,
    })
}

#[cfg(any(feature = "wecom", feature = "wecom-callback"))]
#[tokio::test]
async fn wecom_token_errors_leave_the_corp_secret_out() {
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    // Made up, as every secret in these tests.
    let corp_secret = "made-up-corp-secret-amber-0451";
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/gettoken"))
        .and(query_param("corpid", "ww_test"))
        .and(query_param("corpsecret", corp_secret))
        .respond_with(ResponseTemplate::new(200).set_body_string("not json"))
        .expect(1)
        .mount(&server)
        .await;
    let client = reqwest::Client::new();

    // An unreadable reply, then a refused connection.
    for api_base in [server.uri(), "http://127.0.0.1:9".to_string()] {
        let err = wecom_access_token_reply(&client, &api_base, "ww_test", corp_secret)
            .await
            .expect_err("the request fails");
        assert!(!err.to_string().contains(corp_secret), "{err}");
        assert!(!format!("{err:?}").contains(corp_secret), "{err:?}");
    }
}

#[test]
fn test_split_long_message_short() {
    let chunks = split_long_message("hello world", 100);
    assert_eq!(chunks, vec!["hello world"]);
}

#[test]
fn test_split_long_message_sentence_break() {
    let text = "First sentence. Second sentence. Third sentence is long.";
    let chunks = split_long_message(text, 35);
    assert!(chunks.len() >= 2);
    assert!(chunks[0].ends_with('.'));
}

#[test]
fn split_long_message_multi_byte_text_cuts_on_character_boundaries() {
    let text = "日本語".repeat(50);
    let chunks = split_long_message(&text, 100);
    assert_eq!(chunks.concat(), text);
    assert!(chunks.iter().all(|c| c.len() <= 100));
}

#[test]
fn test_escape_markdown() {
    assert_eq!(escape_markdown("hello *world*"), "hello \\*world\\*");
    assert_eq!(escape_markdown("no_special"), "no\\_special");
}

#[test]
fn test_truncate_with_ellipsis() {
    assert_eq!(truncate_with_ellipsis("short", 100), "short");
    let result = truncate_with_ellipsis("this is a long sentence that should be truncated", 20);
    assert!(result.ends_with("..."));
    assert!(result.len() <= 20);
}

#[test]
fn test_extract_urls() {
    let text = "Visit https://example.com and http://foo.bar/baz for more.";
    let urls = extract_urls(text);
    assert_eq!(urls.len(), 2);
    assert!(urls[0].starts_with("https://"));
}

#[test]
fn test_extract_markdown_images_preserves_non_image_links() {
    let text = "See ![diagram](https://img.example.com/a.png) and [doc](https://example.com/a.pdf)";
    let (cleaned, images) = extract_markdown_images(text);
    assert_eq!(images, vec!["https://img.example.com/a.png"]);
    assert_eq!(cleaned, "See and [doc](https://example.com/a.pdf)");
}

#[test]
fn test_extract_markdown_images_multiple_tags() {
    let text = "A ![one](https://i/1.png) B ![two](https://i/2.jpg) C";
    let (cleaned, images) = extract_markdown_images(text);
    assert_eq!(images.len(), 2);
    assert_eq!(images[0], "https://i/1.png");
    assert_eq!(images[1], "https://i/2.jpg");
    assert_eq!(cleaned, "A B C");
}

#[test]
fn test_extract_inline_images_markdown_and_html() {
    let text =
        "Start ![chart](https://cdn.example.com/a.png) and <img src=\"https://fal.media/b/c\"> end";
    let (cleaned, images) = extract_inline_images(text);
    assert_eq!(cleaned, "Start and end");
    assert_eq!(images.len(), 2);
    assert_eq!(images[0].url, "https://cdn.example.com/a.png");
    assert_eq!(images[0].alt_text.as_deref(), Some("chart"));
    assert_eq!(images[1].url, "https://fal.media/b/c");
    assert_eq!(images[1].alt_text, None);
}

#[test]
fn test_extract_inline_images_keeps_non_image_html() {
    let text = "A <img src=\"https://example.com/not-image\"> B";
    let (cleaned, images) = extract_inline_images(text);
    assert_eq!(images.len(), 0);
    assert_eq!(cleaned, "A <img src=\"https://example.com/not-image\"> B");
}

#[test]
fn test_extract_media_markers_strips_tags_and_preserves_voice_directive() {
    let text =
        "Here\n[[audio_as_voice]]\nMEDIA:/tmp/audio.ogg\nMEDIA:\"/tmp/screenshot.png\",\nDone";
    let (cleaned, media) = extract_media_markers(text);
    assert_eq!(cleaned, "Here\n\nDone");
    assert_eq!(
        media,
        vec![
            MediaMarkerRef {
                path: "/tmp/audio.ogg".to_string(),
                as_voice: true,
            },
            MediaMarkerRef {
                path: "/tmp/screenshot.png".to_string(),
                as_voice: true,
            },
        ]
    );
}

#[test]
fn test_format_code_block() {
    assert_eq!(
        format_code_block("let x = 1;", Some("rust")),
        "```rust\nlet x = 1;\n```"
    );
    assert_eq!(format_code_block("hello", None), "```\nhello\n```");
}

#[test]
fn test_sanitize_html() {
    assert_eq!(
        sanitize_html("<b>bold</b> &amp; <i>italic</i>"),
        "bold & italic"
    );
    assert_eq!(
        sanitize_html("<script>alert(1)</script><!-- comment --><b>safe</b> &amp;lt;"),
        "safe &lt;"
    );
    assert_eq!(sanitize_html("&nbsp;a&nbsp;&nbsp;b&nbsp;"), "a b");
    assert_eq!(sanitize_html("<a title=x&nbsp;y>ok</a>"), "ok");
    assert_eq!(
        sanitize_html("&amp;gt; &amp;quot; &amp;#39; &amp;nbsp; &amp;amp;"),
        "&gt; &quot; &#39; &nbsp; &amp;"
    );
}

#[test]
fn test_estimate_read_time() {
    let words_200: String = (0..200).map(|_| "word").collect::<Vec<_>>().join(" ");
    let time = estimate_read_time(&words_200);
    assert_eq!(time, 60);
}

#[test]
fn test_mime_from_extension() {
    assert_eq!(mime_from_extension("png"), "image/png");
    assert_eq!(mime_from_extension("mp4"), "video/mp4");
    assert_eq!(mime_from_extension("xyz"), "application/octet-stream");
}

#[test]
fn test_media_category() {
    assert_eq!(media_category("jpg"), "image");
    assert_eq!(media_category("mp4"), "video");
    assert_eq!(media_category("mp3"), "audio");
    assert_eq!(media_category("pdf"), "document");
}

#[test]
fn test_text_and_inline_image_edge_cases() {
    assert_eq!(split_long_message("abc", 0), vec!["abc"]);
    assert_eq!(split_long_message("日本", 2), vec!["日", "本"]);
    assert_eq!(truncate_with_ellipsis("abcdef", 3), "abc");
    let (cleaned, images) = extract_inline_images("A ![doc](https://example.com/not-image) B");
    assert!(images.is_empty());
    assert_eq!(cleaned, "A ![doc](https://example.com/not-image) B");
    assert!(check_content_length(None, 16).is_ok());
    assert!(check_content_length(Some(16), 16).is_ok());
    assert!(check_content_length(Some(32), 0).is_ok());
    assert!(check_content_length(Some(17), 16)
        .unwrap_err()
        .contains("Content-Length 17 exceeds media cap 16"));
}

#[tokio::test]
async fn test_download_media_url_with_limit_status_cap_and_empty_body() {
    let cases: &[(&str, u64, &str)] = &[
        (
            "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            16,
            "status 404",
        ),
        (
            "HTTP/1.1 200 OK\r\nContent-Length: 32\r\nConnection: close\r\n\r\n",
            16,
            "Content-Length 32 exceeds media cap 16",
        ),
        (
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n5\r\nhello\r\n0\r\n\r\n",
            3,
            "exceeds media cap 3",
        ),
        (
            "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            16,
            "empty body",
        ),
    ];

    for &(raw_response, max_bytes, expected) in cases {
        let (addr, server) = spawn_single_http_response(raw_response).await;
        let adapter = proxy_adapter(addr);
        let err =
            download_media_url_with_limit(&adapter, "http://93.184.216.34/pic.png", max_bytes)
                .await
                .unwrap_err();
        assert!(err.contains(expected), "expected {expected:?} in {err:?}");
        server.finish().await;
    }
}

#[tokio::test]
async fn download_media_url_with_limit_allows_missing_content_length() {
    let raw = "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nConnection: close\r\n\r\nPNG!";
    for max_bytes in [1024, 0] {
        let (addr, server) = spawn_single_http_response(raw).await;
        let adapter = proxy_adapter(addr);
        let (bytes, ct) =
            download_media_url_with_limit(&adapter, "http://93.184.216.34/pic.png", max_bytes)
                .await
                .unwrap();
        assert_eq!(bytes, b"PNG!");
        assert_eq!(ct.as_deref(), Some("image/png"));
        server.finish().await;
    }
}

#[cfg(any(feature = "wecom", feature = "wecom-callback", feature = "weixin"))]
#[tokio::test]
async fn write_temp_image_file_in_covers_success_and_write_error() {
    let dir = tempfile::tempdir().unwrap();
    let written = write_temp_image_file_in(dir.path(), "test_img", "photo.jpg", b"IMG")
        .await
        .unwrap();
    assert_eq!(std::fs::read(&written).unwrap(), b"IMG");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&written).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    // create_new refuses to overwrite an existing file (or symlink target).
    let err = write_temp_image_file_at(&written, b"OVERWRITE")
        .await
        .unwrap_err();
    assert!(err.to_string().contains("Failed to write temp image file"));
    assert_eq!(tokio::fs::read(&written).await.unwrap(), b"IMG");

    // Write failure removes the partially written temp file.
    let err = finish_temp_image_write(&written, Err(std::io::Error::other("simulated failure")))
        .await
        .unwrap_err();
    assert!(err.to_string().contains("simulated failure"));
    assert!(!written.exists());

    let not_a_dir = dir.path().join("blocker");
    tokio::fs::write(&not_a_dir, b"file").await.unwrap();
    let err = write_temp_image_file_in(&not_a_dir, "test_img", "photo.png", b"IMG")
        .await
        .unwrap_err();
    assert!(err.to_string().contains("Failed to write temp image file"));
}
