//! Linear-time parser for `MEDIA:<path>` output markers and `[[audio_as_voice]]` directives.
//!
//! Strips optional Markdown emphasis/quote wrappers (`**MEDIA:/x.pdf**`, `_MEDIA:/x.pdf_`,
//! `` `MEDIA:/x.pdf` ``, `MEDIA:**/x.pdf**`), handles quoted and spaced Unicode paths, preserves
//! underscore suffixes after extensions (`report.pdf_backup`), separates multiple `MEDIA:`
//! markers on the same line and stops before unbalanced surrounding container delimiters so
//! balanced filename brackets stay intact.

use std::borrow::Cow;
use std::sync::LazyLock;

use regex::Regex;

use super::MediaMarkerRef;

const VOICE_DIRECTIVE: &str = "[[audio_as_voice]]";
const MEDIA_PREFIX: &str = "MEDIA:";
const MAX_WRAPPER_LEN: usize = 3;

static BLANK_LINES_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\r?\n(?:[ \t]*\r?\n)+").expect("valid regex"));

enum DelimitedPayload {
    NotDelimited,
    Empty,
    Matched(String, usize),
}

fn is_wrapper_byte(b: u8) -> bool {
    matches!(b, b'`' | b'"' | b'\'' | b'*' | b'_')
}

fn is_quote_byte(b: u8) -> bool {
    matches!(b, b'`' | b'"' | b'\'')
}

fn find_line_end(s: &str, start: usize) -> usize {
    s[start..]
        .find(['\r', '\n'])
        .map_or(s.len(), |offset| start + offset)
}

fn leading_wrapper_start(s: &str, floor: usize, media_pos: usize) -> usize {
    let wrap_len = s[floor..media_pos]
        .bytes()
        .rev()
        .take(MAX_WRAPPER_LEN)
        .take_while(|&b| is_wrapper_byte(b))
        .count();
    let start = media_pos - wrap_len;
    if s[floor..start]
        .chars()
        .next_back()
        .is_some_and(char::is_alphanumeric)
    {
        media_pos
    } else {
        start
    }
}

fn is_underscore_close_boundary(tail: &str) -> bool {
    let mut chars = tail.chars();
    match chars.next() {
        None => true,
        Some('.') => !chars.next().is_some_and(char::is_alphanumeric),
        Some(c) => !c.is_alphanumeric() && !matches!(c, '_' | '/' | '\\'),
    }
}

fn find_closing_wrapper(slice: &str, closing: &str) -> Option<usize> {
    let target = closing.as_bytes();
    if target.is_empty() {
        return None;
    }
    let requires_boundary = target.iter().all(|&b| b == b'_');
    slice
        .as_bytes()
        .get(1..)?
        .windows(target.len())
        .enumerate()
        .find_map(|(idx, window)| {
            let pos = idx + 1;
            let after = pos + target.len();
            (window == target
                && (!requires_boundary || is_underscore_close_boundary(&slice[after..])))
            .then_some(pos)
        })
}

fn find_unbalanced_closer(slice: &str) -> Option<usize> {
    let (mut parens, mut brackets, mut braces) = (0_usize, 0_usize, 0_usize);
    for (idx, b) in slice.bytes().enumerate() {
        match b {
            b'(' => parens += 1,
            b'[' => brackets += 1,
            b'{' => braces += 1,
            b')' if parens > 0 => parens -= 1,
            b']' if brackets > 0 => brackets -= 1,
            b'}' if braces > 0 => braces -= 1,
            b')' | b']' | b'}' => return Some(idx),
            _ => {}
        }
    }
    None
}

fn find_statement_semicolon(slice: &str) -> Option<usize> {
    let bytes = slice.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b';'
            && bytes
                .get(idx + 1)
                .is_none_or(|next| matches!(next, b' ' | b'\t'))
        {
            return Some(idx);
        }
    }
    None
}

