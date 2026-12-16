use cypher_rs_zk::admin::{
    AdminBackend, AdminBatchExecutionError, AdminExecutionError, execute_admin,
    execute_admin_statements, execute_admin_statements_with_details,
};
use cypher_rs_zk::ast::{
    AdminCommand, AdminCommandKind, Clause, ConstraintEntity, ShowConstraintFilter,
    ShowConstraintType, ShowIndexType,
};
use cypher_rs_zk::{QueryOption, parse, plan};

#[test]
fn validates_known_parameter_types_before_dispatching_admin_commands() {
    use cypher_rs_zk::CypherType;

    #[derive(Default)]
    struct Backend(usize);
    impl AdminBackend for Backend {
        type Output = ();
        type Error = &'static str;

        fn parameter_type(&self, name: &str) -> Option<CypherType> {
            match name {
                "page_size" => Some(CypherType::Integer),
                "bad_page_size" => Some(CypherType::String),
                _ => None,
            }
        }

        fn execute_admin(
            &mut self,
            _: &AdminCommand,
            _: &[QueryOption],
        ) -> Result<(), Self::Error> {
            self.0 += 1;
            Ok(())
        }
    }

    let mut backend = Backend::default();
    let invalid = parse("SHOW USERS YIELD user LIMIT $bad_page_size").unwrap();
    assert!(matches!(
        execute_admin(&invalid, &mut backend),
        Err(AdminExecutionError::SemanticErrors(issues))
            if issues.iter().any(|issue| issue.code == "type-mismatch")
    ));

    let batch =
        parse("SHOW DATABASES; SHOW USERS YIELD user OFFSET $bad_page_size RETURN user LIMIT 1")
            .unwrap();
    assert!(matches!(
        execute_admin_statements_with_details(&batch, &mut backend),
        Err(AdminBatchExecutionError::Validation {
            statement_number: 2,
            cause: AdminExecutionError::SemanticErrors(_),
        })
    ));
    assert_eq!(backend.0, 0);

    let batch =
        parse("SHOW USERS YIELD user LIMIT $page_size; SHOW USERS YIELD user LIMIT $unknown")
            .unwrap();
    assert_eq!(
        execute_admin_statements(&batch, &mut backend),
        Ok(vec![(), ()])
    );
    assert_eq!(backend.0, 2);
}

#[test]
fn parses_show_database_commands() {
    let query = parse("SHOW DATABASES").unwrap();
    assert!(matches!(
        query.clauses[0],
        Clause::AdminCommand(AdminCommand::ShowDatabases)
    ));
    assert!(plan(&query).is_err());
}

#[test]
fn show_indexes_preserves_wildcard_and_catalog_columns() {
    for (source, all) in [
        (
            "SHOW INDEXES YIELD * WHERE type = 'POINT' RETURN name, options",
            true,
        ),
        (
            "SHOW INDEXES YIELD name, options RETURN name, options",
            false,
        ),
    ] {
        let query = parse(source).unwrap();
        assert!(matches!(
            &query.clauses[0],
            Clause::AdminCommand(AdminCommand::ShowWithYield {
                kind: AdminCommandKind::Indexes, yield_all, ..
            }) if *yield_all == all
        ));
        assert!(!cypher_rs_zk::analyze(&query).has_errors());
    }
    assert!(parse("SHOW INDEXES YIELD * RETURN missing_column").is_err());
    assert!(parse("SHOW INDEXES WHERE options IS NOT NULL").is_err());
    assert!(parse("SHOW ALL INDEXES WHERE trackedSince IS NOT NULL").is_err());
    assert!(parse("SHOW BTREE INDEXES").is_err());
    assert!(matches!(
        parse("SHOW INDEX").unwrap().clauses.as_slice(),
        [Clause::AdminCommand(AdminCommand::ShowIndexes)]
    ));

    for (source, expected) in [
        ("SHOW ALL INDEXES", ShowIndexType::All),
        ("SHOW RANGE INDEXES", ShowIndexType::Range),
        (
            "SHOW LOOKUP INDEXES YIELD * RETURN name, options",
            ShowIndexType::Lookup,
        ),
        ("SHOW FULLTEXT INDEXES", ShowIndexType::Fulltext),
        ("SHOW TEXT INDEXES", ShowIndexType::Text),
        ("SHOW POINT INDEXES", ShowIndexType::Point),
        (
            "SHOW VECTOR INDEX WHERE state = 'ONLINE'",
            ShowIndexType::Vector,
        ),
    ] {
        let query = parse(source).unwrap();
        assert!(
            matches!(
                query.clauses.as_slice(),
                [Clause::AdminCommand(AdminCommand::ShowWithYield {
                    kind: AdminCommandKind::Indexes,
                    index_type: Some(actual),
                    ..
                })] if *actual == expected
            ),
            "{source}"
        );
        assert!(!cypher_rs_zk::analyze(&query).has_errors(), "{source}");
    }
}

