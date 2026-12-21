//! Lossless MCP tool selection for direct tool-list planning.
//!
//! Instead of truncating tool descriptions or schemas (which drops trailing
//! guidance suffixes and fails to shrink large JSON schemas), this selector
//! chooses which in-scope MCP tools are emitted whilst preserving every
//! selected `ToolSchema` byte-for-byte. Built-in tools and underlying
//! `ToolRegistry` entries are never altered.

use std::collections::HashSet;
use std::sync::Arc;

use hermes_config::GatewayConfig;
use hermes_core::ToolSchema;
use hermes_tools::mcp_gateway::{is_mcp_gateway_registered, is_mcp_server_tool};
use hermes_tools::ToolRegistry;

use crate::resolve_platform_tool_schemas;

/// Inputs for lossless MCP tool selection over a platform's allowed tools.
#[derive(Debug, Clone, Copy)]
pub struct McpSelectionRequest<'a> {
    /// Turn or task text used for Unicode-safe lexical ranking.
    pub query: &'a str,
    /// In-scope MCP tool names that must always be included verbatim.
    pub pinned_tools: &'a HashSet<String>,
    /// Optional cap on non-pinned MCP tools emitted alongside built-ins.
    pub max_tools: Option<usize>,
    /// Optional soft serialized-JSON byte budget across emitted MCP tools.
    /// Never truncates a tool and keeps at least the top matching tool when
    /// one exists.
    pub soft_max_bytes: Option<usize>,
}

impl<'a> McpSelectionRequest<'a> {
    /// Create a lossless selection request with no tool count or byte cap.
    #[must_use]
    pub fn new(query: &'a str, pinned_tools: &'a HashSet<String>) -> Self {
        Self {
            query,
            pinned_tools,
            max_tools: None,
            soft_max_bytes: None,
        }
    }
}

/// Output of [`select_platform_tool_schemas`] with exact serialized byte counts.
#[derive(Debug, Clone, PartialEq)]
pub struct McpSelectionReport {
    /// Deterministically sorted tool schemas (built-ins + verbatim selected MCP tools).
    pub schemas: Vec<ToolSchema>,
    /// Number of in-scope MCP tools before selection (0 in gateway mode).
    pub total_mcp_candidates: usize,
    /// Number of MCP tools emitted verbatim in `schemas`.
    pub selected_mcp_count: usize,
    /// Number of in-scope MCP tools omitted by selection.
    pub omitted_mcp_count: usize,
    /// Exact UTF-8 JSON byte length of `schemas`.
    pub total_json_bytes: usize,
    /// Exact UTF-8 JSON byte length of the selected MCP schemas alone.
    pub mcp_json_bytes: usize,
}

/// Select in-scope platform tool schemas without mutating or truncating any
/// emitted tool definition.
///
/// In gateway mode (`mcp_tool_mode: gateway`), returns the resolved platform
/// tool schemas unchanged because the single `mcp` tool already replaces every
/// MCP server tool. In direct mode, built-in tools are preserved verbatim,
/// in-scope `pinned_tools` are kept verbatim, and remaining MCP candidates are
/// ranked against `request.query` across tool names, parameter names and full
/// descriptions (including trailing guidance suffixes).
#[must_use]
pub fn select_platform_tool_schemas(
    config: &GatewayConfig,
    platform: &str,
    registry: &Arc<ToolRegistry>,
    request: &McpSelectionRequest<'_>,
) -> McpSelectionReport {
    let resolved = resolve_platform_tool_schemas(config, platform, registry);
    if is_mcp_gateway_registered(registry) {
        let total_json_bytes = serialized_json_bytes(&resolved);
        return McpSelectionReport {
            schemas: resolved,
            total_mcp_candidates: 0,
            selected_mcp_count: 0,
            omitted_mcp_count: 0,
            total_json_bytes,
            mcp_json_bytes: 0,
        };
    }

    let (mut builtins, mcp_candidates): (Vec<ToolSchema>, Vec<ToolSchema>) = resolved
        .into_iter()
        .partition(|schema| !is_mcp_server_tool(registry, &schema.name));
    let total_mcp_candidates = mcp_candidates.len();
    let selected_mcp = pick_lossless_mcp_tools(mcp_candidates, request);
    let selected_mcp_count = selected_mcp.len();
    let mcp_json_bytes = serialized_json_bytes(&selected_mcp);
    builtins.extend(selected_mcp);
    builtins.sort_by(|a, b| a.name.cmp(&b.name));
    let total_json_bytes = serialized_json_bytes(&builtins);

    McpSelectionReport {
        schemas: builtins,
        total_mcp_candidates,
        selected_mcp_count,
        omitted_mcp_count: total_mcp_candidates.saturating_sub(selected_mcp_count),
        total_json_bytes,
        mcp_json_bytes,
    }
}

