use cypher_rs_zk::ast::{Clause, SchemaCommand};
use cypher_rs_zk::parse;

#[test]
fn parses_point_index() {
    let query = parse("CREATE POINT INDEX location FOR (n:Place) ON (n.point)").unwrap();
    assert!(matches!(
        query.clauses[0],
        Clause::SchemaCommand(SchemaCommand::CreatePointIndex { .. })
    ));
}