#[test]
fn show_constraints_preserve_type_filters_and_catalog_columns() {
    assert_eq!(
        parse("SHOW CONSTRAINT").unwrap().clauses,
        vec![Clause::AdminCommand(AdminCommand::ShowConstraints)]
    );
    for (source, expected) in [
        ("SHOW ALL CONSTRAINTS", ShowConstraintFilter::All),
        (
            "SHOW NODE PROPERTY UNIQUENESS CONSTRAINTS YIELD * RETURN name, classification",
            ShowConstraintFilter::ByType {
                constraint_type: ShowConstraintType::Uniqueness,
                entity: Some(ConstraintEntity::Node),
            },
        ),
        (
            "SHOW REL KEY CONSTRAINT WHERE ownedIndex IS NOT NULL",
            ShowConstraintFilter::ByType {
                constraint_type: ShowConstraintType::Key,
                entity: Some(ConstraintEntity::Relationship),
            },
        ),
        (
            "SHOW RELATIONSHIP EXIST CONSTRAINTS",
            ShowConstraintFilter::ByType {
                constraint_type: ShowConstraintType::PropertyExistence,
                entity: Some(ConstraintEntity::Relationship),
            },
        ),
        (
            "SHOW PROPERTY TYPE CONSTRAINTS YIELD name, propertyType",
            ShowConstraintFilter::ByType {
                constraint_type: ShowConstraintType::PropertyType,
                entity: None,
            },
        ),
    ] {
        let query = parse(source).unwrap();
        assert!(
            matches!(
                query.clauses.as_slice(),
                [Clause::AdminCommand(AdminCommand::ShowWithYield {
                    kind: AdminCommandKind::Constraints,
                    constraint_filter: Some(actual),
                    ..
                })] if *actual == expected
            ),
            "{source}"
        );
        assert!(!cypher_rs_zk::analyze(&query).has_errors(), "{source}");
    }
    for source in [
        "SHOW EXISTS CONSTRAINTS",
        "SHOW NODE CONSTRAINTS",
        "SHOW RANGE CONSTRAINTS",
        "SHOW NODE PROPERTY KEY CONSTRAINTS",
        "SHOW ALL NODE KEY CONSTRAINTS",
        "SHOW CONSTRAINTS WHERE options IS NOT NULL",
    ] {
        assert!(parse(source).is_err(), "{source}");
    }
}

#[test]
fn management_commands_remain_outside_graph_plan() {
    for source in [
        "SHOW DATABASES",
        "SHOW USERS",
        "SHOW PRIVILEGES",
        "TERMINATE TRANSACTIONS",
        "CREATE DATABASE sample",
        "CREATE USER alice",
        "GRANT admin TO alice",
    ] {
        let query = parse(source).unwrap();
        assert!(
            matches!(
                plan(&query),
                Err(cypher_rs_zk::plan::PlanError::UnsupportedClause(
                    "administration"
                ))
            ),
            "unexpected graph plan for {source}"
        );
    }
}

