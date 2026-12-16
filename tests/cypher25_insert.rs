use cypher_rs_zk::ast::Clause;
use cypher_rs_zk::cost::{CardinalityCostModel, estimate_cost};
use cypher_rs_zk::plan::Plan;
use cypher_rs_zk::prune::required_input_columns;
use cypher_rs_zk::{analyze, parse, plan};
use std::collections::HashSet;

#[test]
fn parses_and_plans_insert_patterns() {
    let query = parse("INSERT (n:User {name: 'Ada'}) RETURN n").unwrap();
    assert!(matches!(query.clauses[0], Clause::Insert(_)));
    assert!(!analyze(&query).has_errors());
    assert!(
        matches!(plan(&query).unwrap(), Plan::Project { input, .. } if matches!(*input, Plan::Insert { .. }))
    );
    let logical = plan(&query).unwrap();
    assert!(estimate_cost(&logical, &CardinalityCostModel::default()) > 0.0);
}

#[test]
fn insert_tracks_pattern_property_dependencies() {
    let query = parse("MATCH (source) INSERT (n {owner: source}) RETURN n").unwrap();
    let logical = plan(&query).unwrap();
    let Plan::Project { input, .. } = logical else {
        panic!("expected projection")
    };
    let required = required_input_columns(&input, &HashSet::from(["n".to_string()]));
    assert!(required.contains("source"));
}

#[test]
fn insert_rejects_referencing_a_new_entity_in_its_properties() {
    let query = parse("INSERT (n {owner: n.owner}) RETURN n").unwrap();
    assert!(
        analyze(&query)
            .errors()
            .any(|issue| issue.code == "invalid-entity-reference")
    );
    let query = parse("WITH 1 AS owner INSERT (n {owner: owner}) RETURN n").unwrap();
    assert!(!analyze(&query).has_errors());
    for source in [
        "INSERT (a)-[:KNOWS {since: a.year}]->(b)",
        "INSERT (a)-[r:KNOWS {since: a.year}]->(b)",
        "INSERT (a {owner: b.owner})-[:KNOWS]->(b)",
    ] {
        assert!(
            analyze(&parse(source).unwrap())
                .errors()
                .any(|issue| { issue.code == "invalid-entity-reference" }),
            "{source}"
        );
    }
    for source in [
        "INSERT (a), (b {prop: EXISTS { MATCH (c) WHERE c.prop = a.prop }})",
        "INSERT (a), (b {prop: COUNT { MATCH (c) WHERE c.prop = a.prop }})",
        "INSERT (a), (b {prop: any(x IN [1] WHERE x = a.prop)})",
    ] {
        assert!(
            analyze(&parse(source).unwrap())
                .errors()
                .any(|issue| issue.code == "invalid-entity-reference"),
            "{source}"
        );
    }
    for source in [
        "INSERT (a {foo: 1}), (b {foo: a.foo})",
        "INSERT (b {prop: a.prop}), (a)",
        "INSERT (a), (b {prop: labels(a)})",
        "INSERT (a), (b)-[r:KNOWS {prop: a.prop}]->(c)",
    ] {
        assert!(
            analyze(&parse(source).unwrap())
                .errors()
                .any(|issue| { issue.code == "invalid-entity-reference" }),
            "{source}"
        );
    }
}

#[test]
fn insert_checks_nested_property_expressions_without_flagging_local_variables() {
    for source in [
        "INSERT (a), (b {ok: any(x IN [1] WHERE x = a.flag)})",
        "INSERT (a), (b {ok: EXISTS { MATCH (a)-->(other) }})",
        "INSERT (a), (b {count: COUNT { RETURN a.flag }})",
        "INSERT (a), (b {ok: any(x IN [1] WHERE EXISTS { MATCH (a)-->(other) })})",
    ] {
        let report = analyze(&parse(source).unwrap());
        assert!(
            report
                .errors()
                .any(|issue| issue.code == "invalid-entity-reference"),
            "{source}: {report:?}",
        );
    }

    for source in [
        "INSERT (a), (b {ok: any(a IN [1] WHERE a = 1)})",
        "INSERT (a), (b {ok: any(a IN [1] WHERE EXISTS { RETURN a })})",
        "MATCH (existing) INSERT (a), (b {ok: EXISTS { MATCH (existing)-->(other) }})",
    ] {
        let report = analyze(&parse(source).unwrap());
        assert!(!report.has_errors(), "{source}: {report:?}");
    }
}

