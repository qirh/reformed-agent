//! Shared platform helper functions.
//!
//! Common text manipulation utilities used across platform adapters.

use std::sync::LazyLock;

use regex::Regex;

use crate::adapter::BasePlatformAdapter;

#[path = "media_markers.rs"]
mod media_markers;

static URL_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"https?://[^\s<>\[\](){}]+").expect("valid regex"));
static MARKDOWN_IMAGE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"!\[[^\]]*\]\(([^)]+)\)").expect("valid regex"));
static INLINE_MD_IMAGE_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"!\[([^\]]*)\]\((https?://[^\s)]+)\)").expect("valid regex"));
static INLINE_HTML_IMAGE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"<img[^>]*\bsrc=["']?(https?://[^"' >]+)["']?[^>]*>"#).expect("valid regex")
});

/// Write downloaded remote image bytes to a unique temporary file under `dir`,
/// preserving the extension from `file_name` (defaulting to `png`).
#[cfg(any(feature = "wecom", feature = "wecom-callback", feature = "weixin"))]
pub(crate) async fn write_temp_image_file_in(
    dir: &std::path::Path,
    prefix: &str,
    file_name: &str,
    bytes: &[u8],
) -> Result<std::path::PathBuf, hermes_core::errors::GatewayError> {
    let ext = std::path::Path::new(file_name)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("png");
    let temp_path = dir.join(format!("{prefix}_{}.{ext}", uuid::Uuid::new_v4()));
    write_temp_image_file_at(&temp_path, bytes).await?;
    Ok(temp_path)
}

#[cfg(any(feature = "wecom", feature = "wecom-callback", feature = "weixin"))]
async fn write_temp_image_file_at(
    temp_path: &std::path::Path,
    bytes: &[u8],
) -> Result<(), hermes_core::errors::GatewayError> {
    use tokio::io::AsyncWriteExt;
    let mut opts = tokio::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    opts.mode(0o600);
    let mut file = opts.open(temp_path).await.map_err(|e| {
        hermes_core::errors::GatewayError::SendFailed(format!(
            "Failed to write temp image file: {e}"
        ))
    })?;
    let write_res = async move {
        file.write_all(bytes).await?;
        file.flush().await
    }
    .await;
    finish_temp_image_write(temp_path, write_res).await
}

#[cfg(any(feature = "wecom", feature = "wecom-callback", feature = "weixin"))]
async fn finish_temp_image_write(
    temp_path: &std::path::Path,
    write_res: std::io::Result<()>,
) -> Result<(), hermes_core::errors::GatewayError> {
    if let Err(e) = write_res {
        let _ = tokio::fs::remove_file(temp_path).await;
        return Err(hermes_core::errors::GatewayError::SendFailed(format!(
            "Failed to write temp image file: {e}"
        )));
    }
    Ok(())
}

/// Write downloaded remote image bytes to a unique temporary file in the system
/// temp directory.
#[cfg(any(feature = "wecom", feature = "wecom-callback", feature = "weixin"))]
pub(crate) async fn write_temp_image_file(
    prefix: &str,
    file_name: &str,
    bytes: &[u8],
) -> Result<std::path::PathBuf, hermes_core::errors::GatewayError> {
    write_temp_image_file_in(&std::env::temp_dir(), prefix, file_name, bytes).await
}

/// Image reference extracted from generated markdown / HTML.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineImageRef {
    pub url: String,
    pub alt_text: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaMarkerRef {
    pub path: String,
    pub as_voice: bool,
}

/// Split a long message into chunks that respect word and sentence boundaries.
///
/// Prefers breaking at sentence endings (`. `, `! `, `? `), then at newlines,
/// then at word boundaries (spaces), and only hard-splits as a last resort.
pub fn split_long_message(text: &str, max_len: usize) -> Vec<String> {
    if max_len == 0 {
        return vec![text.to_string()];
    }
    if text.len() <= max_len {
        return vec![text.to_string()];
    }

    let mut chunks = Vec::new();
    let mut remaining = text;

    while !remaining.is_empty() {
        if remaining.len() <= max_len {
            chunks.push(remaining.to_string());
            break;
        }

        // Cut on a character boundary; take at least one character.
        let mut hard_cut = remaining.floor_char_boundary(max_len);
        if hard_cut == 0 {
            hard_cut = remaining.ceil_char_boundary(1);
        }
        let window = &remaining[..hard_cut];

        // Try sentence boundary first
        let break_at = find_last_sentence_break(window)
            .or_else(|| window.rfind('\n'))
            .or_else(|| window.rfind(' '))
            .unwrap_or(hard_cut);

        let break_at = if break_at == 0 { hard_cut } else { break_at };

        chunks.push(remaining[..break_at].trim_end().to_string());
        remaining = remaining[break_at..].trim_start();
    }

    chunks
}

fn find_last_sentence_break(text: &str) -> Option<usize> {
    let terminators = [". ", "! ", "? ", ".\n", "!\n", "?\n"];
    terminators
        .iter()
        .filter_map(|t| text.rfind(t).map(|i| i + t.len()))
        .max()
}