#[test]
fn parses_show_transaction_commands() {
    let query = parse("SHOW TRANSACTIONS").unwrap();
    assert!(matches!(
        query.clauses[0],
        Clause::AdminCommand(AdminCommand::ShowTransactions)
    ));
}

#[test]
fn show_transactions_preserves_id_filters_and_projection() {
    let query =
        parse("SHOW TRANSACTION 'neo4j-transaction-1', $ids YIELD transactionId AS id RETURN id")
            .unwrap();
    let [
        Clause::AdminCommand(AdminCommand::ShowWithYield {
            kind: AdminCommandKind::Transactions,
            transaction_targets,
            yields,
            projection: Some(_),
            ..
        }),
    ] = query.clauses.as_slice()
    else {
        panic!("expected targeted SHOW TRANSACTIONS with projection");
    };
    assert_eq!(
        transaction_targets,
        &[
            cypher_rs_zk::Expr::Literal(cypher_rs_zk::Literal::String(
                "neo4j-transaction-1".into()
            )),
            cypher_rs_zk::Expr::Param("ids".into()),
        ]
    );
    assert_eq!(yields[0].binding(), "id");
    assert!(!cypher_rs_zk::analyze(&query).has_errors());
    assert!(!cypher_rs_zk::analyze(&parse("SHOW TRANSACTIONS $ids").unwrap()).has_errors());

    let invalid = parse("SHOW TRANSACTIONS ['neo4j-transaction-1', 42] YIELD *").unwrap();
    assert!(
        cypher_rs_zk::analyze(&invalid)
            .errors()
            .any(|issue| issue.code == "type-mismatch")
    );
}

#[test]
fn parses_show_schema_commands() {
    assert!(matches!(
        parse("SHOW INDEXES").unwrap().clauses[0],
        Clause::AdminCommand(AdminCommand::ShowIndexes)
    ));
    assert!(matches!(
        parse("SHOW CONSTRAINTS").unwrap().clauses[0],
        Clause::AdminCommand(AdminCommand::ShowConstraints)
    ));
}

#[test]
fn show_commands_are_isolated_statements() {
    assert!(parse("SHOW DATABASES RETURN 1").is_ok());
    assert!(parse("SHOW INDEXES; RETURN 1").is_ok());
    assert!(parse("SHOW DATABASES SHOW TRANSACTIONS").is_err());
}

#[test]
fn show_commands_preserve_yield_projection() {
    let query = parse("SHOW DATABASES YIELD name").unwrap();
    assert!(matches!(
        query.clauses[0],
        Clause::AdminCommand(AdminCommand::ShowWithYield {
            kind: AdminCommandKind::Databases,
            ..
        })
    ));
}

#[test]
fn show_commands_preserve_where_filter() {
    let query = parse("SHOW DATABASES YIELD name WHERE name = 'neo4j'").unwrap();
    assert!(matches!(
        query.clauses[0],
        Clause::AdminCommand(AdminCommand::ShowWithYield {
            predicate: Some(_),
            ..
        })
    ));
}

#[test]
fn show_commands_preserve_return_projection() {
    let query = parse("SHOW DATABASES YIELD name RETURN name").unwrap();
    assert!(matches!(
        query.clauses[0],
        Clause::AdminCommand(AdminCommand::ShowWithYield {
            projection: Some(_),
            ..
        })
    ));
}

#[test]
fn show_commands_preserve_order_and_paging() {
    let query =
        parse("SHOW DATABASES YIELD name RETURN name ORDER BY name SKIP 1 LIMIT 2").unwrap();
    assert!(
        matches!(&query.clauses[0], Clause::AdminCommand(AdminCommand::ShowWithYield { order_by, skip: Some(_), limit: Some(_), .. }) if order_by.len() == 1)
    );
}

