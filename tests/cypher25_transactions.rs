use cypher_rs_zk::ast::{
    Clause, Expr, Literal, TransactionDisjoint, TransactionErrorMode, TransactionRetryFallback,
};
use cypher_rs_zk::{
    CypherType, Plan, Schema, analyze, analyze_with, optimize, output_columns, parse, plan,
    required_input_columns,
};

#[test]
fn parses_batched_subqueries() {
    let query = parse("CALL { RETURN 1 AS value } IN TRANSACTIONS 100").unwrap();
    assert!(matches!(
        query.clauses[0],
        Clause::SubqueryInTransactions {
            concurrent: false,
            batch_size: Some(100),
            ..
        }
    ));
    assert!(
        plan(&query)
            .unwrap()
            .to_string()
            .contains("batch_size: Some(100)")
    );
}

#[test]
fn transaction_result_columns_are_visible_only_after_the_call() {
    let query =
        parse("WITH 1 AS source CALL { RETURN source + 1 AS result } IN TRANSACTIONS RETURN *")
            .unwrap();
    assert!(!analyze(&query).has_errors());
    let logical = optimize(plan(&query).unwrap());
    assert_eq!(
        output_columns(&logical),
        ["source".into(), "result".into()].into_iter().collect()
    );
    let Plan::Project { input, .. } = &logical else {
        panic!("expected outer projection");
    };
    assert!(matches!(
        input.as_ref(),
        Plan::SubqueryInTransactions {
            returns_rows: true,
            ..
        }
    ));
    let demand = required_input_columns(input, &["result".into()].into_iter().collect());
    assert!(demand.contains("source") && !demand.contains("result"));
    let query =
        parse("CALL { RETURN 'text' AS result } IN TRANSACTIONS RETURN result + 1").unwrap();
    assert!(
        analyze(&query)
            .errors()
            .any(|issue| issue.code == "type-mismatch")
    );
    let query = parse(
        "WITH result AS previous CALL { RETURN 1 AS result } IN TRANSACTIONS RETURN previous",
    )
    .unwrap();
    assert!(
        analyze(&query)
            .errors()
            .any(|issue| issue.code == "unbound-variable")
    );
}

#[test]
fn unit_transaction_hides_internal_bindings_and_preserves_input_cardinality() {
    let query =
        parse("UNWIND [1, 2] AS n CALL { MATCH (local) CREATE (:Item) } IN TRANSACTIONS").unwrap();
    let logical = optimize(plan(&query).unwrap());
    let Plan::SubqueryInTransactions {
        input,
        returns_rows: false,
        ..
    } = &logical
    else {
        panic!("expected a unit transaction call");
    };
    assert_eq!(output_columns(&logical), ["n".into()].into_iter().collect());
    assert!(required_input_columns(&logical, &output_columns(&logical)).contains("n"));
    let model = cypher_rs_zk::CardinalityCostModel::default();
    assert_eq!(
        cypher_rs_zk::estimate(&logical, &model).cardinality,
        cypher_rs_zk::estimate(input, &model).cardinality
    );
    let query = parse("CALL { CREATE (local:Item) } IN TRANSACTIONS RETURN local").unwrap();
    assert!(
        analyze(&query)
            .errors()
            .any(|issue| issue.code == "unbound-variable")
    );
}

#[test]
fn parses_concurrent_batched_subqueries() {
    let query = parse("CALL { RETURN 1 AS value } IN CONCURRENT TRANSACTIONS").unwrap();
    assert!(matches!(
        query.clauses[0],
        Clause::SubqueryInTransactions {
            concurrent: true,
            ..
        }
    ));
    assert!(
        plan(&query)
            .unwrap()
            .to_string()
            .contains("concurrent: true")
    );
}

#[test]
fn parses_explicit_rows_batch_form() {
    let query = parse("CALL { RETURN 1 AS value } IN TRANSACTIONS OF 25 ROWS").unwrap();
    assert!(matches!(
        query.clauses[0],
        Clause::SubqueryInTransactions {
            batch_size: Some(25),
            ..
        }
    ));
}

#[test]
fn preserves_transaction_size_parameters_in_ast_and_optimized_plan() {
    let query =
        parse("CALL { CREATE (:Item) } IN $`worker count` CONCURRENT TRANSACTIONS OF $rows ROWS")
            .unwrap();
    assert!(!analyze(&query).has_errors());
    assert!(matches!(
        &query.clauses[0],
        Clause::SubqueryInTransactions {
            concurrent: true,
            concurrency: None,
            concurrency_parameter: Some(workers),
            batch_size: None,
            batch_size_parameter: Some(rows),
            ..
        } if workers == "worker count" && rows == "rows"
    ));
    let logical = optimize(plan(&query).unwrap());
    assert!(matches!(
        &logical,
        Plan::SubqueryInTransactions {
            concurrent: true,
            concurrency: None,
            concurrency_parameter: Some(workers),
            batch_size: None,
            batch_size_parameter: Some(rows),
            ..
        } if workers == "worker count" && rows == "rows"
    ));
    assert!(required_input_columns(&logical, &Default::default()).is_empty());
}

