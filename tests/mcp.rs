//! Integration tests for the `mcp` module.
//!
//! Compiled only when the `mcp` feature is on; otherwise CI without
//! the feature still passes (we just skip these). Run with:
//!     cargo test --features mcp --test mcp

#![cfg(feature = "mcp")]

use cypher_rs_zk::mcp::handle_request;
use serde_json::{Value, json};

fn req(method: &str, id: u64, params: Value) -> String {
    serde_json::to_string(&json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": params,
    }))
    .unwrap()
}

fn notif(method: &str) -> String {
    serde_json::to_string(&json!({
        "jsonrpc": "2.0",
        "method": method,
    }))
    .unwrap()
}

fn call(name: &str, args: Value) -> Value {
    let raw = handle_request(&req(
        "tools/call",
        1,
        json!({ "name": name, "arguments": args }),
    ))
    .expect("tools/call always responds");
    serde_json::from_str(&raw).expect("valid JSON")
}

fn call_text(name: &str, args: Value) -> Value {
    let resp = call(name, args);
    let text = resp["result"]["content"][0]["text"]
        .as_str()
        .expect("content[0].text is a string");
    serde_json::from_str(text).expect("tool returns JSON inside text")
}

// ---------- protocol envelope ----------

#[test]
fn initialize_returns_protocol_version_and_server_info() {
    let raw = handle_request(&req(
        "initialize",
        1,
        json!({
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": { "name": "tester", "version": "0.1" },
        }),
    ))
    .unwrap();
    let v: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(v["result"]["protocolVersion"], "2024-11-05");
    assert_eq!(v["result"]["serverInfo"]["name"], "cypher-rs");
    assert!(v["result"]["capabilities"]["tools"].is_object());
}

#[test]
fn notifications_initialized_yields_no_response() {
    assert!(handle_request(&notif("notifications/initialized")).is_none());
}

#[test]
fn ping_returns_empty_result() {
    let raw = handle_request(&req("ping", 2, json!({}))).unwrap();
    let v: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(v["result"], json!({}));
}

#[test]
fn tools_list_returns_all_eight_tools_with_object_schemas() {
    let raw = handle_request(&req("tools/list", 3, json!({}))).unwrap();
    let v: Value = serde_json::from_str(&raw).unwrap();
    let tools = v["result"]["tools"].as_array().expect("tools array");
    assert_eq!(tools.len(), 8, "expected 8 tools, got {}", tools.len());

    let expected: std::collections::HashSet<&str> = [
        "cypher_parse",
        "cypher_validate",
        "cypher_analyze",
        "cypher_plan",
        "cypher_optimize",
        "cypher_explain",
        "cypher_cost",
        "cypher_columns",
    ]
    .into_iter()
    .collect();
    let got: std::collections::HashSet<&str> =
        tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(got, expected);

    for t in tools {
        assert_eq!(t["inputSchema"]["type"], "object", "tool {}", t["name"]);
        let req_arr = t["inputSchema"]["required"].as_array().unwrap();
        assert!(
            req_arr.iter().any(|r| r == "query"),
            "tool {} should require query",
            t["name"]
        );
    }
}

#[test]
fn malformed_json_yields_parse_error() {
    let raw = handle_request("{not json").unwrap();
    let v: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(v["error"]["code"], -32700);
}

#[test]
fn unknown_method_yields_method_not_found() {
    let raw = handle_request(&req("totally/made/up", 9, json!({}))).unwrap();
    let v: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(v["error"]["code"], -32601);
}

#[test]
fn unknown_tool_yields_is_error_content() {
    let resp = call(
        "cypher_nonexistent",
        json!({ "query": "MATCH (n) RETURN n" }),
    );
    assert_eq!(resp["result"]["isError"], true);
}

#[test]
fn missing_query_argument_yields_is_error_content() {
    let resp = call("cypher_parse", json!({}));
    assert_eq!(resp["result"]["isError"], true);
}

// ---------- tool behavior ----------

const Q_OK: &str = "MATCH (u:User) WHERE u.id = $uid RETURN u.name";
const Q_OK_COMPLEX: &str =
    "MATCH (u:User)-[:FOLLOWS]->(f:User) WHERE u.id = $uid RETURN f.name AS name LIMIT 10";
const Q_BAD_SYNTAX: &str = "MATCH (u:User WHERE";

#[test]
fn parse_ok_query_returns_clause_count_and_ast() {
    let v = call_text("cypher_parse", json!({ "query": Q_OK }));
    assert_eq!(v["ok"], true);
    assert_eq!(v["statement_count"], 1);
    assert_eq!(v["option_count"], 0);
    assert_eq!(v["clause_count"], 3);
    assert!(v["ast"].as_str().unwrap().contains("Match"));
}

