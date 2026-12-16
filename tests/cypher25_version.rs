use cypher_rs_zk::ast::QueryOption;
use cypher_rs_zk::parse;

#[test]
fn cypher_25_option_is_preserved_with_new_syntax() {
    let query = parse("CYPHER 25 LET 1 AS value RETURN value").unwrap();
    assert!(matches!(
        query.options.first(),
        Some(QueryOption::Cypher { version: Some(version), .. }) if version == "25"
    ));
}

#[test]
fn cypher_25_option_composes_with_subqueries() {
    let query = parse("CYPHER 25 CALL { RETURN 1 }").unwrap();
    assert!(matches!(
        query.options.first(),
        Some(QueryOption::Cypher { .. })
    ));
}

#[test]
fn rejects_unknown_cypher_versions() {
    assert!(parse("CYPHER 99 RETURN 1").is_err());
}

#[test]
fn explicit_older_versions_reject_cypher25_clauses() {
    assert!(parse("CYPHER 5 LET 1 AS value RETURN value").is_err());
    assert!(parse("CYPHER 25 LET 1 AS value RETURN value").is_ok());
}

#[test]
fn explicit_older_versions_reject_subquery_expressions() {
    assert!(parse("CYPHER 5 RETURN EXISTS { RETURN 1 }").is_err());
    assert!(parse("CYPHER 25 RETURN EXISTS { RETURN 1 }").is_ok());
}

#[test]
fn explicit_older_versions_reject_more_cypher25_clauses() {
    assert!(parse("CYPHER 5 USE `analytics` RETURN 1").is_err());
    assert!(parse("CYPHER 5 CALL { RETURN 1 }").is_err());
    assert!(parse("CYPHER 5 INSERT (n:User)").is_err());
    assert!(parse("CYPHER 5 WHEN true THEN RETURN 1").is_err());
    assert!(parse("CYPHER 25 WHEN true THEN RETURN 1").is_ok());
}

#[test]
fn explicit_older_versions_reject_cypher25_management_extensions() {
    assert!(parse("CYPHER 5 SHOW ROLES AS COMMANDS").is_err());
    assert!(parse("CYPHER 25 SHOW ROLES AS COMMANDS").is_ok());
}

#[test]
fn omitted_version_keeps_existing_extension_behavior() {
    assert!(parse("LET 1 AS value RETURN value").is_ok());
    assert!(parse("CALL { RETURN 1 }").is_ok());
}

#[test]
fn rejects_multiple_cypher_version_declarations() {
    assert!(parse("CYPHER 25 CYPHER 5 RETURN 1").is_err());
}

#[test]
fn explicit_legacy_versions_allow_cypher25_keywords_as_identifiers() {
    for version in ["3.5", "4.4", "5"] {
        let source =
            format!("CYPHER {version} MATCH (lEt:USE) RETURN lEt.INSERT AS NEXT, $LET, {{use: 1}}");
        assert!(parse(&source).is_ok(), "{source}");
        assert!(parse(&format!("CYPHER {version} RETURN FINISH, REPLACE")).is_ok());
    }
}

#[test]
fn cypher25_preserves_keyword_boundaries_and_contextual_names() {
    for prefix in ["", "CYPHER 25 ", "CYPHER 025.0 "] {
        for keyword in ["lEt", "USE", "NEXT", "INSERT"] {
            assert!(parse(&format!("{prefix}RETURN {keyword}")).is_err());
            assert!(parse(&format!("{prefix}RETURN `{keyword}`, {keyword}é")).is_ok());
        }
        assert!(parse(&format!("{prefix}RETURN FINISH, replace('a', 'a', 'b')")).is_ok());
    }
    assert!(parse("CYPHER 5 RETURN CASE WHEN true THEN 1 ELSE 2 END").is_ok());
    assert!(parse("CYPHER 025.0 LET 1 AS value RETURN value").is_ok());
}

#[test]
fn keyword_mode_is_selected_per_statement() {
    let query = parse(
        "EXPLAIN CYPHER runtime=slotted /* version */ CYPHER 5 RETURN LET; \
         CYPHER 25 LET 1 AS value RETURN value; CYPHER 5 RETURN NEXT;",
    )
    .unwrap();
    assert_eq!(query.statement_count(), 3);
    assert!(parse("CYPHER 5 RETURN LET; RETURN LET").is_err());
    assert!(parse("CYPHER 5 RETURN LET; CYPHER 25 RETURN LET").is_err());
}

#[test]
fn cypher25_syntax_is_detected_inside_nested_expressions_and_clauses() {
    for source in [
        "RETURN [EXISTS { RETURN 1 }]",
        "RETURN coalesce(COUNT { RETURN 1 }, 0)",
        "FOREACH (x IN [1] | INSERT (n))",
    ] {
        let error = parse(&format!("CYPHER 5 {source}")).unwrap_err();
        assert!(error.to_string().contains("requires CYPHER 25"), "{error}");
        assert!(parse(&format!("CYPHER 25 {source}")).is_ok(), "{source}");
    }
    assert!(parse("CYPHER 5 RETURN count(1), 'LET', `NEXT`").is_ok());
}
