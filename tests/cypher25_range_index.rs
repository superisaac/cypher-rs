use cypher_rs_zk::ast::{Clause, SchemaCommand};
use cypher_rs_zk::parse;

#[test]
fn parses_range_index() {
    let query = parse("CREATE RANGE INDEX age_idx FOR (n:User) ON (n.age)").unwrap();
    assert!(matches!(
        query.clauses[0],
        Clause::SchemaCommand(SchemaCommand::CreateRangeIndex { .. })
    ));
}