/// Escape Markdown special characters.
pub fn escape_markdown(text: &str) -> String {
    const SPECIAL_CHARS: &[char] = &[
        '\\', '`', '*', '_', '{', '}', '[', ']', '(', ')', '#', '+', '-', '.', '!', '|', '~', '>',
    ];

    let mut result = String::with_capacity(text.len() + text.len() / 8);
    for ch in text.chars() {
        if SPECIAL_CHARS.contains(&ch) {
            result.push('\\');
        }
        result.push(ch);
    }
    result
}

/// Truncate text to `max_len` characters, appending an ellipsis if truncated.
pub fn truncate_with_ellipsis(text: &str, max_len: usize) -> String {
    if max_len < 4 {
        return text.chars().take(max_len).collect();
    }
    if text.len() <= max_len {
        return text.to_string();
    }

    let truncated = &text[..text.floor_char_boundary(max_len - 3)];
    // Try to break at a word boundary
    let break_at = truncated.rfind(' ').unwrap_or(truncated.len());
    format!("{}...", &truncated[..break_at])
}

/// Extract all URLs from text.
pub fn extract_urls(text: &str) -> Vec<String> {
    URL_RE
        .find_iter(text)
        .map(|m| m.as_str().to_string())
        .collect()
}

/// Extract markdown image links from text.
///
/// Returns `(cleaned_text, image_urls)` where only image tags of the form
/// `![alt](url)` are removed from the cleaned text. Normal markdown links
/// `[text](url)` are preserved.
pub fn extract_markdown_images(text: &str) -> (String, Vec<String>) {
    let mut images = Vec::new();

    let cleaned = MARKDOWN_IMAGE_RE
        .replace_all(text, |caps: &regex::Captures| {
            if let Some(url) = caps.get(1).map(|m| m.as_str().trim()) {
                images.push(url.to_string());
            }
            ""
        })
        .to_string();

    let cleaned = cleaned
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim()
        .to_string();
    (cleaned, images)
}

fn looks_like_image_url(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    if lower.contains("fal.media")
        || lower.contains("fal-cdn")
        || lower.contains("replicate.delivery")
    {
        return true;
    }
    let base = lower.split('?').next().unwrap_or(lower.as_str());
    [
        ".png", ".jpg", ".jpeg", ".gif", ".webp", ".bmp", ".svg", ".avif", ".heic", ".heif",
        ".tiff", ".tif",
    ]
    .iter()
    .any(|ext| base.ends_with(ext))
}

/// Download a remote media URL into memory while enforcing the gateway media cap.
///
/// Some platform APIs require uploading downloaded image bytes through their
/// native file endpoint. Keep those paths bounded even when the response omits
/// or lies about `Content-Length`. The URL comes from the agent, so it and
/// every redirect hop must pass the shared `url_safety` check.
pub async fn download_media_url(
    adapter: &BasePlatformAdapter,
    url: &str,
) -> Result<(Vec<u8>, Option<String>), String> {
    download_media_url_with_limit(adapter, url, crate::media::DEFAULT_INBOUND_MEDIA_MAX_BYTES).await
}

fn check_content_length(content_length: Option<u64>, max_bytes: u64) -> Result<(), String> {
    if let Some(len) = content_length.filter(|&len| max_bytes > 0 && len > max_bytes) {
        return Err(format!(
            "Content-Length {len} exceeds media cap {max_bytes}"
        ));
    }
    Ok(())
}

pub async fn download_media_url_with_limit(
    adapter: &BasePlatformAdapter,
    url: &str,
    max_bytes: u64,
) -> Result<(Vec<u8>, Option<String>), String> {
    crate::media::check_media_url(url)?;
    let client = adapter.media_client().map_err(|e| e.to_string())?;
    let resp = client.get(url).send().await.map_err(|e| {
        // A refused redirect's reason is the error's source.
        let cause = std::error::Error::source(&e)
            .map(|cause| format!(": {cause}"))
            .unwrap_or_default();
        format!("request failed: {e}{cause}")
    })?;
    if !resp.status().is_success() {
        return Err(format!("status {}", resp.status()));
    }

    check_content_length(resp.content_length(), max_bytes)?;

    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|h| h.to_str().ok())
        .map(|s| s.to_string());

    let mut resp = resp;
    let mut bytes = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("read body failed: {e}"))?
    {
        let next_len = bytes
            .len()
            .checked_add(chunk.len())
            .ok_or_else(|| "media body size overflow".to_string())?;
        if max_bytes > 0 && next_len as u64 > max_bytes {
            return Err(format!(
                "downloaded body {next_len} exceeds media cap {max_bytes}"
            ));
        }
        bytes.extend_from_slice(&chunk);
    }

    if bytes.is_empty() {
        return Err("empty body".to_string());
    }
    Ok((bytes, content_type))
}

