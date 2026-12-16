use cypher_rs_zk::ast::{Clause, SchemaCommand};
use cypher_rs_zk::parse;

#[test]
fn parses_named_relationship_existence_constraint() {
    let query =
        parse("CREATE CONSTRAINT rel_since FOR ()-[r:KNOWS]-() REQUIRE r.since IS NOT NULL")
            .unwrap();
    assert!(matches!(
        query.clauses[0],
        Clause::SchemaCommand(SchemaCommand::CreateNamedRelationshipConstraint { .. })
    ));
}