#[test]
fn parse_multiple_statements_returns_batch_counts() {
    let v = call_text(
        "cypher_parse",
        json!({ "query": "RETURN 1; MATCH (n) RETURN n;" }),
    );
    assert_eq!(v["ok"], true);
    assert_eq!(v["statement_count"], 2);
    assert_eq!(v["option_count"], 0);
    assert_eq!(v["clause_count"], 3);
}

#[test]
fn parse_reports_query_option_count() {
    let v = call_text(
        "cypher_parse",
        json!({ "query": "USING PERIODIC COMMIT 500 RETURN 1" }),
    );
    assert_eq!(v["ok"], true);
    assert_eq!(v["statement_count"], 1);
    assert_eq!(v["option_count"], 1);
    assert_eq!(v["clause_count"], 1);
}

#[test]
fn parse_admin_command_returns_structured_ast_counts() {
    let v = call_text(
        "cypher_parse",
        json!({ "query": "SHOW DATABASES YIELD name" }),
    );
    assert_eq!(v["ok"], true);
    assert_eq!(v["statement_count"], 1);
    assert_eq!(v["clause_count"], 1);
    assert!(v["ast"].as_str().unwrap().contains("ShowWithYield"));
}

#[test]
fn parse_bad_syntax_returns_ok_false_with_error() {
    let v = call_text("cypher_parse", json!({ "query": Q_BAD_SYNTAX }));
    assert_eq!(v["ok"], false);
    assert!(!v["error"].as_str().unwrap().is_empty());
}

#[test]
fn validate_clean_query_returns_valid_true() {
    let v = call_text("cypher_validate", json!({ "query": Q_OK }));
    assert_eq!(v["valid"], true);
    assert_eq!(v["parse_ok"], true);
    assert_eq!(v["analyze_ok"], true);
}

#[test]
fn validate_cypher25_let_returns_valid_true() {
    let v = call_text(
        "cypher_validate",
        json!({ "query": "CYPHER 25 LET 1 AS value RETURN value" }),
    );
    assert_eq!(v["valid"], true);
    assert_eq!(v["parse_ok"], true);
    assert_eq!(v["analyze_ok"], true);
}

#[test]
fn plan_cypher25_when_returns_conditional_tree() {
    let v = call_text(
        "cypher_plan",
        json!({ "query": "CYPHER 25 WHEN true THEN RETURN 1 ELSE RETURN 2" }),
    );
    assert!(v["plan"].as_str().unwrap().contains("Conditional"));
}

#[test]
fn parse_cypher25_subquery_returns_subquery_ast() {
    let v = call_text(
        "cypher_parse",
        json!({ "query": "CYPHER 25 CALL { MATCH (n) RETURN n }" }),
    );
    assert_eq!(v["ok"], true);
    assert!(v["ast"].as_str().unwrap().contains("Subquery"));
}

#[test]
fn parse_modern_schema_command_returns_structured_ast() {
    let v = call_text(
        "cypher_parse",
        json!({ "query": "CREATE VECTOR INDEX embedding FOR (n:Doc) ON (n.vector) OPTIONS { DIMENSIONS: 8 }" }),
    );
    assert_eq!(v["ok"], true);
    assert!(v["ast"].as_str().unwrap().contains("CreateVectorIndex"));
}

#[test]
fn validate_old_cypher_version_rejects_cypher25_syntax() {
    let v = call_text(
        "cypher_validate",
        json!({ "query": "CYPHER 5 WHEN true THEN RETURN 1" }),
    );
    assert_eq!(v["valid"], false);
    assert_eq!(v["parse_ok"], false);
    assert!(!v["errors"].as_array().unwrap().is_empty());
}