#[test]
fn show_preserves_pagination_before_where_and_return() {
    use cypher_rs_zk::{Expr, Literal};

    let query = parse(
        "CYPHER 25 SHOW DATABASES YIELD name AS db ORDER BY name OFFSET 1 LIMIT 2 \
         WHERE name = 'system' RETURN db AS result ORDER BY result DESC SKIP 0 LIMIT 1",
    )
    .unwrap();
    let [
        Clause::AdminCommand(AdminCommand::ShowWithYield {
            yield_page: Some(page),
            predicate: Some(_),
            projection: Some(_),
            order_by,
            skip,
            limit,
            ..
        }),
    ] = query.clauses.as_slice()
    else {
        panic!("expected separate YIELD and RETURN pagination");
    };
    assert_eq!(page.order_by[0].expr, Expr::Variable("name".into()));
    assert_eq!(page.skip, Some(Expr::Literal(Literal::Int(1))));
    assert_eq!(page.limit, Some(Expr::Literal(Literal::Int(2))));
    assert_eq!(order_by[0].expr, Expr::Variable("result".into()));
    assert_eq!(*skip, Some(Expr::Literal(Literal::Int(0))));
    assert_eq!(*limit, Some(Expr::Literal(Literal::Int(1))));
    let report = cypher_rs_zk::analyze(&query);
    assert!(!report.has_errors(), "{report:?}");

    let query = parse("SHOW DATABASES YIELD * LIMIT 1 WHERE name = 'system'").unwrap();
    assert!(matches!(
        query.clauses.as_slice(),
        [Clause::AdminCommand(AdminCommand::ShowWithYield {
            yield_page: Some(_),
            limit: None,
            ..
        })]
    ));

    for source in [
        "SHOW DATABASES YIELD name ORDER BY type RETURN name",
        "SHOW DATABASES YIELD name ORDER BY db RETURN name AS db",
        "SHOW DATABASES YIELD name ORDER BY count(*) RETURN name",
        "SHOW DATABASES YIELD name AS db RETURN db ORDER BY name",
    ] {
        assert!(parse(source).is_err(), "{source}");
    }

    for source in [
        "SHOW DATABASES YIELD name OFFSET name RETURN name",
        "SHOW DATABASES YIELD name LIMIT 'invalid' RETURN name",
        "SHOW DATABASES YIELD name SKIP -1 RETURN name",
    ] {
        let report = cypher_rs_zk::analyze(&parse(source).unwrap());
        assert!(report.has_errors(), "{source}");
    }
}

#[test]
fn parses_show_users_and_roles() {
    assert!(matches!(
        parse("SHOW USERS").unwrap().clauses[0],
        Clause::AdminCommand(AdminCommand::ShowUsers)
    ));
    assert!(matches!(
        parse("SHOW ROLES").unwrap().clauses[0],
        Clause::AdminCommand(AdminCommand::ShowRoles)
    ));
}

#[test]
fn show_kinds_expose_result_columns() {
    assert!(
        AdminCommandKind::Databases
            .result_columns()
            .contains(&"name")
    );
    assert!(
        AdminCommandKind::Privileges
            .result_columns()
            .contains(&"action")
    );
}

#[test]
fn show_yield_rejects_unknown_columns() {
    assert!(parse("SHOW DATABASES YIELD unknown").is_err());
    assert!(parse("SHOW DATABASES YIELD name").is_ok());
}

#[test]
fn show_return_rejects_unknown_columns() {
    assert!(parse("SHOW DATABASES YIELD name RETURN unknown").is_err());
    assert!(parse("SHOW DATABASES YIELD name RETURN name").is_ok());
}

#[test]
fn show_order_by_rejects_unknown_columns() {
    assert!(parse("SHOW DATABASES YIELD name RETURN name ORDER BY unknown").is_err());
    assert!(parse("SHOW DATABASES YIELD name RETURN name ORDER BY name").is_ok());
}

