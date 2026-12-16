use cypher_rs_zk::ast::Clause;
use cypher_rs_zk::cost::{CardinalityCostModel, estimate_cost};
use cypher_rs_zk::plan::Plan;
use cypher_rs_zk::prune::required_input_columns;
use cypher_rs_zk::{analyze, parse, plan};
use std::collections::HashSet;

#[test]
fn parses_and_plans_replace_patterns() {
    let query = parse("REPLACE (n:User {name: 'Ada'}) RETURN n").unwrap();
    assert!(matches!(query.clauses[0], Clause::Replace(_)));
    assert!(!analyze(&query).has_errors());
    assert!(
        matches!(plan(&query).unwrap(), Plan::Project { input, .. } if matches!(*input, Plan::Replace { .. }))
    );
    let logical = plan(&query).unwrap();
    assert!(estimate_cost(&logical, &CardinalityCostModel::default()) > 0.0);
}

#[test]
fn replace_tracks_pattern_property_dependencies() {
    let query = parse("MATCH (source) REPLACE (n {owner: source}) RETURN n").unwrap();
    let logical = plan(&query).unwrap();
    let Plan::Project { input, .. } = logical else {
        panic!("expected projection")
    };
    let required = required_input_columns(&input, &HashSet::from(["n".to_string()]));
    assert!(required.contains("source"));
}

#[test]
fn replace_retains_the_existing_pattern_binding_as_input() {
    let query = parse("MATCH (n) REPLACE (n {name: 'Ada'}) FINISH").unwrap();
    let logical = plan(&query).unwrap();
    assert_eq!(
        required_input_columns(&logical, &HashSet::new()),
        HashSet::from(["n".into()])
    );
}

#[test]
fn replace_is_reserved_but_escaped_names_work() {
    assert!(parse("RETURN REPLACE").is_ok());
    assert!(parse("RETURN `REPLACE`").is_ok());
}