/// Extract inline images from markdown and HTML.
///
/// Supports:
/// - Markdown images: `![alt](https://...)`
/// - HTML images: `<img src="https://...">`
///
/// Returns `(cleaned_text, images)` where matched image tags are removed from
/// the text and captured in `images`.
pub fn extract_inline_images(text: &str) -> (String, Vec<InlineImageRef>) {
    let mut images: Vec<InlineImageRef> = Vec::new();

    let without_md = INLINE_MD_IMAGE_RE
        .replace_all(text, |caps: &regex::Captures| {
            let url = caps.get(2).map(|m| m.as_str().trim()).unwrap_or_default();
            let alt = caps
                .get(1)
                .map(|m| m.as_str().trim())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string());
            if looks_like_image_url(url) {
                images.push(InlineImageRef {
                    url: url.to_string(),
                    alt_text: alt,
                });
                "".to_string()
            } else {
                caps.get(0)
                    .map(|m| m.as_str().to_string())
                    .unwrap_or_default()
            }
        })
        .to_string();

    let without_html = INLINE_HTML_IMAGE_RE
        .replace_all(&without_md, |caps: &regex::Captures| {
            let url = caps.get(1).map(|m| m.as_str().trim()).unwrap_or_default();
            if looks_like_image_url(url) {
                images.push(InlineImageRef {
                    url: url.to_string(),
                    alt_text: None,
                });
                "".to_string()
            } else {
                caps.get(0)
                    .map(|m| m.as_str().to_string())
                    .unwrap_or_default()
            }
        })
        .to_string();

    let cleaned = without_html
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim()
        .to_string();

    (cleaned, images)
}

/// Extract `MEDIA:<path>` output markers and `[[audio_as_voice]]` directives.
///
/// Tool backends such as browser screenshots and TTS can return media paths
/// inside tool JSON or plain text. The gateway strips these markers from the
/// chat text and delivers the local paths through platform-native file APIs.
pub fn extract_media_markers(text: &str) -> (String, Vec<MediaMarkerRef>) {
    media_markers::extract_media_markers(text)
}

/// Format a code block with optional language tag.
pub fn format_code_block(code: &str, lang: Option<&str>) -> String {
    match lang {
        Some(l) if !l.is_empty() => format!("```{}\n{}\n```", l, code),
        _ => format!("```\n{}\n```", code),
    }
}

/// Sanitize HTML by stripping tags, comments, and script/style blocks into
/// whitespace-normalized text (replacing stripped markup and `&nbsp;` with
/// spaces) with common HTML entities decoded.
pub fn sanitize_html(text: &str) -> String {
    let stripped = hermes_core::html_strip::strip_html_to_text(text).replace("&nbsp;", " ");
    let cleaned = stripped.split_whitespace().collect::<Vec<_>>().join(" ");
    // Decode common HTML entities (decode `&amp;` last to avoid double-unescaping).
    cleaned
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

/// Estimate reading time in seconds for the given text.
///
/// Assumes an average reading speed of 200 words per minute.
pub fn estimate_read_time(text: &str) -> u32 {
    let word_count = text.split_whitespace().count() as f64;
    let minutes = word_count / 200.0;
    (minutes * 60.0).ceil() as u32
}

/// Detect MIME type from a file extension.
pub fn mime_from_extension(ext: &str) -> &'static str {
    match ext.to_lowercase().as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "mov" => "video/quicktime",
        "avi" => "video/x-msvideo",
        "mp3" => "audio/mpeg",
        "ogg" | "oga" => "audio/ogg",
        "wav" => "audio/wav",
        "flac" => "audio/flac",
        "aac" => "audio/aac",
        "pdf" => "application/pdf",
        "doc" | "docx" => "application/msword",
        "xls" | "xlsx" => "application/vnd.ms-excel",
        "zip" => "application/zip",
        "json" => "application/json",
        "xml" => "application/xml",
        "txt" => "text/plain",
        "html" | "htm" => "text/html",
        "csv" => "text/csv",
        _ => "application/octet-stream",
    }
}

/// Determine the file's media category from its extension.
pub fn media_category(ext: &str) -> &'static str {
    match ext.to_lowercase().as_str() {
        "jpg" | "jpeg" | "png" | "gif" | "webp" | "svg" | "bmp" | "tiff" => "image",
        "mp4" | "webm" | "mov" | "avi" | "mkv" => "video",
        "mp3" | "ogg" | "oga" | "wav" | "flac" | "aac" | "m4a" => "audio",
        _ => "document",
    }
}

/// Asks WeCom for an access token. The API takes the corp secret in the query
/// string, so a failure's error leaves the request URL out.
#[cfg(any(feature = "wecom", feature = "wecom-callback"))]
pub(crate) async fn wecom_access_token_reply(
    client: &reqwest::Client,
    api_base: &str,
    corp_id: &str,
    corp_secret: &str,
) -> Result<serde_json::Value, reqwest::Error> {
    client
        .get(format!("{api_base}/gettoken"))
        .query(&[("corpid", corp_id), ("corpsecret", corp_secret)])
        .send()
        .await
        .map_err(reqwest::Error::without_url)?
        .json()
        .await
        .map_err(reqwest::Error::without_url)
}

#[cfg(test)]
#[path = "helpers_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "media_markers_tests.rs"]
mod media_markers_tests;