#[test]
fn show_return_aliases_enter_scope_only_for_sorting() {
    let query = parse(
        "SHOW DATABASES YIELD name, type RETURN name AS database_name ORDER BY database_name, type",
    )
    .unwrap();
    let report = cypher_rs_zk::analyze(&query);
    assert!(!report.has_errors(), "{report:?}");

    for source in [
        "SHOW DATABASES YIELD name WHERE database_name = 'neo4j' RETURN name AS database_name",
        "SHOW DATABASES YIELD name RETURN name AS database_name, database_name",
    ] {
        assert!(parse(source).is_err(), "{source}");
    }

    let query =
        parse("SHOW DATABASES YIELD name RETURN 1 AS sort_key ORDER BY toLower(sort_key)").unwrap();
    let report = cypher_rs_zk::analyze(&query);
    assert!(
        report
            .issues
            .iter()
            .any(|issue| issue.code == "type-mismatch"),
        "{report:?}"
    );
}

#[test]
fn show_distinct_and_aggregating_return_limit_order_by_scope() {
    for pipeline in [
        "DISTINCT name AS db ORDER BY db",
        "DISTINCT name AS db ORDER BY toLower(name)",
        "DISTINCT toLower(name) AS db ORDER BY size(TOLOWER(name))",
        "DISTINCT * ORDER BY type",
        "name AS db, count(*) AS hits ORDER BY toLower(name), hits",
        "count(name) AS hits ORDER BY count(name) + 1",
        "1 + count(*) AS hits ORDER BY 1 + count(*)",
        "1 + count(*) AS hits ORDER BY 1 + COUNT(*)",
        "DISTINCT [toLower(name)][0] AS db ORDER BY [TOLOWER(name)][0]",
        "DISTINCT CASE WHEN size(name) > 0 THEN toLower(name) ELSE name END AS db \
         ORDER BY CASE WHEN SIZE(name) > 0 THEN TOLOWER(name) ELSE name END",
    ] {
        let query = parse(&format!(
            "SHOW DATABASES YIELD name, type RETURN {pipeline}"
        ))
        .unwrap();
        let report = cypher_rs_zk::analyze(&query);
        assert!(!report.has_errors(), "{pipeline}: {report:?}");
    }

    for pipeline in [
        "DISTINCT name AS db ORDER BY size(db) + size(type)",
        "DISTINCT toLower(name) AS db ORDER BY name",
        "name AS db, count(*) AS hits ORDER BY type",
        "count(name) AS hits ORDER BY name",
        "count(name) AS hits ORDER BY count(type)",
        "1 + count(*) AS hits ORDER BY count(*)",
        "1 + count(*) AS hits ORDER BY 2 + COUNT(*)",
        "1 + count(name) AS hits ORDER BY 1 + COUNT(DISTINCT name)",
        "DISTINCT toLower(name) + 'Suffix' AS db ORDER BY TOLOWER(name) + 'suffix'",
        "DISTINCT example.lookup(name) + 'x' AS db ORDER BY example.LOOKUP(name) + 'x'",
        "name ORDER BY count(*)",
    ] {
        assert!(
            parse(&format!(
                "SHOW DATABASES YIELD name, type RETURN {pipeline}"
            ))
            .is_err(),
            "{pipeline}"
        );
    }
}

#[test]
fn show_paging_requires_integers() {
    let invalid =
        cypher_rs_zk::analyze(&parse("SHOW DATABASES YIELD name RETURN name SKIP 'x'").unwrap());
    assert!(invalid.has_errors());
}

#[test]
fn show_where_rejects_unknown_columns() {
    assert!(parse("SHOW DATABASES YIELD name WHERE unknown = 'neo4j'").is_err());
    assert!(parse("SHOW DATABASES YIELD name WHERE name = 'neo4j'").is_ok());
}

#[test]
fn show_yield_scope_is_used_for_semantic_type_checks() {
    let query = parse("SHOW DATABASES YIELD name WHERE name = 'neo4j' SKIP 1").unwrap();
    let report = cypher_rs_zk::analyze(&query);
    assert!(!report.has_errors(), "{report:?}");
}

#[test]
fn show_yield_alias_scope_is_preserved() {
    let query = parse(
        "SHOW DATABASES YIELD name AS database_name WHERE database_name = 'neo4j' RETURN database_name ORDER BY database_name",
    )
    .unwrap();
    let report = cypher_rs_zk::analyze(&query);
    assert!(!report.has_errors(), "{report:?}");
}

