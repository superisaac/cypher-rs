use cypher_rs_zk::ast::{Clause, SchemaCommand};
use cypher_rs_zk::parse;

#[test]
fn parses_text_index() {
    let query = parse("CREATE TEXT INDEX user_name FOR (n:User) ON (n.name)").unwrap();
    assert!(matches!(
        query.clauses[0],
        Clause::SchemaCommand(SchemaCommand::CreateTextIndex { .. })
    ));
}
