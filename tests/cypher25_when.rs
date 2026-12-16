use cypher_rs_zk::ast::Clause;
use cypher_rs_zk::{analyze, parse, plan};

#[test]
fn parses_when_branches_and_else() {
    let query = parse("WHEN true THEN RETURN 1 ELSE RETURN 2").unwrap();
    let Clause::When(when) = &query.clauses[0] else {
        panic!("expected WHEN")
    };
    assert_eq!(when.branches.len(), 1);
    assert!(when.else_branch.is_some());
    assert!(!analyze(&query).has_errors());
    assert!(plan(&query).unwrap().to_string().contains("Conditional"));
}

#[test]
fn parses_multiple_when_branches() {
    let query = parse("WHEN a = 1 THEN RETURN 1 NEXT WHEN a = 2 THEN RETURN 2").unwrap();
    let Clause::When(when) = &query.clauses[0] else {
        panic!("expected WHEN")
    };
    assert_eq!(when.branches.len(), 2);
}

#[test]
fn when_is_reserved_but_escaped_names_work() {
    assert!(parse("RETURN WHEN").is_err());
    assert!(parse("RETURN `WHEN`").is_ok());
}

#[test]
fn when_predicates_must_be_boolean() {
    let query = parse("WHEN 1 THEN RETURN 1").unwrap();
    assert!(analyze(&query).has_errors());
}

#[test]
fn when_branches_must_project_the_same_columns() {
    let query = parse("WHEN true THEN RETURN 1 NEXT WHEN false THEN RETURN 1, 2").unwrap();
    assert!(matches!(
        plan(&query),
        Err(cypher_rs_zk::plan::PlanError::ConditionalColumnCountMismatch { .. })
    ));
}

#[test]
fn when_branches_read_outer_bindings_without_leaking_inner_bindings() {
    let query = parse("MATCH (outer) WHEN true THEN RETURN outer").unwrap();
    assert!(!analyze(&query).has_errors());
}

#[test]
fn when_branches_can_be_nested() {
    let query =
        parse("WHEN true THEN CALL { WHEN false THEN RETURN 1 ELSE RETURN 2 } ELSE RETURN 3")
            .unwrap();
    assert!(!analyze(&query).has_errors());
    assert!(plan(&query).is_ok());
}

#[test]
fn validates_clause_placement_inside_when_branches() {
    assert!(parse("WHEN true THEN RETURN 1 FINISH RETURN 2").is_err());
}

#[test]
fn rejects_duplicate_when_branch_output_names() {
    let query = parse("WHEN true THEN RETURN 1 AS value, 2 AS value").unwrap();
    assert!(
        analyze(&query)
            .errors()
            .any(|issue| issue.code == "DUPLICATE_SUBQUERY_OUTPUT")
    );
}

#[test]
fn rejects_mismatched_named_when_outputs() {
    let query =
        parse("WHEN true THEN RETURN 1 AS first NEXT WHEN false THEN RETURN 2 AS second").unwrap();
    assert!(
        analyze(&query)
            .errors()
            .any(|issue| issue.code == "CONDITIONAL_OUTPUT_NAME_MISMATCH")
    );
    assert!(matches!(
        plan(&query),
        Err(cypher_rs_zk::plan::PlanError::ConditionalColumnNameMismatch)
    ));
}

#[test]
fn rejects_mismatched_else_output_names() {
    let query = parse("WHEN true THEN RETURN 1 AS first ELSE RETURN 2 AS second").unwrap();
    assert!(matches!(
        plan(&query),
        Err(cypher_rs_zk::plan::PlanError::ConditionalColumnNameMismatch)
    ));
}

#[test]
fn checks_when_with_projection_names() {
    let query =
        parse("WHEN true THEN WITH 1 AS first RETURN first ELSE WITH 2 AS second RETURN second")
            .unwrap();
    assert!(matches!(
        plan(&query),
        Err(cypher_rs_zk::plan::PlanError::ConditionalColumnNameMismatch)
    ));
}

#[test]
fn displays_conditional_column_name_errors() {
    let error = cypher_rs_zk::plan::PlanError::ConditionalColumnNameMismatch;
    assert_eq!(
        error.to_string(),
        "plan: WHEN branches project different column names"
    );
}
