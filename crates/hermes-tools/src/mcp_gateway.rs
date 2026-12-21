//! The `mcp` gateway tool (`mcp_tool_mode: gateway`).
//!
//! The model sees this one tool in place of every MCP server's tools: it
//! searches them (compact index or lossless full entries), inspects specific
//! tools losslessly, then calls one by its registered name. The tool list sent
//! to the provider stays constant however many servers connect, fail or change
//! their tools, so the provider's prompt cache keeps hitting.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use async_trait::async_trait;
use hermes_core::{JsonSchema, ToolError, ToolHandler, ToolSchema};
use serde_json::{json, Value};

use crate::registry::{ToolRegistry, WeakToolRegistry};

/// The gateway's tool name. MCP server tools are `mcp_<server>_<tool>`.
pub const MCP_GATEWAY_TOOL: &str = "mcp";
/// The gateway's toolset. MCP server toolsets are `mcp-<server>`.
pub const MCP_GATEWAY_TOOLSET: &str = "mcp";

const DEFAULT_LIMIT: usize = 10;
const MAX_LIMIT: usize = 50;
const MAX_INSPECT: usize = 10;
/// Preview length used only in `detail: "index"` cards; `truncated: true`
/// tells the caller to use `action: "inspect"` for the full verbatim text.
const INDEX_SUMMARY_CHARS: usize = 160;

/// The MCP tool names the gateway may search, inspect and call now.
pub type McpGatewayScope = Arc<dyn Fn(&ToolRegistry) -> HashSet<String> + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SearchDetail {
    Full,
    Index,
}

/// Whether `name` is a tool an MCP server supplied (toolset `mcp-<server>`).
pub fn is_mcp_server_tool(registry: &ToolRegistry, name: &str) -> bool {
    registry
        .get_tool(name)
        .is_some_and(|tool| tool.toolset.starts_with("mcp-"))
}

/// Whether the session runs in gateway mode.
pub fn is_mcp_gateway_registered(registry: &ToolRegistry) -> bool {
    registry
        .get_tool(MCP_GATEWAY_TOOL)
        .is_some_and(|tool| tool.toolset == MCP_GATEWAY_TOOLSET)
}

/// Register the gateway in `registry`. `servers` are the configured server
/// names, named in its description; `scope` decides what it can reach.
pub fn register_mcp_gateway(registry: &ToolRegistry, servers: &[String], scope: McpGatewayScope) {
    let mut servers = servers.to_vec();
    servers.sort();
    let description = format!(
        "Search, inspect and call the tools of the MCP servers ({}). Call with action 'search' \
         (use detail 'index' for compact cards without schemas or 'full' for lossless \
         definitions), action 'inspect' to fetch full verbatim descriptions and input schemas \
         for specific tool names, then action 'call' with the tool's name and arguments.",
        servers.join(", ")
    );
    let parameters: JsonSchema = serde_json::from_value(json!({
        "type": "object",
        "properties": {
            "action": {"type": "string", "enum": ["search", "inspect", "call"]},
            "query": {
                "type": "string",
                "description": "search: words matching tool names, parameter names or descriptions"
            },
            "limit": {
                "type": "integer",
                "description": "search: max tools to return (default 10, at most 50)"
            },
            "detail": {
                "type": "string",
                "enum": ["full", "index"],
                "description": "search: 'full' (default, lossless) or 'index' (compact cards)"
            },
            "tool": {
                "type": "string",
                "description": "inspect or call: the tool name a search returned"
            },
            "tools": {
                "type": "array",
                "items": {"type": "string"},
                "description": "inspect: up to 10 tool names for lossless definitions and schemas"
            },
            "arguments": {
                "type": "object",
                "description": "call: arguments matching the tool's input schema"
            }
        },
        "required": ["action"]
    }))
    .expect("gateway schema");
    let schema = ToolSchema::new(MCP_GATEWAY_TOOL, description, parameters);
    register_handler(registry, schema, scope);
}

/// Give the registered gateway a new scope, as after a config change. Its
/// schema stays, so the tool list stays byte-identical. False when no
/// gateway is registered.
pub fn rescope_mcp_gateway(registry: &ToolRegistry, scope: McpGatewayScope) -> bool {
    let schema = is_mcp_gateway_registered(registry).then(|| {
        registry
            .get_definitions()
            .into_iter()
            .find(|schema| schema.name == MCP_GATEWAY_TOOL)
    });
    match schema.flatten() {
        Some(schema) => {
            register_handler(registry, schema, scope);
            true
        }
        None => false,
    }
}