fn pick_lossless_mcp_tools(
    candidates: Vec<ToolSchema>,
    request: &McpSelectionRequest<'_>,
) -> Vec<ToolSchema> {
    let (mut selected, unpinned): (Vec<ToolSchema>, Vec<ToolSchema>) = candidates
        .into_iter()
        .partition(|schema| request.pinned_tools.contains(&schema.name));
    let tokens = tokenize_query(request.query);
    let normalized_query = request.query.trim().to_lowercase();
    let mut ranked: Vec<(usize, ToolSchema)> = unpinned
        .into_iter()
        .filter_map(|schema| {
            let score = score_candidate(&schema, &normalized_query, &tokens);
            (tokens.is_empty() || score > 0).then_some((score, schema))
        })
        .collect();
    ranked.sort_by(|(a, x), (b, y)| b.cmp(a).then_with(|| x.name.cmp(&y.name)));

    let pin_satisfies_floor = selected
        .iter()
        .any(|schema| tokens.is_empty() || score_candidate(schema, &normalized_query, &tokens) > 0);
    let mut mcp_bytes = serialized_json_bytes(&selected);
    let mut added_unpinned = 0usize;
    for (_, schema) in ranked {
        if request.max_tools.is_some_and(|cap| added_unpinned >= cap) {
            break;
        }
        let cand_bytes = serialized_schema_bytes(&schema);
        // `mcp_bytes` starts at 2 (`[]`); each item after the first adds 1 byte for `,`.
        let framing = usize::from(!selected.is_empty());
        let next_bytes = mcp_bytes.saturating_add(cand_bytes).saturating_add(framing);
        let exceeds_budget = request
            .soft_max_bytes
            .is_some_and(|budget| next_bytes > budget);
        if exceeds_budget && (pin_satisfies_floor || added_unpinned > 0) {
            continue;
        }
        mcp_bytes = next_bytes;
        selected.push(schema);
        added_unpinned += 1;
    }
    selected
}

fn tokenize_query(query: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut tokens = Vec::new();
    for raw in query.split(|c: char| !c.is_alphanumeric()) {
        if raw.is_empty() {
            continue;
        }
        let lower = raw.to_lowercase();
        if seen.insert(lower.clone()) {
            tokens.push(lower);
        }
    }
    tokens
}

fn score_candidate(schema: &ToolSchema, normalized_query: &str, tokens: &[String]) -> usize {
    if tokens.is_empty() {
        return 0;
    }
    let name_lower = schema.name.to_lowercase();
    let desc_lower = schema.description.to_lowercase();
    let param_names: Vec<String> = schema
        .parameters
        .properties
        .as_ref()
        .map(|props| props.keys().map(|k| k.to_lowercase()).collect())
        .unwrap_or_default();

    let mut score = usize::from(name_lower == normalized_query).saturating_mul(100);
    for token in tokens {
        if name_lower.contains(token.as_str()) {
            score += 10;
        }
        if param_names.iter().any(|p| p.contains(token.as_str())) {
            score += 6;
        }
        if desc_lower.contains(token.as_str()) {
            score += 3;
        }
    }
    score
}

fn serialized_schema_bytes(schema: &ToolSchema) -> usize {
    serde_json::to_vec(schema).map_or(0, |buf| buf.len())
}

fn serialized_json_bytes(schemas: &[ToolSchema]) -> usize {
    serde_json::to_vec(schemas).map_or(0, |buf| buf.len())
}

#[cfg(test)]
#[path = "mcp_selection_boundary_tests.rs"]
mod boundary_tests;