#[test]
fn transaction_size_parameters_require_integer_types() {
    struct ParameterTypes;
    impl Schema for ParameterTypes {
        fn parameter_type(&self, parameter: &str) -> Option<CypherType> {
            match parameter {
                "workers" => Some(CypherType::Float),
                "rows" => Some(CypherType::Null),
                "valid" => Some(CypherType::Integer),
                _ => None,
            }
        }
    }

    let query =
        parse("CALL { RETURN 1 AS value } IN $workers CONCURRENT TRANSACTIONS OF $rows ROWS")
            .unwrap();
    let report = analyze_with(&query, &ParameterTypes);
    assert_eq!(
        report
            .errors()
            .filter(|issue| issue.code == "type-mismatch")
            .count(),
        2
    );

    let query = parse("CALL { RETURN 1 AS value } IN TRANSACTIONS OF $valid ROWS").unwrap();
    assert!(!analyze_with(&query, &ParameterTypes).has_errors());
}

#[test]
fn rejects_zero_transaction_batch_size_during_analysis() {
    let query = parse("CALL { RETURN 1 AS value } IN TRANSACTIONS 0").unwrap();
    let report = cypher_rs_zk::analyze(&query);
    assert!(
        report
            .errors()
            .any(|issue| issue.code == "INVALID_TRANSACTION_BATCH_SIZE")
    );
}

#[test]
fn rejects_duplicate_transaction_subquery_outputs() {
    let query = parse("CALL { RETURN 1 AS value, 2 AS value } IN TRANSACTIONS 10").unwrap();
    assert!(
        analyze(&query)
            .errors()
            .any(|issue| issue.code == "DUPLICATE_SUBQUERY_OUTPUT")
    );
}

#[test]
fn preserves_transaction_options_and_exposes_the_status_column() {
    let query = parse(
        "CALL { CREATE (:Item) } IN 2 CONCURRENT TRANSACTIONS OF 1 ROW \
         ON ERROR CONTINUE REPORT STATUS AS result",
    )
    .unwrap();
    let report = analyze(&query);
    assert!(!report.has_errors(), "{report:?}");
    assert!(report.bindings.contains("result"));

    let logical = optimize(plan(&query).unwrap());
    assert!(matches!(
        &logical,
        Plan::SubqueryInTransactions {
            concurrent: true,
            concurrency: Some(2),
            batch_size: Some(1),
            on_error: Some(TransactionErrorMode::Continue),
            status_variable: Some(status),
            ..
        } if status == "result"
    ));
    let columns = output_columns(&logical);
    assert!(columns.contains("result"));
    assert!(!required_input_columns(&logical, &columns).contains("result"));

    let query = parse(
        "CALL { CREATE (:Item) } IN TRANSACTIONS REPORT STATUS AS result \
         ON ERROR BREAK RETURN result.committed",
    )
    .unwrap();
    assert!(!analyze(&query).has_errors());
}

#[test]
fn validates_transaction_concurrency_and_status_mode() {
    for (source, code) in [
        (
            "CALL { RETURN 1 AS value } IN 0 CONCURRENT TRANSACTIONS",
            "INVALID_TRANSACTION_CONCURRENCY",
        ),
        (
            "CALL { RETURN 1 AS value } IN TRANSACTIONS ON ERROR FAIL REPORT STATUS AS result",
            "INVALID_TRANSACTION_STATUS_MODE",
        ),
        (
            "CALL { RETURN 1 AS value } IN TRANSACTIONS REPORT STATUS AS result",
            "INVALID_TRANSACTION_STATUS_MODE",
        ),
        (
            "CALL { RETURN result } IN TRANSACTIONS ON ERROR BREAK REPORT STATUS AS result",
            "unbound-variable",
        ),
    ] {
        let report = analyze(&parse(source).unwrap());
        assert!(
            report.errors().any(|issue| issue.code == code),
            "{source}: {report:?}"
        );
    }
    assert!(
        parse("CALL { RETURN 1 AS value } IN TRANSACTIONS ON ERROR FAIL ON ERROR BREAK").is_err()
    );
}