fn parse_quoted_payload(
    s: &str,
    leading: &str,
    payload_start: usize,
    line_end: usize,
) -> DelimitedPayload {
    let quote = s.as_bytes()[payload_start];
    if !is_quote_byte(quote) {
        return DelimitedPayload::NotDelimited;
    }
    let Some(rel_close) = s[payload_start + 1..line_end].find(quote as char) else {
        return DelimitedPayload::NotDelimited;
    };
    let close_pos = payload_start + 1 + rel_close;
    let path = s[payload_start + 1..close_pos].trim().to_string();
    if path.is_empty() {
        return DelimitedPayload::Empty;
    }
    let closing: String = leading.chars().rev().collect();
    let mut end = close_pos + 1;
    if s[end..line_end].starts_with(&closing) {
        end += closing.len();
    }
    if s.as_bytes().get(end) == Some(&b',')
        && s.as_bytes()
            .get(end + 1)
            .is_none_or(|b| matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
    {
        end += 1;
    }
    DelimitedPayload::Matched(path, end)
}

fn parse_inner_emphasis(s: &str, payload_start: usize, span_end: usize) -> DelimitedPayload {
    let slice = &s[payload_start..span_end];
    let Some(&first) = slice.as_bytes().first() else {
        return DelimitedPayload::NotDelimited;
    };
    if !matches!(first, b'*' | b'_') {
        return DelimitedPayload::NotDelimited;
    }
    let wrap_len = slice
        .bytes()
        .take(MAX_WRAPPER_LEN)
        .take_while(|&b| b == first)
        .count();
    let wrapper = &slice[..wrap_len];
    let inner_start = payload_start + wrap_len;
    let Some(rel_close) = find_closing_wrapper(&s[inner_start..span_end], wrapper) else {
        return DelimitedPayload::NotDelimited;
    };
    let path = s[inner_start..inner_start + rel_close].trim().to_string();
    if path.is_empty() {
        DelimitedPayload::Empty
    } else {
        DelimitedPayload::Matched(path, inner_start + rel_close + wrap_len)
    }
}

fn unquoted_span_end(
    s: &str,
    leading: &str,
    payload_start: usize,
    line_end: usize,
) -> (usize, Option<usize>) {
    let mut span_end = line_end;
    if let Some(rel_next) = s[payload_start..span_end].find(MEDIA_PREFIX) {
        let next_media = payload_start + rel_next;
        span_end = leading_wrapper_start(s, payload_start, next_media);
    }
    let closing: String = leading.chars().rev().collect();
    if let Some(rel_close) = find_closing_wrapper(&s[payload_start..span_end], &closing) {
        let close_pos = payload_start + rel_close;
        return (close_pos, Some(close_pos + closing.len()));
    }
    if let Some(closer) = find_unbalanced_closer(&s[payload_start..span_end]) {
        span_end = payload_start + closer;
    }
    if let Some(semi) = find_statement_semicolon(&s[payload_start..span_end]) {
        span_end = payload_start + semi;
    }
    (span_end, None)
}

fn trim_unquoted_path(
    s: &str,
    leading: &str,
    payload_start: usize,
    span_end: usize,
    explicit_consumed: Option<usize>,
) -> Option<(String, usize)> {
    let without_ws = s[payload_start..span_end].trim_end_matches([' ', '\t']);
    let consumed_end = explicit_consumed.unwrap_or(payload_start + without_ws.len());
    let trim_underscores = leading.contains('_');
    let path = without_ws
        .trim_end_matches(|c| {
            matches!(c, ',' | '.' | '`' | '"' | '\'' | '*') || (c == '_' && trim_underscores)
        })
        .trim_start_matches(['`', '"', '\''])
        .trim()
        .to_string();
    (!path.is_empty()).then_some((path, consumed_end))
}

fn parse_marker_payload(
    s: &str,
    leading: &str,
    payload_start: usize,
    line_end: usize,
) -> Option<(String, usize)> {
    if payload_start == line_end {
        return None;
    }
    match parse_quoted_payload(s, leading, payload_start, line_end) {
        DelimitedPayload::Matched(path, end) => return Some((path, end)),
        DelimitedPayload::Empty => return None,
        DelimitedPayload::NotDelimited => {}
    }
    let (span_end, explicit_consumed) = unquoted_span_end(s, leading, payload_start, line_end);
    if leading.is_empty() {
        match parse_inner_emphasis(s, payload_start, span_end) {
            DelimitedPayload::Matched(path, end) => return Some((path, end)),
            DelimitedPayload::Empty => return None,
            DelimitedPayload::NotDelimited => {}
        }
    }
    trim_unquoted_path(s, leading, payload_start, span_end, explicit_consumed)
}

/// Extracts `MEDIA:<path>` markers and `[[audio_as_voice]]` directives from `text`.
pub(super) fn extract_media_markers(text: &str) -> (String, Vec<MediaMarkerRef>) {
    let as_voice = text.contains(VOICE_DIRECTIVE);
    let without_voice: Cow<'_, str> = if as_voice {
        Cow::Owned(text.replace(VOICE_DIRECTIVE, ""))
    } else {
        Cow::Borrowed(text)
    };
    let mut cleaned = String::with_capacity(without_voice.len());
    let mut media = Vec::new();
    let mut cursor = 0;
    let mut line_end = 0;

    while let Some(rel_pos) = without_voice[cursor..].find(MEDIA_PREFIX) {
        let media_pos = cursor + rel_pos;
        let wrap_start = leading_wrapper_start(&without_voice, cursor, media_pos);
        let leading = &without_voice[wrap_start..media_pos];
        let after_prefix = media_pos.saturating_add(MEDIA_PREFIX.len());
        let hspace = without_voice[after_prefix..]
            .bytes()
            .take_while(|&b| matches!(b, b' ' | b'\t'))
            .count();
        let payload_start = after_prefix + hspace;
        if media_pos >= line_end {
            line_end = find_line_end(&without_voice, payload_start);
        }

        if let Some((path, consumed_end)) =
            parse_marker_payload(&without_voice, leading, payload_start, line_end)
        {
            cleaned.push_str(&without_voice[cursor..wrap_start]);
            media.push(MediaMarkerRef { path, as_voice });
            cursor = consumed_end.max(after_prefix);
        } else {
            cleaned.push_str(&without_voice[cursor..after_prefix]);
            cursor = after_prefix;
        }
    }

    cleaned.push_str(&without_voice[cursor..]);
    let normalized = BLANK_LINES_RE
        .replace_all(&cleaned, "\n\n")
        .trim()
        .to_string();
    (normalized, media)
}
