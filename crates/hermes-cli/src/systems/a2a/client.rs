//! SSRF-guarded outbound A2A JSON-RPC 2.0 HTTP client.

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::Arc;
use std::time::Duration;

use hermes_core::AgentError;
use hermes_tools::tools::url_safety::SafePublicDnsResolver;
use reqwest::redirect::Policy;
use serde_json::{json, Value};
use uuid::Uuid;

use super::MAX_A2A_RESPONSE_BYTES;

const CLIENT_TIMEOUTS: (u64, u64) = (10, 30);

/// Options for outbound SSRF-guarded A2A JSON-RPC requests.
#[derive(Clone, Default)]
pub struct A2aClientOptions {
    pub bearer_token: Option<String>,
    pub allow_loopback_http: bool,
}

impl fmt::Debug for A2aClientOptions {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redacted = self.bearer_token.as_ref().map(|_| "[REDACTED]");
        formatter
            .debug_struct("A2aClientOptions")
            .field("bearer_token", &redacted)
            .field("allow_loopback_http", &self.allow_loopback_http)
            .finish()
    }
}

fn raw_authority(raw: &str) -> Option<&str> {
    let (_, after_scheme) = raw.split_once("://")?;
    let end = after_scheme
        .find(['/', '?', '#'])
        .unwrap_or(after_scheme.len());
    Some(&after_scheme[..end])
}

fn has_valid_raw_authority(raw: &str) -> bool {
    let Some(authority) = raw_authority(raw) else {
        return false;
    };
    if authority.is_empty()
        || authority.contains('@')
        || authority.contains('%')
        || authority.contains('\\')
        || authority.starts_with(':')
        || authority.ends_with(':')
        || authority
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return false;
    }
    let after_host = match authority.strip_prefix('[') {
        Some(bracketed) => match bracketed.split_once(']') {
            Some((_, tail)) if tail.is_empty() || tail.starts_with(':') => tail,
            _ => return false,
        },
        None => authority,
    };
    let Some((_, port)) = after_host.split_once(':') else {
        return true;
    };
    !port.is_empty()
        && !port.starts_with('0')
        && port.bytes().all(|byte| byte.is_ascii_digit())
        && port.parse::<u16>().is_ok()
}

fn is_non_public_ipv4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    let [a, b, c, _] = octets;
    ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_multicast()
        || ip.is_broadcast()
        || ip.is_documentation()
        || octets == [168, 63, 129, 16]
        || a == 0
        || a >= 240
        || (a == 100 && (64..=127).contains(&b))
        || (a == 198 && (18..=19).contains(&b))
        || (a == 192 && ((b == 0 && c == 0) || (b == 88 && c == 99)))
}

fn is_non_public_ipv6(ip: Ipv6Addr) -> bool {
    let segments = ip.segments();
    let embedded = match segments {
        [0x2002, high, low, ..] => Some(Ipv4Addr::from((u32::from(high) << 16) | u32::from(low))),
        [0x64, 0xff9b, 0, 0, 0, 0, ..] => Some(Ipv4Addr::from(u128::from(ip) as u32)),
        _ => ip.to_ipv4(),
    };
    if let Some(ipv4) = embedded {
        return is_non_public_ipv4(ipv4);
    }
    (segments[0] & 0xe000) != 0x2000
        || (segments[0] == 0x2001 && (segments[1] < 0x0200 || segments[1] == 0x0db8))
        || (segments[0] == 0x3fff && (segments[1] & 0xf000) == 0)
}

fn is_blocked_remote_host(host: &str) -> bool {
    let normalized = host
        .trim_matches(['[', ']'])
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if normalized.is_empty()
        || normalized == "localhost"
        || normalized.ends_with(".localhost")
        || matches!(
            normalized.as_str(),
            "localhost.localdomain"
                | "metadata.google.internal"
                | "metadata.goog"
                | "metadata.internal"
        )
    {
        return true;
    }
    normalized.parse::<IpAddr>().is_ok_and(|ip| match ip {
        IpAddr::V4(ipv4) => is_non_public_ipv4(ipv4),
        IpAddr::V6(ipv6) => is_non_public_ipv6(ipv6),
    })
}

