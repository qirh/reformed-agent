//! Boundary, scoring-weight, and framing-byte tests for lossless MCP tool selection.

use std::collections::HashSet;
use std::sync::Arc;

use async_trait::async_trait;
use hermes_config::GatewayConfig;
use hermes_core::{tool_schema, JsonSchema, ToolError, ToolHandler, ToolSchema};
use hermes_tools::ToolRegistry;
use serde_json::{json, Value};

use crate::mcp_selection::{select_platform_tool_schemas, McpSelectionRequest};

struct StubTool(ToolSchema);

#[async_trait]
impl ToolHandler for StubTool {
    async fn execute(&self, _params: Value) -> Result<String, ToolError> {
        Ok("ok".to_string())
    }

    fn schema(&self) -> ToolSchema {
        self.0.clone()
    }
}

fn add_mcp_tool(reg: &ToolRegistry, name: &str, desc: &str, params: JsonSchema) -> ToolSchema {
    let schema = tool_schema(name, desc, params);
    reg.register(
        name,
        "mcp-bound",
        schema.clone(),
        Arc::new(StubTool(schema.clone())),
        Arc::new(|| true),
        Vec::new(),
        true,
        desc,
        "x",
        None,
    );
    schema
}

#[test]
fn non_matching_tools_are_excluded_and_individual_field_weights_score_and_rank() {
    let cfg = GatewayConfig::default();
    let reg = Arc::new(ToolRegistry::new());
    add_mcp_tool(
        &reg,
        "mcp_alpha_only",
        "Unrelated text.",
        JsonSchema::new("object"),
    );
    let beta_params: JsonSchema = serde_json::from_value(json!({
        "type": "object",
        "properties": { "beta_field": { "type": "string" } }
    }))
    .expect("schema");
    add_mcp_tool(&reg, "mcp_second", "Unrelated text.", beta_params);
    add_mcp_tool(
        &reg,
        "mcp_third",
        "Mentions gamma detail only.",
        JsonSchema::new("object"),
    );
    add_mcp_tool(
        &reg,
        "mcp_zzz",
        "Nothing matches.",
        JsonSchema::new("object"),
    );

    let empty_pins = HashSet::new();
    for (query, expected) in [
        ("alpha", "mcp_alpha_only"),
        ("beta", "mcp_second"),
        ("gamma", "mcp_third"),
        ("MCP_SECOND", "mcp_second"),
        ("mcp_second_extra", "mcp_second"),
        ("mcp_ beta", "mcp_second"),
        ("a beta", "mcp_second"),
    ] {
        let req = McpSelectionRequest::new(query, &empty_pins);
        let report = select_platform_tool_schemas(&cfg, "cli", &reg, &req);
        assert_eq!(report.selected_mcp_count, 1, "query={query}");
        assert_eq!(report.schemas.len(), 1, "query={query}");
        assert_eq!(report.schemas[0].name, expected, "query={query}");
    }

    // Verify field ranking (exact name > name > param > desc) using shared query token.
    let rank_reg = Arc::new(ToolRegistry::new());
    add_mcp_tool(
        &rank_reg,
        "mcp_a_desc",
        "Probe description.",
        JsonSchema::new("object"),
    );
    let probe_params: JsonSchema = serde_json::from_value(json!({
        "type": "object",
        "properties": { "probe_id": { "type": "string" } }
    }))
    .expect("schema");
    add_mcp_tool(&rank_reg, "mcp_b_param", "Plain.", probe_params);
    add_mcp_tool(
        &rank_reg,
        "mcp_probe_name",
        "Plain.",
        JsonSchema::new("object"),
    );

    let mut top1 = McpSelectionRequest::new("probe", &empty_pins);
    top1.max_tools = Some(1);
    let r1 = select_platform_tool_schemas(&cfg, "cli", &rank_reg, &top1);
    assert_eq!(r1.schemas[0].name, "mcp_probe_name");

    let mut top2 = McpSelectionRequest::new("probe", &empty_pins);
    top2.max_tools = Some(2);
    let r2 = select_platform_tool_schemas(&cfg, "cli", &rank_reg, &top2);
    let names2: Vec<&str> = r2.schemas.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names2, vec!["mcp_b_param", "mcp_probe_name"]);
}

#[test]
fn soft_max_bytes_checks_exact_equality_comma_framing_and_reported_byte_totals() {
    let cfg = GatewayConfig::default();
    let reg = Arc::new(ToolRegistry::new());
    let s1 = add_mcp_tool(
        &reg,
        "mcp_b_1",
        "Shared budget token.",
        JsonSchema::new("object"),
    );
    let s2 = add_mcp_tool(
        &reg,
        "mcp_b_2",
        "Shared budget token.",
        JsonSchema::new("object"),
    );
    let s3 = add_mcp_tool(
        &reg,
        "mcp_b_3",
        "Shared budget token.",
        JsonSchema::new("object"),
    );

    let one_bytes = serde_json::to_vec(std::slice::from_ref(&s1))
        .expect("json")
        .len();
    let two_bytes = serde_json::to_vec(&[s1.clone(), s2.clone()])
        .expect("json")
        .len();
    let three_bytes = serde_json::to_vec(&[s1, s2, s3]).expect("json").len();
    let empty_pins = HashSet::new();

    // Exact equality fits two tools and reports exact serialized byte totals.
    let mut exact_two = McpSelectionRequest::new("budget", &empty_pins);
    exact_two.soft_max_bytes = Some(two_bytes);
    let rep_two = select_platform_tool_schemas(&cfg, "cli", &reg, &exact_two);
    assert_eq!(rep_two.selected_mcp_count, 2);
    assert_eq!(rep_two.mcp_json_bytes, two_bytes);
    assert_eq!(
        rep_two.total_json_bytes,
        serde_json::to_vec(&rep_two.schemas).expect("json").len()
    );

    // One byte below three tools rejects the third tool (proves comma framing byte).
    let mut under_three = McpSelectionRequest::new("budget", &empty_pins);
    under_three.soft_max_bytes = Some(three_bytes - 1);
    let rep_under_three = select_platform_tool_schemas(&cfg, "cli", &reg, &under_three);
    assert_eq!(rep_under_three.selected_mcp_count, 2);
    assert_eq!(rep_under_three.mcp_json_bytes, two_bytes);

    // With a matching pin already in `selected`, one byte below two tools rejects the second.
    let pins: HashSet<String> = ["mcp_b_1".to_string()].into();
    let mut pinned_under_two = McpSelectionRequest::new("budget", &pins);
    pinned_under_two.soft_max_bytes = Some(two_bytes - 1);
    let rep_pin = select_platform_tool_schemas(&cfg, "cli", &reg, &pinned_under_two);
    assert_eq!(rep_pin.selected_mcp_count, 1);
    assert_eq!(rep_pin.mcp_json_bytes, one_bytes);
}
