use cypher_rs_zk::ast::{Clause, NamedIndexKind, SchemaCommand};
use cypher_rs_zk::plan::{Plan, plan};
use cypher_rs_zk::{analyze, parse};

#[test]
fn parses_named_index_commands() {
    let create = parse("CREATE INDEX user_name FOR (n:User) ON (n.name)").unwrap();
    assert!(matches!(
        create.clauses[0],
        Clause::SchemaCommand(SchemaCommand::CreateNamedIndex { .. })
    ));
    let drop = parse("DROP INDEX user_name").unwrap();
    assert!(
        matches!(&drop.clauses[0], Clause::SchemaCommand(SchemaCommand::DropNamedIndex { name, .. }) if name == "user_name")
    );
    assert!(matches!(
        plan(&create).unwrap(),
        Plan::CreateNamedIndex { .. }
    ));
    assert!(matches!(plan(&drop).unwrap(), Plan::DropNamedIndex { .. }));
}

#[test]
fn parses_composite_named_indexes() {
    let query = parse("CREATE INDEX user_name FOR (n:User) ON (n.first, n.last)").unwrap();
    assert!(
        matches!(&query.clauses[0], Clause::SchemaCommand(SchemaCommand::CreateNamedIndex { properties, .. }) if properties == &["first", "last"])
    );
}

#[test]
fn rejects_duplicate_named_index_properties_during_analysis() {
    let query = parse("CREATE INDEX user_name FOR (n:User) ON (n.name, n.name)").unwrap();
    assert!(
        analyze(&query)
            .errors()
            .any(|issue| issue.code == "DUPLICATE_INDEX_PROPERTY")
    );
}

#[test]
fn parses_named_index_existence_modifiers() {
    assert!(matches!(
        &parse("CREATE INDEX user_name IF NOT EXISTS FOR (n:User) ON (n.name)")
            .unwrap()
            .clauses[0],
        Clause::SchemaCommand(SchemaCommand::CreateNamedIndex {
            if_not_exists: true,
            ..
        })
    ));
    assert!(matches!(
        &parse("DROP INDEX user_name IF EXISTS").unwrap().clauses[0],
        Clause::SchemaCommand(SchemaCommand::DropNamedIndex {
            if_exists: true,
            ..
        })
    ));
}

#[test]
fn parses_modern_index_drops() {
    for source in [
        "DROP TEXT INDEX i",
        "DROP POINT INDEX i",
        "DROP RANGE INDEX i",
        "DROP FULLTEXT INDEX i",
        "DROP VECTOR INDEX i",
    ] {
        assert!(parse(source).is_ok(), "failed to parse {source}");
    }
}

#[test]
fn parses_modern_index_drops_if_exists() {
    for source in [
        "DROP TEXT INDEX i IF EXISTS",
        "DROP POINT INDEX i IF EXISTS",
        "DROP RANGE INDEX i IF EXISTS",
        "DROP FULLTEXT INDEX i IF EXISTS",
        "DROP VECTOR INDEX i IF EXISTS",
    ] {
        assert!(parse(source).is_ok(), "failed to parse {source}");
    }
}

#[test]
fn preserves_modern_index_drop_kind() {
    assert!(matches!(
        parse("DROP VECTOR INDEX i").unwrap().clauses[0],
        Clause::SchemaCommand(SchemaCommand::DropNamedIndex {
            kind: NamedIndexKind::Vector,
            ..
        })
    ));
}

#[test]
fn plans_modern_index_drop_kind() {
    let query = parse("DROP VECTOR INDEX i").unwrap();
    assert!(matches!(
        plan(&query).unwrap(),
        Plan::DropNamedIndex {
            kind: NamedIndexKind::Vector,
            ..
        }
    ));
}