#[test]
fn insert_is_reserved_but_escaped_names_work() {
    assert!(parse("RETURN INSERT").is_err());
    assert!(parse("RETURN `INSERT`").is_ok());
}

#[test]
fn insert_preserves_ampersand_labels_on_each_node() {
    let query = parse(
        "CYPHER 25 INSERT p = (a:Person & `Film Actor`)-[:KNOWS]->(b:Person&Director) RETURN p",
    )
    .unwrap();
    assert!(!analyze(&query).has_errors());
    let Clause::Insert(insert) = &query.clauses[0] else {
        panic!("expected INSERT");
    };
    let pattern = &insert.patterns[0];
    assert_eq!(pattern.path_variable.as_deref(), Some("p"));
    assert_eq!(pattern.anchor.labels, ["Person", "Film Actor"]);
    assert_eq!(pattern.chain[0].node.labels, ["Person", "Director"]);
    assert!(parse("INSERT (a:Person:Director)").is_err());
    assert!(parse("CREATE (a:Person:Director)").is_ok());
}

#[test]
fn insert_requires_existing_endpoints_even_when_they_are_not_returned() {
    let query = parse("MATCH (a) INSERT (a)-[:KNOWS]->(b) RETURN b").unwrap();
    let logical = plan(&query).unwrap();
    let Plan::Project { input, .. } = logical else {
        panic!("expected projection");
    };
    let required = required_input_columns(&input, &HashSet::from(["b".into()]));
    assert_eq!(required, HashSet::from(["a".into()]));
}

#[test]
fn update_bindings_count_toward_wildcard_union_arity() {
    for update in ["INSERT", "REPLACE"] {
        let query = parse(&format!("{update} (n:User) RETURN * UNION RETURN 1 AS n")).unwrap();
        assert!(plan(&query).is_ok(), "{update}");
    }
}

#[test]
fn insert_uses_directed_single_type_relationships_and_literal_property_maps() {
    let query =
        parse("INSERT (a:Person {name: $name})<-[r:KNOWS {since: $year}]-(b:Person) RETURN r")
            .unwrap();
    let Clause::Insert(insert) = &query.clauses[0] else {
        panic!("expected INSERT");
    };
    let pattern = &insert.patterns[0];
    assert_eq!(pattern.anchor.properties[0].0, "name");
    assert_eq!(
        pattern.chain[0].rel.direction,
        cypher_rs_zk::Direction::Incoming
    );
    assert_eq!(pattern.chain[0].rel.properties[0].0, "since");

    for source in [
        "INSERT (a)-->(b)",
        "INSERT (a)-[:KNOWS]-(b)",
        "INSERT (a)-[:KNOWS|LIKES]->(b)",
        "INSERT (a)-[:KNOWS*1..2]->(b)",
        "INSERT (a $properties)",
        "INSERT (a)-[:KNOWS $properties]->(b)",
    ] {
        assert!(parse(source).is_err(), "{source}");
    }
    assert!(parse("CREATE (a $properties)").is_ok());
}

#[test]
fn insert_preserves_parameter_and_outer_variable_dependencies_for_nodes_and_relationships() {
    let query = parse(
        "MATCH (source) WITH source, $props AS props
         INSERT (n {owner: source})-[:KNOWS {props: props}]->(m)
         RETURN n, m",
    )
    .unwrap();
    let logical = plan(&query).unwrap();
    let Plan::Project { input, .. } = logical else {
        panic!("expected projection");
    };
    let required = required_input_columns(&input, &HashSet::from(["n".into(), "m".into()]));
    assert!(required.contains("source"));
    assert!(required.contains("props"));
}

#[test]
fn insert_allows_existing_endpoints_from_an_earlier_clause() {
    let query = parse("MATCH (a) INSERT (a), (a)-[:KNOWS {owner: a.owner}]->(b) RETURN a").unwrap();
    assert!(!analyze(&query).has_errors());
}