#[test]
fn rejects_duplicate_show_yield_bindings() {
    assert!(parse("SHOW DATABASES YIELD name, name").is_err());
    assert!(parse("SHOW DATABASES YIELD name AS value, status AS value").is_err());
}

#[test]
fn show_yield_bindings_remain_case_sensitive() {
    assert!(parse("SHOW DATABASES YIELD name AS Value, type AS value").is_ok());
}

#[test]
fn show_return_and_order_by_check_expression_columns() {
    assert!(parse("SHOW DATABASES YIELD name RETURN unknown.foo").is_err());
    assert!(parse("SHOW DATABASES YIELD name RETURN name ORDER BY unknown.foo").is_err());
}

#[test]
fn all_show_kinds_have_nonempty_result_columns() {
    for kind in [
        AdminCommandKind::Databases,
        AdminCommandKind::Transactions,
        AdminCommandKind::Indexes,
        AdminCommandKind::Constraints,
        AdminCommandKind::Users,
        AdminCommandKind::Roles,
        AdminCommandKind::Aliases,
        AdminCommandKind::Settings,
        AdminCommandKind::Privileges,
        AdminCommandKind::SupportedPrivileges,
        AdminCommandKind::Procedures,
        AdminCommandKind::Functions,
        AdminCommandKind::Servers,
    ] {
        assert!(!kind.result_columns().is_empty());
    }
}
#[test]
fn dispatches_valid_admin_commands_and_rejects_invalid_calls_before_dispatch() {
    #[derive(Default)]
    struct Backend(Vec<(AdminCommand, Vec<QueryOption>)>);
    impl AdminBackend for Backend {
        type Output = usize;
        type Error = &'static str;

        fn execute_admin(
            &mut self,
            command: &AdminCommand,
            options: &[QueryOption],
        ) -> Result<usize, &'static str> {
            self.0.push((command.clone(), options.to_vec()));
            match command {
                AdminCommand::DropUser(_) => Err("backend rejected command"),
                _ => Ok(self.0.len()),
            }
        }
    }

    let mut backend = Backend::default();
    let query = parse(
        "CYPHER 25 SHOW DATABASES YIELD name ORDER BY name LIMIT 2 RETURN name AS db ORDER BY db LIMIT 1",
    )
    .unwrap();
    assert_eq!(execute_admin(&query, &mut backend), Ok(1));
    assert!(matches!(
        &backend.0[0].0,
        AdminCommand::ShowWithYield { yield_page: Some(page), order_by, .. }
            if page.order_by.len() == 1
                && page.limit == Some(cypher_rs_zk::Expr::Literal(cypher_rs_zk::Literal::Int(2)))
                && order_by.len() == 1
                && order_by[0].expr == cypher_rs_zk::Expr::Variable("db".into())
    ));
    assert_eq!(backend.0[0].1, query.options);
    let mut index_backend = Backend::default();
    let indexes = parse("SHOW LOOKUP INDEXES YIELD name, options").unwrap();
    assert_eq!(execute_admin(&indexes, &mut index_backend), Ok(1));
    assert!(matches!(
        &index_backend.0[0].0,
        AdminCommand::ShowWithYield {
            index_type: Some(ShowIndexType::Lookup),
            ..
        }
    ));
    let constraints = parse("SHOW NODE KEY CONSTRAINTS YIELD name").unwrap();
    assert_eq!(execute_admin(&constraints, &mut index_backend), Ok(2));
    assert!(matches!(
        &index_backend.0[1].0,
        AdminCommand::ShowWithYield {
            constraint_filter: Some(ShowConstraintFilter::ByType {
                constraint_type: ShowConstraintType::Key,
                entity: Some(ConstraintEntity::Node),
            }),
            ..
        }
    ));
    for source in ["RETURN 1", "SHOW DATABASES; SHOW USERS"] {
        assert_eq!(
            execute_admin(&parse(source).unwrap(), &mut backend),
            Err(AdminExecutionError::UnsupportedStatement)
        );
    }
    for source in ["EXPLAIN SHOW DATABASES", "PROFILE SHOW DATABASES"] {
        assert_eq!(
            execute_admin(&parse(source).unwrap(), &mut backend),
            Err(AdminExecutionError::UnsupportedOption)
        );
    }
    let invalid = parse("SHOW DATABASES YIELD name LIMIT 'invalid'").unwrap();
    assert!(
        matches!(execute_admin(&invalid, &mut backend), Err(AdminExecutionError::SemanticErrors(issues)) if issues.iter().any(|issue| issue.code == "type-mismatch"))
    );
    assert_eq!(backend.0.len(), 1);

    let mut query =
        parse("SHOW DATABASES YIELD name, type RETURN count(name) AS hits ORDER BY hits").unwrap();
    let [Clause::AdminCommand(AdminCommand::ShowWithYield { order_by, .. })] =
        query.clauses.as_mut_slice()
    else {
        panic!("expected SHOW with ORDER BY");
    };
    order_by[0].expr = cypher_rs_zk::Expr::Variable("type".into());
    assert!(matches!(
        execute_admin(&query, &mut backend),
        Err(AdminExecutionError::SemanticErrors(issues)) if issues.iter().any(|issue| issue.code == "unbound-variable")
    ));
    assert_eq!(backend.0.len(), 1);

    for (yield_all, fields, code) in [
        (false, &["missing"][..], "UNKNOWN_SHOW_YIELD_COLUMN"),
        (false, &["name", "type"][..], "DUPLICATE_SHOW_YIELD_BINDING"),
        (true, &["name"][..], "INVALID_SHOW_YIELD"),
    ] {
        let mut query = parse("SHOW DATABASES YIELD name").unwrap();
        let [
            Clause::AdminCommand(AdminCommand::ShowWithYield {
                yield_all: wildcard,
                yields,
                ..
            }),
        ] = query.clauses.as_mut_slice()
        else {
            panic!("expected SHOW with YIELD");
        };
        *wildcard = yield_all;
        *yields = fields
            .iter()
            .map(|field| cypher_rs_zk::YieldItem {
                field: (*field).into(),
                alias: Some("value".into()),
            })
            .collect();
        assert!(matches!(
            execute_admin(&query, &mut backend),
            Err(AdminExecutionError::SemanticErrors(issues))
                if issues.iter().any(|issue| issue.code == code)
        ));
        assert_eq!(backend.0.len(), 1);
    }

    let drop = parse("DROP USER example").unwrap();
    assert_eq!(
        execute_admin(&drop, &mut backend),
        Err(AdminExecutionError::Backend("backend rejected command"))
    );
}