/// Build an MCP gateway handler for `registry` enforcing `scope`, without
/// mutating the registered gateway entry. Used so cron bridges can scope `"mcp"`
/// to the cron platform without disturbing the interactive CLI gateway.
pub fn scoped_mcp_gateway_handler(
    registry: &ToolRegistry,
    scope: McpGatewayScope,
) -> Option<Arc<dyn ToolHandler>> {
    if !is_mcp_gateway_registered(registry) {
        return None;
    }
    let schema = registry
        .get_definitions()
        .into_iter()
        .find(|schema| schema.name == MCP_GATEWAY_TOOL)?;
    Some(Arc::new(McpGateway {
        registry: registry.downgrade(),
        scope,
        schema,
    }))
}

fn register_handler(registry: &ToolRegistry, schema: ToolSchema, scope: McpGatewayScope) {
    let description = schema.description.clone();
    let handler: Arc<dyn ToolHandler> = Arc::new(McpGateway {
        registry: registry.downgrade(),
        scope,
        schema: schema.clone(),
    });
    // Replaced in place, with no deregister, so no call finds it missing.
    registry.set_passthrough_handler(&handler);
    registry.register(
        MCP_GATEWAY_TOOL,
        MCP_GATEWAY_TOOLSET,
        schema,
        handler,
        Arc::new(|| true),
        Vec::new(),
        true,
        description,
        "mcp",
        // The inner tool's own limit applies; a second cut here would hide
        // how much the first one removed.
        Some(usize::MAX),
    );
}

struct McpGateway {
    // Weak: the registry holds this handler, and a strong handle would keep
    // the registry, its MCP clients and their server processes alive.
    registry: WeakToolRegistry,
    scope: McpGatewayScope,
    schema: ToolSchema,
}

#[async_trait]
impl ToolHandler for McpGateway {
    async fn execute(&self, params: Value) -> Result<String, ToolError> {
        let registry = self.registry.upgrade_for_call()?;
        let scope = (self.scope)(&registry);
        match params.get("action").and_then(Value::as_str) {
            Some("search") => {
                let query = params.get("query").and_then(Value::as_str).unwrap_or("");
                let limit = params
                    .get("limit")
                    .and_then(Value::as_u64)
                    .map_or(DEFAULT_LIMIT, |n| (n as usize).clamp(1, MAX_LIMIT));
                let detail = parse_search_detail(params.get("detail"))?;
                Ok(search(&registry, &scope, query, limit, detail).to_string())
            }
            Some("inspect") => {
                let requested = parse_inspect_names(&params)?;
                Ok(inspect(&registry, &scope, &requested).to_string())
            }
            Some("call") => execute_call(&registry, &scope, &params).await,
            _ => Err(ToolError::InvalidParams(
                "action must be 'search', 'inspect' or 'call'".to_string(),
            )),
        }
    }

    fn schema(&self) -> ToolSchema {
        self.schema.clone()
    }
}

async fn execute_call(
    registry: &ToolRegistry,
    scope: &HashSet<String>,
    params: &Value,
) -> Result<String, ToolError> {
    let tool = params
        .get("tool")
        .and_then(Value::as_str)
        .ok_or_else(|| ToolError::InvalidParams("call needs 'tool'".to_string()))?;
    if !scope.contains(tool) {
        return Err(ToolError::NotFound(format!(
            "'{tool}' is not an MCP tool this session can call; use action 'search' to find one"
        )));
    }
    let arguments = match params.get("arguments") {
        None | Some(Value::Null) => json!({}),
        // Some models send the arguments as a JSON string.
        Some(Value::String(raw)) => serde_json::from_str(raw).map_err(|e| {
            ToolError::InvalidParams(format!("'arguments' is not a JSON object: {e}"))
        })?,
        Some(other) => other.clone(),
    };
    // Through the registry, so the tool's own policy, secret
    // refusal, masking and size limit apply as to a direct call.
    Ok(registry.dispatch_async(tool, arguments).await)
}

fn parse_search_detail(raw: Option<&Value>) -> Result<SearchDetail, ToolError> {
    match raw {
        None | Some(Value::Null) => Ok(SearchDetail::Full),
        Some(Value::String(mode)) if mode == "full" => Ok(SearchDetail::Full),
        Some(Value::String(mode)) if mode == "index" => Ok(SearchDetail::Index),
        _ => Err(ToolError::InvalidParams(
            "detail must be 'full' or 'index'".to_string(),
        )),
    }
}

