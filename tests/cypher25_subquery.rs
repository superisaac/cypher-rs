use cypher_rs_zk::ast::Clause;
use cypher_rs_zk::{analyze, parse, plan};

#[test]
fn parses_and_plans_call_subquery() {
    let query = parse("CALL { MATCH (n) RETURN n }").unwrap();
    assert!(matches!(query.clauses[0], Clause::Subquery(_)));
    assert!(!analyze(&query).has_errors());
    assert!(plan(&query).unwrap().to_string().contains("Subquery"));
}

#[test]
fn procedure_calls_remain_distinct() {
    let query = parse("CALL db.labels() YIELD label RETURN label").unwrap();
    assert!(matches!(query.clauses[0], Clause::Call(_)));
}

#[test]
fn subqueries_can_read_outer_bindings_without_leaking_inner_bindings() {
    let query = parse("MATCH (outer) CALL { RETURN outer } RETURN outer").unwrap();
    assert!(!analyze(&query).has_errors());

    let leaking = parse("CALL { MATCH (inner) RETURN inner } RETURN inner").unwrap();
    assert!(analyze(&leaking).has_errors());
}

#[test]
fn validates_clause_placement_inside_call_subqueries() {
    assert!(parse("CALL { RETURN 1 FINISH RETURN 2 }").is_err());
}