#[test]
fn analyze_cypher25_let_returns_binding() {
    let v = call_text(
        "cypher_analyze",
        json!({ "query": "CYPHER 25 LET 1 AS value RETURN value" }),
    );
    assert!(
        v["bindings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|binding| binding == "value")
    );
    assert!(v["issues"].as_array().unwrap().is_empty());
}

#[test]
fn analyze_cypher25_when_reports_predicate_diagnostic() {
    let v = call_text(
        "cypher_analyze",
        json!({ "query": "CYPHER 25 WHEN 1 THEN RETURN 1" }),
    );
    assert!(!v["issues"].as_array().unwrap().is_empty());
}

#[test]
fn cypher25_when_supports_cost_and_columns_tools() {
    let query = "CYPHER 25 WHEN true THEN RETURN 1 ELSE RETURN 2";
    let cost = call_text("cypher_cost", json!({ "query": query }));
    assert!(cost["cost"].as_f64().unwrap() >= 0.0);
    let columns = call_text("cypher_columns", json!({ "query": query }));
    assert!(columns["output_columns"].is_array());
}

#[test]
fn cypher25_when_supports_optimize_tool() {
    let v = call_text(
        "cypher_optimize",
        json!({ "query": "CYPHER 25 WHEN true THEN RETURN 1 ELSE RETURN 2" }),
    );
    assert!(v["before"].as_str().unwrap().contains("Conditional"));
    assert!(v["after"].as_str().unwrap().contains("Conditional"));
}

#[test]
fn cypher25_when_supports_explain_pipeline() {
    let v = call_text(
        "cypher_explain",
        json!({ "query": "CYPHER 25 WHEN true THEN RETURN 1 ELSE RETURN 2" }),
    );
    assert_eq!(v["parse"]["ok"], true);
    assert!(v["analyze"]["issues"].as_array().unwrap().is_empty());
    assert!(v["plan"].as_str().unwrap().contains("Conditional"));
    assert!(
        v["optimized_plan"]
            .as_str()
            .unwrap()
            .contains("Conditional")
    );
    assert!(v["cost"]["cost"].as_f64().unwrap() >= 0.0);
}

#[test]
fn mcp_plan_reports_management_boundary() {
    let response = call("cypher_plan", json!({ "query": "SHOW DATABASES" }));
    assert_eq!(response["result"]["isError"], true);
    assert!(
        response["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("administration")
    );
}

#[test]
fn validate_invalid_vector_options_reports_semantic_error() {
    let v = call_text(
        "cypher_validate",
        json!({ "query": "CREATE VECTOR INDEX embedding FOR (n:Doc) ON (n.vector) OPTIONS { DIMENSIONS: 0 }" }),
    );
    assert_eq!(v["parse_ok"], true);
    assert_eq!(v["analyze_ok"], false);
    assert!(
        v["errors"]
            .as_array()
            .unwrap()
            .iter()
            .any(|error| error["code"] == "INVALID_VECTOR_DIMENSIONS")
    );
}

#[test]
fn parse_duplicate_cypher_settings_reports_error() {
    let v = call_text(
        "cypher_parse",
        json!({ "query": "CYPHER runtime=slotted RUNTIME=interpreted RETURN 1" }),
    );
    assert_eq!(v["ok"], false);
    assert!(!v["error"].as_str().unwrap().is_empty());
}

#[test]
fn parse_duplicate_periodic_commit_reports_error() {
    let v = call_text(
        "cypher_parse",
        json!({ "query": "USING PERIODIC COMMIT USING PERIODIC COMMIT RETURN 1" }),
    );
    assert_eq!(v["ok"], false);
    assert!(!v["error"].as_str().unwrap().is_empty());
}

#[test]
fn parse_duplicate_explain_and_profile_reports_error() {
    for query in ["EXPLAIN EXPLAIN RETURN 1", "PROFILE PROFILE RETURN 1"] {
        let v = call_text("cypher_parse", json!({ "query": query }));
        assert_eq!(v["ok"], false, "unexpectedly parsed {query}");
        assert!(!v["error"].as_str().unwrap().is_empty());
    }
}

#[test]
fn mcp_explain_reports_management_boundary() {
    let v = call_text("cypher_explain", json!({ "query": "SHOW DATABASES" }));
    assert_eq!(v["stage_failed"], "plan");
    assert!(v["error"].as_str().unwrap().contains("administration"));
}

#[test]
fn mcp_profile_reports_management_boundary() {
    let response = call("cypher_plan", json!({ "query": "PROFILE SHOW DATABASES" }));
    assert_eq!(response["result"]["isError"], true);
    assert!(
        response["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("administration")
    );
}

#[test]
fn mcp_optimize_reports_management_boundary() {
    let response = call("cypher_optimize", json!({ "query": "SHOW DATABASES" }));
    assert_eq!(response["result"]["isError"], true);
    assert!(
        response["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("administration")
    );
}

#[test]
fn mcp_cost_reports_management_boundary() {
    let response = call("cypher_cost", json!({ "query": "SHOW DATABASES" }));
    assert_eq!(response["result"]["isError"], true);
    assert!(
        response["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("administration")
    );
}

#[test]
fn mcp_columns_reports_management_boundary() {
    let response = call("cypher_columns", json!({ "query": "SHOW DATABASES" }));
    assert_eq!(response["result"]["isError"], true);
    assert!(
        response["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("administration")
    );
}

#[test]
fn mcp_analyze_admin_command_returns_structured_result() {
    let v = call_text(
        "cypher_analyze",
        json!({ "query": "SHOW DATABASES YIELD name WHERE name = 'neo4j'" }),
    );
    assert!(v["issues"].as_array().unwrap().is_empty());
    assert!(v["bindings"].as_array().unwrap().is_empty());
}

#[test]
fn mcp_analyze_admin_yield_alias_returns_clean_result() {
    let v = call_text(
        "cypher_analyze",
        json!({ "query": "SHOW DATABASES YIELD name AS database_name WHERE database_name = 'neo4j' RETURN database_name" }),
    );
    assert!(v["issues"].as_array().unwrap().is_empty());
}

#[test]
fn mcp_analyze_admin_yield_alias_ordering_returns_clean_result() {
    let v = call_text(
        "cypher_analyze",
        json!({ "query": "SHOW DATABASES YIELD name AS database_name RETURN database_name ORDER BY database_name" }),
    );
    assert!(v["issues"].as_array().unwrap().is_empty());
}

#[test]
fn mcp_analyze_admin_yield_alias_paging_returns_clean_result() {
    let v = call_text(
        "cypher_analyze",
        json!({ "query": "SHOW DATABASES YIELD name AS database_name RETURN database_name SKIP 1 LIMIT 2" }),
    );
    assert!(v["issues"].as_array().unwrap().is_empty());
}

#[test]
fn parse_duplicate_show_yield_binding_reports_error() {
    let v = call_text(
        "cypher_parse",
        json!({ "query": "SHOW DATABASES YIELD name, name" }),
    );
    assert_eq!(v["ok"], false);
    assert!(
        v["error"]
            .as_str()
            .unwrap()
            .contains("duplicate result column")
    );
}

#[test]
fn parse_duplicate_show_yield_alias_reports_error() {
    let v = call_text(
        "cypher_parse",
        json!({ "query": "SHOW DATABASES YIELD name AS value, type AS value" }),
    );
    assert_eq!(v["ok"], false);
    assert!(
        v["error"]
            .as_str()
            .unwrap()
            .contains("duplicate result column")
    );
}

#[test]
fn validate_unparseable_query_returns_parse_error() {
    let v = call_text("cypher_validate", json!({ "query": Q_BAD_SYNTAX }));
    assert_eq!(v["valid"], false);
    assert_eq!(v["parse_ok"], false);
    assert_eq!(v["errors"][0]["code"], "parse_error");
}

#[test]
fn analyze_returns_bindings_for_match_pattern() {
    let v = call_text("cypher_analyze", json!({ "query": Q_OK_COMPLEX }));
    let bindings: Vec<&str> = v["bindings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b.as_str().unwrap())
        .collect();
    assert!(bindings.contains(&"u"));
    assert!(bindings.contains(&"f"));
    assert!(v["issues"].is_array());
}

#[test]
fn plan_returns_tree_string() {
    let v = call_text("cypher_plan", json!({ "query": Q_OK_COMPLEX }));
    assert_eq!(v["optimized"], false);
    let plan = v["plan"].as_str().unwrap();
    assert!(plan.contains("Scan") || plan.contains("Limit"));
}

#[test]
fn plan_with_optimize_flag_marks_response() {
    let v = call_text(
        "cypher_plan",
        json!({ "query": Q_OK_COMPLEX, "optimize": true }),
    );
    assert_eq!(v["optimized"], true);
}

#[test]
fn optimize_returns_before_and_after() {
    let v = call_text("cypher_optimize", json!({ "query": Q_OK_COMPLEX }));
    assert!(!v["before"].as_str().unwrap().is_empty());
    assert!(!v["after"].as_str().unwrap().is_empty());
    assert!(v["changed"].is_boolean());
}

#[test]
fn explain_returns_every_pipeline_stage() {
    let v = call_text("cypher_explain", json!({ "query": Q_OK_COMPLEX }));
    assert_eq!(v["parse"]["ok"], true);
    assert!(v["analyze"]["bindings"].is_array());
    assert!(v["plan"].is_string());
    assert!(v["optimized_plan"].is_string());
    assert!(v["cost"]["cost"].as_f64().unwrap() >= 0.0);
    assert!(v["output_columns"].is_array());
    assert!(v["required_input_columns"].is_array());
}

#[test]
fn explain_on_parse_failure_reports_stage_failed() {
    let v = call_text("cypher_explain", json!({ "query": Q_BAD_SYNTAX }));
    assert_eq!(v["stage_failed"], "parse");
    assert!(v["error"].is_string());
}

#[test]
fn cost_returns_cardinality_and_cost() {
    let v = call_text("cypher_cost", json!({ "query": Q_OK_COMPLEX }));
    assert!(v["cardinality"].as_f64().unwrap() >= 0.0);
    assert!(v["cost"].as_f64().unwrap() >= 0.0);
    assert_eq!(v["model"], "cardinality");
}

#[test]
fn columns_returns_output_and_required_input() {
    let v = call_text("cypher_columns", json!({ "query": Q_OK_COMPLEX }));
    assert!(v["output_columns"].is_array());
    assert!(v["required_input_columns"].is_array());
}
