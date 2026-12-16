use cypher_rs_zk::ast::Clause;
use cypher_rs_zk::{analyze, parse, plan};

#[test]
fn parses_use_before_match() {
    let query = parse("USE `analytics` MATCH (n) RETURN n").unwrap();
    assert!(matches!(query.clauses[0], Clause::Use(_)));
    assert!(!analyze(&query).has_errors());
    let logical = plan(&query).unwrap();
    assert!(logical.to_string().contains("Use {"));
}

#[test]
fn use_is_reserved_but_escaped_names_work() {
    assert!(parse("RETURN USE").is_err());
    assert!(parse("RETURN `USE`").is_ok());
}

#[test]
fn use_must_be_the_first_clause() {
    assert!(parse("MATCH (n) USE `analytics` RETURN n").is_err());
}