fn parse_inspect_names(params: &Value) -> Result<Vec<String>, ToolError> {
    let mut names = Vec::new();
    let mut seen = HashSet::new();
    if let Some(single) = params.get("tool").filter(|v| !v.is_null()) {
        let name = single
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| ToolError::InvalidParams("'tool' must be a non-empty string".into()))?;
        if seen.insert(name.to_string()) {
            names.push(name.to_string());
        }
    }
    if let Some(list) = params.get("tools").filter(|v| !v.is_null()) {
        let arr = list.as_array().ok_or_else(|| {
            ToolError::InvalidParams("'tools' must be an array of strings".into())
        })?;
        for item in arr {
            let name = item
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    ToolError::InvalidParams("'tools' entries must be non-empty strings".into())
                })?;
            if seen.insert(name.to_string()) {
                names.push(name.to_string());
            }
        }
    }
    if names.is_empty() {
        return Err(ToolError::InvalidParams(
            "inspect needs 'tool' or a non-empty 'tools' array".to_string(),
        ));
    }
    if names.len() > MAX_INSPECT {
        return Err(ToolError::InvalidParams(format!(
            "inspect accepts at most {MAX_INSPECT} tool names"
        )));
    }
    Ok(names)
}

fn query_tokens(query: &str) -> Vec<String> {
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

fn sorted_parameter_names(schema: &ToolSchema) -> Vec<String> {
    let mut names: Vec<String> = schema
        .parameters
        .properties
        .as_ref()
        .map(|props| props.keys().cloned().collect())
        .unwrap_or_default();
    names.sort();
    names
}

fn search_score(schema: &ToolSchema, tokens: &[String], param_names: &[String]) -> usize {
    if tokens.is_empty() {
        return 0;
    }
    let name_lower = schema.name.to_lowercase();
    let desc_lower = schema.description.to_lowercase();
    let params_lower = param_names.join(" ").to_lowercase();
    let mut score = 0usize;
    for token in tokens {
        let mut matched = false;
        if name_lower.contains(token.as_str()) {
            score += 4;
            matched = true;
        }
        if params_lower.contains(token.as_str()) {
            score += 2;
            matched = true;
        }
        if !matched && desc_lower.contains(token.as_str()) {
            score += 1;
        }
    }
    score
}

fn index_card(schema: &ToolSchema, param_names: Vec<String>) -> Value {
    let mut chars = schema.description.chars();
    let summary: String = chars.by_ref().take(INDEX_SUMMARY_CHARS).collect();
    let truncated = chars.next().is_some();
    let schema_bytes = serde_json::to_vec(&schema.parameters).map_or(0, |buf| buf.len());
    let required = schema.parameters.required.as_deref().unwrap_or(&[]);
    json!({
        "name": schema.name,
        "summary": summary,
        "truncated": truncated,
        "description_bytes": schema.description.len(),
        "schema_bytes": schema_bytes,
        "parameter_names": param_names,
        "required": required,
    })
}

fn lossless_entry(schema: &ToolSchema) -> Value {
    json!({
        "name": schema.name,
        "description": schema.description,
        "parameters": schema.parameters,
    })
}

/// The tools in `scope` matching most of `query`'s tokens, then by name.
fn search(
    registry: &ToolRegistry,
    scope: &HashSet<String>,
    query: &str,
    limit: usize,
    detail: SearchDetail,
) -> Value {
    let tokens = query_tokens(query);
    let mut hits: Vec<(usize, ToolSchema, Vec<String>)> = registry
        .get_definitions()
        .into_iter()
        .filter(|schema| scope.contains(&schema.name))
        .filter_map(|schema| {
            let param_names = sorted_parameter_names(&schema);
            let score = search_score(&schema, &tokens, &param_names);
            (tokens.is_empty() || score > 0).then_some((score, schema, param_names))
        })
        .collect();
    hits.sort_by(|(a, x, _), (b, y, _)| b.cmp(a).then_with(|| x.name.cmp(&y.name)));
    let total = hits.len();
    let tools: Vec<Value> = hits
        .into_iter()
        .take(limit)
        .map(|(_, schema, param_names)| match detail {
            SearchDetail::Full => lossless_entry(&schema),
            SearchDetail::Index => index_card(&schema, param_names),
        })
        .collect();
    let mode = match detail {
        SearchDetail::Full => "full",
        SearchDetail::Index => "index",
    };
    json!({ "tools": tools, "total": total, "detail": mode })
}

/// Fetch exact, untruncated descriptions and input schemas for specific in-scope tools.
fn inspect(registry: &ToolRegistry, scope: &HashSet<String>, requested: &[String]) -> Value {
    let by_name: HashMap<String, ToolSchema> = registry
        .get_definitions()
        .into_iter()
        .filter(|schema| scope.contains(&schema.name))
        .map(|schema| (schema.name.clone(), schema))
        .collect();
    let mut tools = Vec::new();
    let mut missing = Vec::new();
    for name in requested {
        if let Some(schema) = by_name.get(name) {
            tools.push(lossless_entry(schema));
        } else {
            missing.push(name.clone());
        }
    }
    json!({ "tools": tools, "missing": missing })
}

#[cfg(test)]
mod tests;
