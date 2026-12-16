use cypher_rs_zk::cost::{CardinalityCostModel, estimate_cost};
use cypher_rs_zk::index::{IndexBackend, IndexExecutionError, execute_index};
use cypher_rs_zk::plan::{IndexKind, Plan, plan};
use cypher_rs_zk::prune::required_input_columns;
use cypher_rs_zk::{Expr, NamedIndexKind, analyze, optimize, parse};
use std::collections::HashSet;

#[test]
fn modern_index_commands_have_plan_entries() {
    for (source, kind) in [
        ("CREATE TEXT INDEX i FOR (n:L) ON (n.p)", IndexKind::Text),
        ("CREATE POINT INDEX i FOR (n:L) ON (n.p)", IndexKind::Point),
        ("CREATE RANGE INDEX i FOR (n:L) ON (n.p)", IndexKind::Range),
        (
            "CREATE FULLTEXT INDEX i FOR ()-[r:R]-() ON (r.p)",
            IndexKind::Fulltext,
        ),
    ] {
        assert!(matches!(
            plan(&parse(source).unwrap()).unwrap(),
            Plan::CreateNamedIndex { kind: actual, .. } if actual == kind
        ));
    }
}

#[test]
fn modern_index_plan_display_names_kind() {
    let cases = [
        ("CREATE TEXT INDEX i FOR (n:L) ON (n.p)", "Text"),
        ("CREATE POINT INDEX i FOR (n:L) ON (n.p)", "Point"),
        ("CREATE RANGE INDEX i FOR (n:L) ON (n.p)", "Range"),
        (
            "CREATE FULLTEXT INDEX i FOR ()-[r:R]-() ON (r.p)",
            "Fulltext",
        ),
    ];
    for (source, kind) in cases {
        assert!(
            plan(&parse(source).unwrap())
                .unwrap()
                .to_string()
                .contains(kind)
        );
    }
}

#[test]
fn modern_index_plans_have_schema_costs() {
    let query = parse("CREATE TEXT INDEX i FOR (n:L) ON (n.p)").unwrap();
    let logical = plan(&query).unwrap();
    assert_eq!(
        estimate_cost(&logical, &CardinalityCostModel::default()),
        1.0
    );
}

#[test]
fn modern_index_plans_require_no_query_columns() {
    let query = parse("CREATE FULLTEXT INDEX i FOR ()-[r:R]-() ON (r.p)").unwrap();
    let logical = plan(&query).unwrap();
    assert!(required_input_columns(&logical, &HashSet::new()).is_empty());
}

#[test]
fn modern_index_options_and_existence_modifiers_survive_planning() {
    for (source, kind) in [
        (
            "CREATE INDEX i IF /* comment */ NOT EXISTS FOR (n:L) ON (n.p, n.q)",
            IndexKind::Range,
        ),
        (
            "CREATE RANGE INDEX i IF NOT EXISTS FOR (n:L) ON (n.p, n.q)",
            IndexKind::Range,
        ),
        (
            "CREATE TEXT INDEX i IF NOT EXISTS FOR (n:L) ON (n.p)",
            IndexKind::Text,
        ),
        (
            "CREATE POINT INDEX i IF NOT EXISTS FOR (n:L) ON (n.p)",
            IndexKind::Point,
        ),
        (
            "CREATE FULLTEXT INDEX i IF NOT EXISTS FOR ()-[r:R]-() ON EACH [r.p, r.q]",
            IndexKind::Fulltext,
        ),
    ] {
        let query = parse(&format!("{source} OPTIONS $options")).unwrap();
        assert!(!analyze(&query).has_errors());
        let logical = optimize(plan(&query).unwrap());
        assert!(required_input_columns(&logical, &HashSet::new()).is_empty());
        assert!(matches!(
            logical,
            Plan::CreateNamedIndex { kind: actual, if_not_exists: true, options: Some(Expr::Param(name)), .. }
                if actual == kind && name == "options"
        ));
    }

    let query = parse("DROP FULLTEXT INDEX i IF /* comment */ EXISTS").unwrap();
    assert!(matches!(
        plan(&query).unwrap(),
        Plan::DropNamedIndex {
            kind: NamedIndexKind::Fulltext,
            if_exists: true,
            ..
        }
    ));
    let query = parse("DROP INDEX `VECTOR IF`").unwrap();
    assert!(matches!(
        plan(&query).unwrap(),
        Plan::DropNamedIndex {
            kind: NamedIndexKind::Unspecified,
            if_exists: false,
            ..
        }
    ));
}

#[test]
fn modern_indexes_validate_property_targets_and_options() {
    assert!(parse("CREATE RANGE INDEX i FOR (n:L) ON (n.p, m.q)").is_err());
    assert!(parse("CREATE FULLTEXT INDEX i FOR ()-[r:R]-() ON EACH [s.p]").is_err());
    for (options, code) in [
        ("{indexProvider: 42}", "type-mismatch"),
        (
            "{indexProvider: 'point-1.0', INDEXPROVIDER: 'point-1.0'}",
            "DUPLICATE_INDEX_OPTION",
        ),
        (
            "{indexConfig: {setting: 1, setting: 2}}",
            "DUPLICATE_INDEX_OPTION",
        ),
        ("{unknown: true}", "UNKNOWN_INDEX_OPTION"),
        ("{indexConfig: n}", "unbound-variable"),
    ] {
        let query = parse(&format!(
            "CREATE POINT INDEX i FOR (n:L) ON (n.p) OPTIONS {options}"
        ))
        .unwrap();
        assert!(
            analyze(&query).errors().any(|issue| issue.code == code),
            "{options}"
        );
    }
}

#[test]
fn modern_index_execution_forwards_plans_and_backend_errors() {
    #[derive(Default)]
    struct RecordingBackend(Vec<Plan>);
    impl IndexBackend for RecordingBackend {
        type Output = usize;
        type Error = &'static str;

        fn execute_index(&mut self, plan: &Plan) -> Result<usize, &'static str> {
            self.0.push(plan.clone());
            if matches!(
                plan,
                Plan::DropNamedIndex {
                    if_exists: false,
                    ..
                }
            ) {
                return Err("index missing");
            }
            Ok(self.0.len())
        }
    }

    let mut backend = RecordingBackend::default();
    for (index, source) in [
        "CREATE POINT INDEX i IF NOT EXISTS FOR (n:L) ON (n.p) OPTIONS $opts",
        "CREATE VECTOR INDEX v FOR (n:L) ON (n.p) OPTIONS { DIMENSIONS: 8 }",
        "DROP INDEX i IF EXISTS",
    ]
    .into_iter()
    .enumerate()
    {
        let query = parse(source).unwrap();
        assert!(!analyze(&query).has_errors());
        let logical = optimize(plan(&query).unwrap());
        assert_eq!(execute_index(&logical, &mut backend), Ok(index + 1));
        assert_eq!(backend.0[index], logical);
    }
    let explain = plan(&parse("EXPLAIN DROP INDEX i").unwrap()).unwrap();
    assert_eq!(
        execute_index(&explain, &mut backend),
        Err(IndexExecutionError::UnsupportedPlan)
    );
    assert_eq!(backend.0.len(), 3);
    let drop = plan(&parse("DROP INDEX missing").unwrap()).unwrap();
    assert_eq!(
        execute_index(&drop, &mut backend),
        Err(IndexExecutionError::Backend("index missing"))
    );
}
