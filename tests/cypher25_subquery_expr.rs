use cypher_rs_zk::ast::{Expr, SubqueryExprKind};
use cypher_rs_zk::{analyze, parse};

#[test]
fn parses_exists_subquery_expression() {
    let query = parse("RETURN EXISTS { MATCH (n) RETURN n }").unwrap();
    let expr = match &query.clauses[0] {
        cypher_rs_zk::ast::Clause::Return(ret) => &ret.items[0].expr,
        _ => panic!("expected RETURN"),
    };
    assert!(matches!(
        expr,
        Expr::Subquery {
            kind: SubqueryExprKind::Exists,
            clauses,
        } if clauses.len() == 2
    ));
    assert!(!analyze(&query).has_errors());
}

#[test]
fn parses_count_subquery_expression() {
    let query = parse("RETURN COUNT { MATCH (n) RETURN n }").unwrap();
    let Expr::Subquery { clauses, .. } = (match &query.clauses[0] {
        cypher_rs_zk::ast::Clause::Return(ret) => &ret.items[0].expr,
        _ => panic!("expected RETURN"),
    }) else {
        panic!("expected subquery expression")
    };
    assert_eq!(clauses.len(), 2);
    assert!(!analyze(&query).has_errors());
}

#[test]
fn subquery_expressions_isolate_inner_bindings() {
    let query = parse("MATCH (outer) RETURN EXISTS { RETURN outer }").unwrap();
    assert!(!analyze(&query).has_errors());

    let leaking = parse("RETURN EXISTS { MATCH (inner) RETURN inner }, inner").unwrap();
    assert!(analyze(&leaking).has_errors());
}

#[test]
fn validates_clause_placement_inside_subquery_expressions() {
    assert!(parse("RETURN EXISTS { RETURN 1 FINISH RETURN 2 }").is_err());
}