/// Validates an outbound A2A endpoint URL with fail-closed SSRF protection.
pub fn validate_a2a_endpoint_url(
    raw: &str,
    allow_loopback_http: bool,
) -> Result<(reqwest::Url, bool), AgentError> {
    if !has_valid_raw_authority(raw) {
        return Err(AgentError::Config(
            "invalid A2A endpoint URL: malformed authority".to_string(),
        ));
    }
    let (url, loopback) = crate::http_client::parse_endpoint_url(raw)
        .map_err(|reason| AgentError::Config(format!("invalid A2A endpoint URL: {reason}")))?;
    let host = url.host_str().unwrap_or_default();
    if loopback {
        return allow_loopback_http.then_some((url, true)).ok_or_else(|| {
            AgentError::Config(
                "A2A endpoint blocked: loopback target requires allow_loopback_http".to_string(),
            )
        });
    }
    if url.scheme() != "https" {
        return Err(AgentError::Config(
            "A2A endpoint blocked: non-loopback target requires https://".to_string(),
        ));
    }
    if is_blocked_remote_host(host) {
        return Err(AgentError::Config(
            "A2A endpoint blocked: private, internal or reserved destination".to_string(),
        ));
    }
    Ok((url, false))
}

fn build_a2a_client(loopback: bool) -> Result<reqwest::Client, AgentError> {
    if loopback {
        return crate::http_client::build_http_client(Policy::none(), true, CLIENT_TIMEOUTS)
            .map_err(crate::http_client::map_client_err);
    }
    reqwest::Client::builder()
        .redirect(Policy::none())
        .referer(false)
        .no_proxy()
        .connect_timeout(Duration::from_secs(CLIENT_TIMEOUTS.0))
        .timeout(Duration::from_secs(CLIENT_TIMEOUTS.1))
        .dns_resolver(Arc::new(SafePublicDnsResolver::strict()))
        .build()
        .map_err(crate::http_client::map_client_err)
}

/// Sends an SSRF-guarded A2A JSON-RPC 2.0 POST request and returns the parsed JSON response.
pub async fn send_a2a_jsonrpc(
    endpoint_url: &str,
    method: &str,
    params: Value,
    options: &A2aClientOptions,
) -> Result<Value, AgentError> {
    let (url, loopback) = validate_a2a_endpoint_url(endpoint_url, options.allow_loopback_http)?;
    let client = build_a2a_client(loopback)?;
    let payload = json!({
        "jsonrpc": "2.0",
        "id": Uuid::new_v4().to_string(),
        "method": method,
        "params": params,
    });
    let mut request = client.post(url).json(&payload);
    if let Some(token) = options
        .bearer_token
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        request = request.bearer_auth(token);
    }
    let response = request
        .send()
        .await
        .map_err(|err| AgentError::Io(format!("A2A request send failed: {}", err.without_url())))?;
    read_json_response(response).await
}

async fn read_json_response(response: reqwest::Response) -> Result<Value, AgentError> {
    let status = response.status();
    if status.is_redirection() {
        return Err(AgentError::Io(format!(
            "A2A request refused redirect ({status})"
        )));
    }
    if !status.is_success() {
        return Err(AgentError::Io(format!(
            "A2A endpoint returned HTTP {status}"
        )));
    }
    if response
        .content_length()
        .is_some_and(|len| len > MAX_A2A_RESPONSE_BYTES as u64)
    {
        return Err(AgentError::Io(format!(
            "A2A response exceeded {MAX_A2A_RESPONSE_BYTES} bytes"
        )));
    }
    let (bytes, truncated) =
        crate::http_client::read_bounded_body(response, MAX_A2A_RESPONSE_BYTES)
            .await
            .map_err(|err| {
                AgentError::Io(format!("A2A response read failed: {}", err.without_url()))
            })?;
    if truncated {
        return Err(AgentError::Io(format!(
            "A2A response exceeded {MAX_A2A_RESPONSE_BYTES} bytes"
        )));
    }
    serde_json::from_slice(&bytes)
        .map_err(|err| AgentError::Io(format!("A2A response was not valid JSON: {err}")))
}

#[cfg(test)]
#[path = "client_tests.rs"]
mod tests;
