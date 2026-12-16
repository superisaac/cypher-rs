use cypher_rs_zk::ast::{Clause, SchemaCommand};
use cypher_rs_zk::parse;
use cypher_rs_zk::plan::{Plan, plan};

#[test]
fn parses_drop_named_constraint() {
    let query = parse("DROP CONSTRAINT user_email").unwrap();
    assert!(
        matches!(&query.clauses[0], Clause::SchemaCommand(SchemaCommand::DropNamedConstraint { name, .. }) if name == "user_email")
    );
}

#[test]
fn plans_drop_named_constraint() {
    let query = parse("DROP CONSTRAINT user_email IF EXISTS").unwrap();
    assert!(matches!(
        plan(&query).unwrap(),
        Plan::DropNamedConstraint {
            if_exists: true,
            ..
        }
    ));
}

#[test]
fn parses_drop_named_constraint_if_exists() {
    let query = parse("DROP CONSTRAINT user_email IF EXISTS").unwrap();
    assert!(matches!(
        query.clauses[0],
        Clause::SchemaCommand(SchemaCommand::DropNamedConstraint {
            if_exists: true,
            ..
        })
    ));
}
