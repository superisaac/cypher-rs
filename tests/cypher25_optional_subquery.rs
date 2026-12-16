use cypher_rs_zk::ast::Clause;
use cypher_rs_zk::plan::Plan;
use cypher_rs_zk::{analyze, parse, plan};

#[test]
fn parses_optional_subquery() {
    let query = parse("OPTIONAL CALL { MATCH (n) RETURN n }").unwrap();
    assert!(matches!(query.clauses[0], Clause::OptionalSubquery(_)));
    assert!(!analyze(&query).has_errors());
    let logical = plan(&query).unwrap();
    assert!(matches!(logical, Plan::Optional { .. }));
}

#[test]
fn validates_clause_placement_inside_optional_subqueries() {
    assert!(parse("OPTIONAL CALL { RETURN 1 FINISH RETURN 2 }").is_err());
}

#[test]
fn rejects_duplicate_optional_subquery_outputs() {
    let query = parse("OPTIONAL CALL { RETURN 1 AS value, 2 AS value }").unwrap();
    assert!(
        analyze(&query)
            .errors()
            .any(|issue| issue.code == "DUPLICATE_SUBQUERY_OUTPUT")
    );
}
