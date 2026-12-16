use cypher_rs_zk::ast::{Clause, SchemaCommand};
use cypher_rs_zk::{analyze, parse};

#[test]
fn parses_fulltext_index() {
    let query =
        parse("CREATE FULLTEXT INDEX names FOR ()-[r:KNOWS]-() ON (r.name, r.alias)").unwrap();
    assert!(matches!(
        query.clauses[0],
        Clause::SchemaCommand(SchemaCommand::CreateFulltextIndex { .. })
    ));
}

#[test]
fn parses_fulltext_index_if_not_exists() {
    let query =
        parse("CREATE FULLTEXT INDEX names IF NOT EXISTS FOR ()-[r:KNOWS]-() ON (r.name)").unwrap();
    assert!(matches!(
        query.clauses[0],
        Clause::SchemaCommand(SchemaCommand::CreateFulltextIndex {
            if_not_exists: true,
            ..
        })
    ));
}

#[test]
fn rejects_duplicate_fulltext_properties_during_analysis() {
    let query =
        parse("CREATE FULLTEXT INDEX names FOR ()-[r:KNOWS]-() ON (r.name, r.name)").unwrap();
    assert!(
        analyze(&query)
            .errors()
            .any(|issue| issue.code == "DUPLICATE_INDEX_PROPERTY")
    );
}
