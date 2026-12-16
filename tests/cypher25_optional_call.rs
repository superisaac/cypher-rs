use cypher_rs_zk::ast::Clause;
use cypher_rs_zk::{analyze, parse, plan};

#[test]
fn parses_optional_procedure_call() {
    let query = parse("OPTIONAL CALL db.labels() YIELD label RETURN label").unwrap();
    assert!(matches!(query.clauses[0], Clause::Call(_)));
    assert!(!analyze(&query).has_errors());
    assert!(plan(&query).is_ok());
}

#[test]
fn ordinary_call_remains_unchanged() {
    let query = parse("CALL db.labels() YIELD label RETURN label").unwrap();
    assert!(matches!(query.clauses[0], Clause::Call(_)));
}