#[test]
fn dispatches_multiple_admin_statements_in_source_order() {
    #[derive(Default)]
    struct Backend(Vec<(AdminCommand, Vec<QueryOption>)>);
    impl AdminBackend for Backend {
        type Output = String;
        type Error = &'static str;

        fn execute_admin(
            &mut self,
            command: &AdminCommand,
            options: &[QueryOption],
        ) -> Result<String, Self::Error> {
            let name = match command {
                AdminCommand::ShowDatabases
                | AdminCommand::ShowUsers
                | AdminCommand::ShowWithYield { .. } => "SHOW",
                AdminCommand::DropUser(_) => "DROP USER",
                _ => "OTHER",
            };
            self.0.push((command.clone(), options.to_vec()));
            if matches!(command, AdminCommand::DropUser(_)) {
                return Err("backend rejected command");
            }
            Ok(name.into())
        }
    }
    let query = parse("CYPHER 25 SHOW DATABASES; CYPHER 5 SHOW USERS").unwrap();
    let mut backend = Backend::default();
    assert_eq!(
        execute_admin_statements(&query, &mut backend).unwrap(),
        ["SHOW".to_owned(), "SHOW".to_owned()],
    );
    assert_eq!(
        backend.0,
        [
            (AdminCommand::ShowDatabases, query.options.clone()),
            (
                AdminCommand::ShowUsers,
                query.additional_statement_options[0].clone()
            ),
        ]
    );

    let mut backend = Backend::default();
    for source in [
        "SHOW DATABASES; RETURN 1",
        "SHOW DATABASES; PROFILE SHOW USERS",
        "SHOW DATABASES; SHOW USERS YIELD user LIMIT 'invalid'",
    ] {
        assert!(
            execute_admin_statements(&parse(source).unwrap(), &mut backend).is_err(),
            "{source}"
        );
        assert!(backend.0.is_empty());
    }
    let mut malformed = query;
    malformed.additional_statement_options.clear();
    assert_eq!(
        execute_admin_statements(&malformed, &mut backend),
        Err(AdminExecutionError::UnsupportedStatement),
    );
    assert!(backend.0.is_empty());

    let failing = parse("SHOW DATABASES; DROP USER example; SHOW USERS").unwrap();
    assert_eq!(
        execute_admin_statements(&failing, &mut backend),
        Err(AdminExecutionError::Backend("backend rejected command")),
    );
    assert_eq!(backend.0.len(), 2);

    let mut backend = Backend::default();
    let invalid = parse("SHOW DATABASES; SHOW USERS YIELD user LIMIT 'invalid'").unwrap();
    assert!(matches!(
        execute_admin_statements_with_details(&invalid, &mut backend),
        Err(AdminBatchExecutionError::Validation {
            statement_number: 2,
            cause: AdminExecutionError::SemanticErrors(issues),
        }) if issues.iter().any(|issue| issue.code == "type-mismatch")
    ));
    assert_eq!(
        execute_admin_statements_with_details(&malformed, &mut backend),
        Err(AdminBatchExecutionError::InvalidBatch),
    );
    assert!(backend.0.is_empty());
    assert_eq!(
        execute_admin_statements_with_details(&failing, &mut backend),
        Err(AdminBatchExecutionError::Backend {
            statement_number: 2,
            cause: "backend rejected command",
            completed: vec!["SHOW".to_owned()],
        }),
    );
    assert_eq!(backend.0.len(), 2);
}

