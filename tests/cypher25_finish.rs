use cypher_rs_zk::ast::Clause;
use cypher_rs_zk::{
    CardinalityCostModel, Plan, analyze, estimate, optimize, output_columns, parse, plan,
    required_input_columns,
};

#[test]
fn parses_finish_as_terminal_clause() {
    let query = parse("MATCH (n) FINISH").unwrap();
    assert!(matches!(query.clauses.last(), Some(Clause::Finish)));
    assert!(!analyze(&query).has_errors());
    assert!(plan(&query).is_ok());
}

#[test]
fn finish_must_be_last() {
    assert!(parse("FINISH RETURN 1").is_err());
    assert!(parse("MATCH (n) FINISH RETURN n").is_err());
}

#[test]
fn finish_preserves_updates_and_their_dependencies_without_emitting_rows() {
    let query = parse("MATCH (n) INSERT (:Copy {name: n.name}) FINISH").unwrap();
    let logical = optimize(plan(&query).unwrap());
    let Plan::Finish { input } = &logical else {
        panic!("expected FINISH above the update");
    };
    assert!(matches!(input.as_ref(), Plan::Insert { .. }));
    assert!(logical.to_string().starts_with("Finish\n"));
    assert!(output_columns(&logical).is_empty());
    assert_eq!(
        required_input_columns(&logical, &Default::default()),
        ["n".to_owned()].into_iter().collect()
    );

    let model = CardinalityCostModel::default();
    let result = estimate(&logical, &model);
    assert_eq!(result.cardinality, 0.0);
    assert_eq!(result.cost, estimate(input, &model).cost);
    assert!(result.cost > 0.0);
}

#[test]
fn next_retains_the_finish_operator_at_the_segment_boundary() {
    let query = parse("INSERT (n:Person) FINISH NEXT RETURN 1 AS value").unwrap();
    let logical = plan(&query).unwrap();
    let Plan::Project { input, .. } = logical else {
        panic!("expected final projection");
    };
    let Plan::Next { input } = *input else {
        panic!("expected NEXT");
    };
    assert!(matches!(*input, Plan::Finish { .. }));
    assert!(output_columns(&input).is_empty());
}

#[test]
fn finish_is_reserved_but_escaped_names_work() {
    assert!(parse("RETURN FINISH").is_ok());
    assert!(parse("RETURN `FINISH`").is_ok());
}
