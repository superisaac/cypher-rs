use cypher_rs_zk::ast::Clause;
use cypher_rs_zk::{analyze, parse, plan};

#[test]
fn parses_let_and_preserves_existing_scope() {
    let query = parse("MATCH (n) LET n.name AS name RETURN name").unwrap();
    assert!(matches!(query.clauses[1], Clause::Let(_)));
    let analysis = analyze(&query);
    assert!(!analysis.has_errors(), "{analysis:?}");
    assert!(plan(&query).is_ok());
}

#[test]
fn parses_multiple_let_bindings_in_order() {
    let query = parse("LET 1 AS a, a + 1 AS b RETURN b").unwrap();
    match &query.clauses[0] {
        Clause::Let(items) => {
            assert_eq!(items.len(), 2);
            assert_eq!(items[0].alias.as_deref(), Some("a"));
            assert_eq!(items[1].alias.as_deref(), Some("b"));
        }
        other => panic!("expected LET, got {other:?}"),
    }
    assert!(!analyze(&query).has_errors());
}

#[test]
fn let_is_not_accepted_as_an_unescaped_identifier() {
    assert!(parse("RETURN LET").is_err());
    assert!(parse("RETURN `LET`").is_ok());
}

#[test]
fn rejects_duplicate_let_bindings_during_analysis() {
    let query = parse("LET 1 AS value, 2 AS value RETURN value").unwrap();
    assert!(
        analyze(&query)
            .errors()
            .any(|issue| issue.code == "DUPLICATE_LET_BINDING")
    );
}