#[test]
fn transaction_retry_and_disjoint_keys_survive_optimization() {
    let query = parse(
        "MATCH (n) CALL { CREATE (:Item) } IN 2 CONCURRENT TRANSACTIONS \
         DISJOINT BY (n.id) ON ERROR RETRY FOR 2.5 SECONDS THEN CONTINUE REPORT STATUS AS result",
    )
    .unwrap();
    let report = analyze(&query);
    assert!(!report.has_errors(), "{report:?}");
    let logical = optimize(plan(&query).unwrap());
    assert!(matches!(
        &logical,
        Plan::SubqueryInTransactions {
            on_error: Some(TransactionErrorMode::Retry {
                seconds: Some(Expr::Literal(Literal::Float(seconds))),
                fallback: TransactionRetryFallback::Continue,
            }),
            disjoint: Some(TransactionDisjoint::Expressions(keys)),
            ..
        } if *seconds == 2.5 && keys.len() == 1
    ));
    assert!(required_input_columns(&logical, &Default::default()).contains("n"));
    assert!(output_columns(&logical).contains("result"));
}

#[test]
fn distinguishes_explicit_scheduling_policies_and_retry_defaults() {
    for (specifier, expected) in [
        ("AUTO", TransactionDisjoint::Auto),
        ("NONE", TransactionDisjoint::None),
    ] {
        let query = parse(&format!(
            "CALL {{ RETURN 1 AS value }} IN CONCURRENT TRANSACTIONS DISJOINT BY {specifier} ON ERROR RETRY"
        ))
        .unwrap();
        assert!(matches!(
            &query.clauses[0],
            Clause::SubqueryInTransactions {
                disjoint: Some(policy),
                on_error: Some(TransactionErrorMode::Retry {
                    seconds: None,
                    fallback: TransactionRetryFallback::Fail,
                }),
                ..
            } if policy == &expected
        ));
    }
    for duration in ["0 SEC", "FOR $duration SECOND"] {
        let query = parse(&format!(
            "CALL {{ RETURN 1 AS value }} IN TRANSACTIONS ON ERROR RETRY {duration}"
        ))
        .unwrap();
        assert!(!analyze(&query).has_errors());
    }
}

#[test]
fn validates_disjoint_keys_and_retry_options() {
    for (suffix, code) in [
        (
            "IN TRANSACTIONS DISJOINT BY AUTO",
            "INVALID_TRANSACTION_DISJOINT_MODE",
        ),
        (
            "IN CONCURRENT TRANSACTIONS DISJOINT BY (local.id)",
            "unbound-variable",
        ),
        (
            "IN TRANSACTIONS ON ERROR RETRY FOR -1 SECOND",
            "INVALID_TRANSACTION_RETRY_DURATION",
        ),
        (
            "IN TRANSACTIONS ON ERROR RETRY FOR 'slow' SECONDS",
            "type-mismatch",
        ),
        (
            "IN TRANSACTIONS ON ERROR RETRY REPORT STATUS AS result",
            "INVALID_TRANSACTION_STATUS_MODE",
        ),
    ] {
        let query = parse(&format!("CALL {{ MATCH (local) RETURN local }} {suffix}")).unwrap();
        let report = analyze(&query);
        assert!(
            report.errors().any(|issue| issue.code == code),
            "{suffix}: {report:?}"
        );
    }
    assert!(parse("CALL { RETURN 1 AS value } IN CONCURRENT TRANSACTIONS DISJOINT BY ()").is_err());
}

#[test]
fn transaction_subqueries_require_named_output_from_all_final_branches() {
    for source in [
        "CALL () { RETURN 1 } IN TRANSACTIONS",
        "CALL () { RETURN 1 AS value UNION ALL RETURN 2 } IN TRANSACTIONS",
        "CALL () { RETURN 1 AS seed NEXT RETURN seed + 1 } IN TRANSACTIONS",
        "CALL () { WHEN true THEN RETURN 1 ELSE RETURN 2 AS value } IN TRANSACTIONS",
    ] {
        let query = parse(source).unwrap();
        assert!(
            analyze(&query)
                .errors()
                .any(|issue| issue.code == "UNNAMED_TRANSACTION_OUTPUT"),
            "{source}"
        );
        assert_eq!(
            plan(&query),
            Err(cypher_rs_zk::PlanError::UnnamedTransactionOutput),
            "{source}",
        );
    }
    let query = parse("RETURN 1").unwrap();
    assert!(plan(&query).is_ok());
}

#[test]
fn transaction_result_and_status_cannot_overwrite_existing_columns() {
    for source in [
        "WITH 1 AS result CALL () { RETURN 2 AS result } IN TRANSACTIONS RETURN *",
        "WITH 1 AS result CALL () { CREATE (:Item) } IN TRANSACTIONS ON ERROR CONTINUE REPORT STATUS AS result RETURN *",
        "CALL () { RETURN 1 AS result } IN TRANSACTIONS ON ERROR CONTINUE REPORT STATUS AS result RETURN *",
    ] {
        let query = parse(source).unwrap();
        assert_eq!(
            plan(&query),
            Err(cypher_rs_zk::PlanError::TransactionOutputConflict(
                "result".into()
            )),
            "{source}",
        );
    }
}

