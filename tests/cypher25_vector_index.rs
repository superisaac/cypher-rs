use cypher_rs_zk::ast::{Clause, Expr, SchemaCommand};
use cypher_rs_zk::plan::{Plan, plan};
use cypher_rs_zk::{analyze, parse};

#[test]
fn parses_vector_index() {
    let query = parse(
        "CREATE VECTOR INDEX embedding FOR (n:Doc) ON (n.vector) OPTIONS { DIMENSIONS: 1536 }",
    )
    .unwrap();
    assert!(matches!(
        query.clauses[0],
        Clause::SchemaCommand(SchemaCommand::CreateVectorIndex {
            dimensions: Some(1536),
            ..
        })
    ));
    assert!(matches!(
        plan(&query).unwrap(),
        Plan::CreateVectorIndex {
            dimensions: Some(1536),
            ..
        }
    ));
}

#[test]
fn parses_vector_similarity_option() {
    let query = parse("CREATE VECTOR INDEX embedding FOR (n:Doc) ON (n.vector) OPTIONS { DIMENSIONS: 1536, SIMILARITY_FUNCTION: cosine }").unwrap();
    assert!(
        matches!(query.clauses[0], Clause::SchemaCommand(SchemaCommand::CreateVectorIndex { similarity_function: Some(ref name), .. }) if name == "cosine")
    );
}

#[test]
fn parses_vector_index_if_not_exists() {
    let query = parse("CREATE VECTOR INDEX embedding IF NOT EXISTS FOR (n:Doc) ON (n.vector) OPTIONS { DIMENSIONS: 1536 }").unwrap();
    assert!(matches!(
        query.clauses[0],
        Clause::SchemaCommand(SchemaCommand::CreateVectorIndex {
            if_not_exists: true,
            ..
        })
    ));
}

#[test]
fn vector_plan_displays_options() {
    let query = parse("CREATE VECTOR INDEX embedding IF NOT EXISTS FOR (n:Doc) ON (n.vector) OPTIONS { DIMENSIONS: 1536, SIMILARITY_FUNCTION: cosine }").unwrap();
    let rendered = plan(&query).unwrap().to_string();
    assert!(rendered.contains("dimensions: Some(1536)"));
    assert!(rendered.contains("cosine"));
    assert!(rendered.contains("if_not_exists: true"));
}

#[test]
fn vector_index_options_are_validated() {
    let zero =
        parse("CREATE VECTOR INDEX embedding FOR (n:Doc) ON (n.vector) OPTIONS { DIMENSIONS: 0 }")
            .unwrap();
    assert!(
        analyze(&zero)
            .errors()
            .any(|issue| issue.code == "INVALID_VECTOR_DIMENSIONS")
    );

    let unknown = parse(
        "CREATE VECTOR INDEX embedding FOR (n:Doc) ON (n.vector) OPTIONS { DIMENSIONS: 8, SIMILARITY_FUNCTION: manhattan }",
    )
    .unwrap();
    assert!(
        analyze(&unknown)
            .errors()
            .any(|issue| issue.code == "INVALID_VECTOR_SIMILARITY")
    );
}

#[test]
fn plans_vector_config_map_and_allows_provider_defaults() {
    let query = parse(
        "CYPHER 25 CREATE VECTOR INDEX embedding FOR (n:Doc) ON (n.vector) \
         OPTIONS {indexConfig: {`vector.dimensions`: 8, `vector.similarity_function`: 'cosine', \
         `vector.quantization.enabled`: true, `vector.hnsw.m`: 16}}",
    )
    .unwrap();
    assert!(!analyze(&query).has_errors());
    let Clause::SchemaCommand(SchemaCommand::CreateVectorIndex { options, .. }) = &query.clauses[0]
    else {
        panic!("expected vector schema command");
    };
    assert!(matches!(options, Some(Expr::Map(_))));
    assert!(matches!(
        plan(&query).unwrap(),
        Plan::CreateVectorIndex { dimensions: None, options: planned, .. } if &planned == options
    ));

    let defaults = parse("CREATE VECTOR INDEX i FOR (n:Doc) ON (n.vector)").unwrap();
    assert!(!analyze(&defaults).has_errors());
    let legacy = parse(
        "CREATE VECTOR INDEX `DIMENSIONS123` FOR (n:Doc) ON (n.vector) OPTIONS { DIMENSIONS: 8 }",
    )
    .unwrap();
    assert!(matches!(
        plan(&legacy).unwrap(),
        Plan::CreateVectorIndex {
            dimensions: Some(8),
            ..
        }
    ));
}

#[test]
fn validates_modern_vector_settings() {
    for (setting, code) in [
        ("`vector.dimensions`: -1", "INVALID_VECTOR_DIMENSIONS"),
        (
            "`vector.similarity_function`: 'manhattan'",
            "INVALID_VECTOR_SIMILARITY",
        ),
        ("`vector.quantization.enabled`: 'true'", "type-mismatch"),
        ("`vector.hnsw.ef_construction`: 1.5", "type-mismatch"),
    ] {
        let query = parse(&format!(
            "CREATE VECTOR INDEX i FOR (n:Doc) ON (n.vector) OPTIONS {{indexConfig: {{{setting}}}}}"
        ))
        .unwrap();
        assert!(
            analyze(&query).errors().any(|issue| issue.code == code),
            "{setting}"
        );
    }
}