#[test]
fn dispatches_every_admin_command_family_through_one_backend() {
    #[derive(Default)]
    struct Backend(usize);
    impl AdminBackend for Backend {
        type Output = ();
        type Error = ();

        fn execute_admin(&mut self, _: &AdminCommand, _: &[QueryOption]) -> Result<(), ()> {
            self.0 += 1;
            Ok(())
        }
    }

    let sources = [
        "SHOW DATABASES",
        "SHOW CURRENT USER",
        "SHOW USERS WITH AUTH",
        "SHOW ROLES",
        "SHOW SETTINGS",
        "SHOW INDEXES",
        "SHOW CONSTRAINTS",
        "SHOW ALIASES",
        "SHOW PROCEDURES",
        "SHOW FUNCTIONS",
        "SHOW PRIVILEGES",
        "SHOW SUPPORTED PRIVILEGES",
        "SHOW SERVERS",
        "SHOW TRANSACTIONS",
        "TERMINATE TRANSACTIONS 'tx-1'",
        "CREATE DATABASE example",
        "DROP DATABASE example",
        "START DATABASE example",
        "STOP DATABASE example",
        "CREATE USER alice",
        "DROP USER alice",
        "CREATE ROLE readers",
        "DROP ROLE readers",
        "CREATE ALIAS reporting",
        "DROP ALIAS reporting",
        "ALTER ALIAS reporting",
        "GRANT admin TO alice",
        "DENY admin TO alice",
        "REVOKE admin TO alice",
    ];
    let mut backend = Backend::default();
    for source in sources {
        execute_admin(&parse(source).unwrap(), &mut backend)
            .unwrap_or_else(|error| panic!("{source}: {error:?}"));
    }
    assert_eq!(backend.0, 29);
}