#[test]
fn transaction_union_branches_must_export_the_same_columns() {
    for source in [
        "CALL () { RETURN 1 AS a UNION ALL RETURN 2 AS b } IN TRANSACTIONS",
        "CALL () { WHEN true THEN { RETURN 1 AS a UNION RETURN 2 AS b }
                   ELSE RETURN 3 AS a } IN TRANSACTIONS",
    ] {
        assert_eq!(
            plan(&parse(source).unwrap()),
            Err(cypher_rs_zk::PlanError::UnionColumnNameMismatch),
            "{source}",
        );
    }
    let source = "CALL () { RETURN 1 AS a, 2 AS b UNION ALL RETURN 3 AS b, 4 AS a }
                  IN TRANSACTIONS ON ERROR CONTINUE RETURN *";
    let logical = optimize(plan(&parse(source).unwrap()).unwrap());
    assert_eq!(output_columns(&logical), ["a".into(), "b".into()].into());
}

#[test]
fn transaction_when_branches_must_agree_on_result_shape() {
    let wildcard = "CALL () { WHEN true THEN { WITH 1 AS a RETURN * }
                             ELSE { WITH 2 AS b RETURN * } } IN TRANSACTIONS";
    assert_eq!(
        plan(&parse(wildcard).unwrap()),
        Err(cypher_rs_zk::PlanError::ConditionalColumnNameMismatch),
    );
    for source in [
        "CALL () { WHEN true THEN CREATE (:Item) ELSE RETURN 1 AS a } IN TRANSACTIONS",
        "CALL () { WHEN true THEN RETURN 1 AS a ELSE CREATE (:Item) } IN TRANSACTIONS",
        "CALL () { WHEN true THEN CREATE (:Item) WHEN false THEN RETURN 1 AS a } IN TRANSACTIONS",
    ] {
        assert!(
            matches!(
                plan(&parse(source).unwrap()),
                Err(cypher_rs_zk::PlanError::ConditionalColumnCountMismatch { .. })
            ),
            "{source}"
        );
    }
}

#[test]
fn transaction_wildcard_exports_local_columns_and_excludes_imports() {
    for scope in ["source", "*"] {
        let source = format!(
            "WITH 1 AS source CALL ({scope}) {{ WITH source, 2 AS result RETURN * }}
             IN TRANSACTIONS RETURN *"
        );
        let query = parse(&source).unwrap();
        assert!(!analyze(&query).has_errors());
        let logical = optimize(plan(&query).unwrap());
        let Plan::Project { input, .. } = &logical else {
            panic!("expected outer projection")
        };
        let Plan::SubqueryInTransactions { subquery, .. } = input.as_ref() else {
            panic!("expected transaction subquery")
        };
        assert_eq!(output_columns(subquery), ["result".into()].into());
        assert_eq!(
            output_columns(&logical),
            ["source".into(), "result".into()].into()
        );
    }
    for source in [
        "WITH 1 AS source CALL (source) { RETURN * } IN TRANSACTIONS",
        "WITH 1 AS source CALL (*) { WITH source RETURN * } IN TRANSACTIONS",
        "CALL () { RETURN * } IN TRANSACTIONS",
        "CALL () { RETURN *, 1 AS result } IN TRANSACTIONS",
    ] {
        assert_eq!(
            plan(&parse(source).unwrap()),
            Err(cypher_rs_zk::PlanError::EmptyTransactionWildcard),
            "{source}",
        );
    }
}

#[test]
fn transaction_wildcard_counts_explicit_replacement_once_in_union() {
    for projection in ["*, a", "*, 3 AS a", "*, a AS a"] {
        let source = format!(
            "CALL () {{ WITH 1 AS a, 2 AS b RETURN {projection}
                         UNION ALL RETURN 4 AS a, 5 AS b }} IN TRANSACTIONS RETURN *"
        );
        let logical = plan(&parse(&source).unwrap()).unwrap();
        assert_eq!(output_columns(&logical), ["a".into(), "b".into()].into());
    }
    let query =
        parse("CALL () { WITH 1 AS a RETURN *, 2 AS a, 3 AS a } IN TRANSACTIONS RETURN *").unwrap();
    assert_eq!(
        plan(&query),
        Err(cypher_rs_zk::PlanError::TransactionOutputConflict(
            "a".into()
        )),
    );
}
