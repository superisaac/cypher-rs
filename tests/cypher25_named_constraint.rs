use cypher_rs_zk::ast::{Clause, NamedConstraintMode, SchemaCommand};
use cypher_rs_zk::parse;
use cypher_rs_zk::plan::{Plan, plan};

#[test]
fn parses_named_unique_constraint() {
    let query =
        parse("CREATE CONSTRAINT user_email FOR (n:User) REQUIRE n.email IS UNIQUE").unwrap();
    assert!(matches!(
        query.clauses[0],
        Clause::SchemaCommand(SchemaCommand::CreateNamedNodeConstraint { .. })
    ));
    assert!(matches!(
        plan(&query).unwrap(),
        Plan::CreateNamedNodeConstraint { .. }
    ));
}

#[test]
fn parses_named_existence_constraint() {
    let query =
        parse("CREATE CONSTRAINT user_email FOR (n:User) REQUIRE n.email IS NOT NULL").unwrap();
    assert!(matches!(
        query.clauses[0],
        Clause::SchemaCommand(SchemaCommand::CreateNamedNodeConstraint {
            mode: NamedConstraintMode::NotNull,
            ..
        })
    ));
}

#[test]
fn parses_named_node_key_constraint() {
    let query =
        parse("CREATE CONSTRAINT user_email FOR (n:User) REQUIRE n.email IS NODE KEY").unwrap();
    assert!(matches!(
        query.clauses[0],
        Clause::SchemaCommand(SchemaCommand::CreateNamedNodeConstraint {
            mode: NamedConstraintMode::NodeKey,
            ..
        })
    ));
}
