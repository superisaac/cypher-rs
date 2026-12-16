use cypher_rs_zk::admin::{AdminBackend, AdminExecutionError, execute_admin};
use cypher_rs_zk::ast::{
    AdminCommand, AdminCommandKind, Clause, DatabaseAccess, DatabaseAlterChanges,
    DatabaseAlterSettings, DatabaseCreateOptions, DatabaseCypherVersion, DatabaseDropAliases,
    DatabaseDropData, DatabaseOperation, DatabaseReplicaCount, DatabaseTarget, DatabaseTopology,
    DatabaseWait, ShowDatabaseTarget,
};
use cypher_rs_zk::{CypherType, QueryOption, parse, plan};

#[test]
fn parses_database_lifecycle_commands() {
    assert!(
        matches!(&parse("CREATE DATABASE neo4j").unwrap().clauses[0], Clause::AdminCommand(AdminCommand::CreateDatabase { name, if_not_exists: false }) if name == "neo4j")
    );
    assert!(
        matches!(&parse("DROP DATABASE neo4j").unwrap().clauses[0], Clause::AdminCommand(AdminCommand::DropDatabase { name, if_exists: false }) if name == "neo4j")
    );
    assert!(plan(&parse("CREATE DATABASE neo4j").unwrap()).is_err());
}

#[test]
fn parses_database_existence_modifiers() {
    assert!(matches!(
        &parse("CREATE DATABASE neo4j IF NOT EXISTS")
            .unwrap()
            .clauses[0],
        Clause::AdminCommand(AdminCommand::CreateDatabase {
            if_not_exists: true,
            ..
        })
    ));
    assert!(matches!(
        &parse("DROP DATABASE neo4j IF EXISTS").unwrap().clauses[0],
        Clause::AdminCommand(AdminCommand::DropDatabase {
            if_exists: true,
            ..
        })
    ));
}

#[test]
fn parses_database_state_commands() {
    assert!(
        matches!(&parse("ALTER DATABASE neo4j").unwrap().clauses[0], Clause::AdminCommand(AdminCommand::AlterDatabase(name)) if name == "neo4j")
    );
    assert!(
        matches!(&parse("START DATABASE neo4j").unwrap().clauses[0], Clause::AdminCommand(AdminCommand::StartDatabase(name)) if name == "neo4j")
    );
    assert!(
        matches!(&parse("STOP DATABASE neo4j").unwrap().clauses[0], Clause::AdminCommand(AdminCommand::StopDatabase(name)) if name == "neo4j")
    );
}

#[test]
fn preserves_database_targets_and_wait_modes_through_dispatch() {
    struct Backend;

    impl AdminBackend for Backend {
        type Output = AdminCommand;
        type Error = ();

        fn parameter_type(&self, name: &str) -> Option<CypherType> {
            match name {
                "db" => Some(CypherType::String),
                "opts" => Some(CypherType::Map),
                "replicas" => Some(CypherType::Integer),
                "bad" => Some(CypherType::Integer),
                _ => None,
            }
        }

        fn execute_admin(
            &mut self,
            command: &AdminCommand,
            _: &[QueryOption],
        ) -> Result<Self::Output, Self::Error> {
            Ok(command.clone())
        }
    }

    for (source, operation, target, wait) in [
        (
            "ALTER DATABASE $db IF EXISTS SET TOPOLOGY $replicas PRIMARY SET ACCESS READ ONLY SET DEFAULT LANGUAGE CYPHER 25 SET OPTION txLogEnrichment $mode WAIT 5 SEC",
            DatabaseOperation::Alter {
                if_exists: true,
                changes: DatabaseAlterChanges::Set(Box::new(DatabaseAlterSettings {
                    access: Some(DatabaseAccess::ReadOnly),
                    topology: Some(DatabaseTopology {
                        primaries: Some(DatabaseReplicaCount::Parameter("replicas".into())),
                        secondaries: None,
                    }),
                    default_language: Some(DatabaseCypherVersion::V25),
                    options: vec![(
                        "txLogEnrichment".into(),
                        cypher_rs_zk::Expr::Param("mode".into()),
                    )],
                })),
            },
            DatabaseTarget::Parameter("db".into()),
            Some(DatabaseWait::Wait { seconds: Some(5) }),
        ),
        (
            "ALTER DATABASE example REMOVE OPTION one REMOVE OPTION two NOWAIT",
            DatabaseOperation::Alter {
                if_exists: false,
                changes: DatabaseAlterChanges::RemoveOptions(vec!["one".into(), "two".into()]),
            },
            DatabaseTarget::Name("example".into()),
            Some(DatabaseWait::NoWait),
        ),
        (
            "CREATE DATABASE `example-db` IF NOT EXISTS WAIT 5 SECONDS",
            DatabaseOperation::Create {
                if_not_exists: true,
            },
            DatabaseTarget::Name("example-db".into()),
            Some(DatabaseWait::Wait { seconds: Some(5) }),
        ),
        (
            "CREATE OR REPLACE DATABASE $db SET DEFAULT LANGUAGE CYPHER 25 SET TOPOLOGY 0 SECONDARIES $replicas PRIMARY OPTIONS $opts WAIT",
            DatabaseOperation::CreateWithOptions(Box::new(DatabaseCreateOptions {
                or_replace: true,
                default_language: Some(DatabaseCypherVersion::V25),
                topology: Some(DatabaseTopology {
                    primaries: Some(DatabaseReplicaCount::Parameter("replicas".into())),
                    secondaries: Some(DatabaseReplicaCount::Literal(0)),
                }),
                options: Some(cypher_rs_zk::Expr::Param("opts".into())),
                ..Default::default()
            })),
            DatabaseTarget::Parameter("db".into()),
            Some(DatabaseWait::Wait { seconds: None }),
        ),
        (
            "CREATE COMPOSITE DATABASE example IF NOT EXISTS DEFAULT LANGUAGE CYPHER 5 OPTIONS {}",
            DatabaseOperation::CreateWithOptions(Box::new(DatabaseCreateOptions {
                composite: true,
                if_not_exists: true,
                default_language: Some(DatabaseCypherVersion::V5),
                options: Some(cypher_rs_zk::Expr::Map(vec![])),
                ..Default::default()
            })),
            DatabaseTarget::Name("example".into()),
            None,
        ),
        (
            "DROP DATABASE $db IF EXISTS NOWAIT",
            DatabaseOperation::Drop { if_exists: true },
            DatabaseTarget::Parameter("db".into()),
            Some(DatabaseWait::NoWait),
        ),
        (
            "DROP COMPOSITE DATABASE $db IF EXISTS CASCADE ALIASES DUMP DATA WAIT 5 SEC",
            DatabaseOperation::DropWithOptions {
                if_exists: true,
                composite: true,
                aliases: Some(DatabaseDropAliases::Cascade),
                data: Some(DatabaseDropData::Dump),
            },
            DatabaseTarget::Parameter("db".into()),
            Some(DatabaseWait::Wait { seconds: Some(5) }),
        ),
        (
            "DROP DATABASE example RESTRICT DESTROY DATA",
            DatabaseOperation::DropWithOptions {
                if_exists: false,
                composite: false,
                aliases: Some(DatabaseDropAliases::Restrict),
                data: Some(DatabaseDropData::Destroy),
            },
            DatabaseTarget::Name("example".into()),
            None,
        ),
        (
            "DROP DATABASE example CASCADE ALIAS",
            DatabaseOperation::DropWithOptions {
                if_exists: false,
                composite: false,
                aliases: Some(DatabaseDropAliases::Cascade),
                data: None,
            },
            DatabaseTarget::Name("example".into()),
            None,
        ),
        (
            "DROP COMPOSITE DATABASE example",
            DatabaseOperation::DropWithOptions {
                if_exists: false,
                composite: true,
                aliases: None,
                data: None,
            },
            DatabaseTarget::Name("example".into()),
            None,
        ),
        (
            "START DATABASE $db WAIT",
            DatabaseOperation::Start,
            DatabaseTarget::Parameter("db".into()),
            Some(DatabaseWait::Wait { seconds: None }),
        ),
        (
            "STOP DATABASE example WAIT 0 SEC",
            DatabaseOperation::Stop,
            DatabaseTarget::Name("example".into()),
            Some(DatabaseWait::Wait { seconds: Some(0) }),
        ),
        (
            "START DATABASE $unknown",
            DatabaseOperation::Start,
            DatabaseTarget::Parameter("unknown".into()),
            None,
        ),
    ] {
        let query = parse(source).unwrap();
        assert_eq!(
            execute_admin(&query, &mut Backend),
            Ok(AdminCommand::DatabaseLifecycle {
                operation,
                target,
                wait
            }),
        );
        assert!(plan(&query).is_err(), "{source}");
    }

    for source in [
        "START DATABASE $bad WAIT",
        "CREATE DATABASE example TOPOLOGY $db PRIMARY",
        "CREATE DATABASE example OPTIONS $bad",
        "ALTER DATABASE example SET TOPOLOGY $db PRIMARY",
        "ALTER DATABASE $bad SET ACCESS READ WRITE",
        "SHOW DATABASE $bad YIELD name",
    ] {
        let invalid = parse(source).unwrap();
        assert!(
            matches!(
                execute_admin(&invalid, &mut Backend),
                Err(AdminExecutionError::SemanticErrors(issues))
                    if issues.iter().any(|issue| issue.code == "type-mismatch")
            ),
            "{source}"
        );
    }

    let query = parse("SHOW DATABASE $db YIELD name AS db RETURN db ORDER BY db").unwrap();
    assert!(matches!(
        execute_admin(&query, &mut Backend),
        Ok(AdminCommand::ShowWithYield {
            database_target: Some(ShowDatabaseTarget::Parameter(name)),
            projection: Some(_),
            ..
        }) if name == "db"
    ));
}

#[test]
fn show_database_selectors_preserve_names_and_column_scope() {
    assert_eq!(
        parse("SHOW DATABASE").unwrap().clauses,
        vec![Clause::AdminCommand(AdminCommand::ShowDatabases)]
    );
    for (source, expected) in [
        (
            "SHOW DATABASES composite.`db.name` YIELD defaultLanguage",
            ShowDatabaseTarget::Name(vec!["composite".into(), "db.name".into()]),
        ),
        (
            "SHOW DATABASE `composite.db`",
            ShowDatabaseTarget::Name(vec!["composite.db".into()]),
        ),
        (
            "SHOW DEFAULT DATABASE YIELD * RETURN name, options",
            ShowDatabaseTarget::Default,
        ),
        (
            "SHOW HOME DATABASE WHERE currentStatus = 'online'",
            ShowDatabaseTarget::Home,
        ),
    ] {
        let query = parse(source).unwrap();
        assert!(
            matches!(
                query.clauses.as_slice(),
                [Clause::AdminCommand(AdminCommand::ShowWithYield {
                    kind: AdminCommandKind::Databases,
                    database_target: Some(target),
                    ..
                })] if *target == expected
            ),
            "{source}"
        );
        assert!(!cypher_rs_zk::analyze(&query).has_errors(), "{source}");
        assert!(plan(&query).is_err(), "{source}");
    }

    for source in [
        "SHOW DEFAULT DATABASE YIELD default",
        "SHOW HOME DATABASE YIELD * RETURN home",
        "SHOW DATABASE WHERE options = {}",
    ] {
        assert!(parse(source).is_err(), "{source}");
    }
}

#[test]
fn rejects_invalid_database_alter_actions() {
    for source in [
        "ALTER DATABASE example IF EXISTS",
        "ALTER DATABASE example SET ACCESS READ",
        "ALTER DATABASE example SET ACCESS READ ONLY SET ACCESS READ WRITE",
        "ALTER DATABASE example SET TOPOLOGY 1 PRIMARY SET TOPOLOGY 1 SECONDARY",
        "ALTER DATABASE example SET DEFAULT LANGUAGE CYPHER 5 SET DEFAULT LANGUAGE CYPHER 25",
        "ALTER DATABASE example SET OPTION one 1 SET OPTION one 2",
        "ALTER DATABASE example REMOVE OPTION one REMOVE OPTION one",
        "ALTER DATABASE example SET OPTION one 1 REMOVE OPTION two",
    ] {
        assert!(parse(source).is_err(), "{source}");
    }
    assert!(parse("RETURN access, read, only, write, option").is_ok());
}

#[test]
fn rejects_invalid_database_create_options() {
    for source in [
        "CREATE OR REPLACE DATABASE example IF NOT EXISTS",
        "CREATE COMPOSITE DATABASE example TOPOLOGY 1 PRIMARY",
        "CREATE DATABASE example TOPOLOGY 0 PRIMARY",
        "CREATE DATABASE example TOPOLOGY 1 PRIMARY 2 PRIMARIES",
        "CREATE DATABASE example TOPOLOGY 2147483648 PRIMARIES",
        "CREATE DATABASE example DEFAULT LANGUAGE CYPHER 5.0",
        "CREATE DATABASE example DEFAULT LANGUAGE CYPHER 4",
    ] {
        assert!(parse(source).is_err(), "{source}");
    }
    assert!(parse("RETURN topology, language, primary, secondaries").is_ok());
}

#[test]
fn rejects_invalid_database_wait_modes() {
    for suffix in [
        "WAIT -1",
        "WAIT 08",
        "WAIT 0x10",
        "WAIT 9223372036854775808",
        "WAIT $seconds",
        "NOWAIT 1",
        "WAIT NOWAIT",
    ] {
        assert!(
            parse(&format!("START DATABASE example {suffix}")).is_err(),
            "{suffix}"
        );
    }
}

#[test]
fn rejects_invalid_database_drop_options() {
    for suffix in [
        "CASCADE",
        "RESTRICT CASCADE ALIASES",
        "DUMP",
        "DESTROY",
        "DUMP DATA DESTROY DATA",
        "DUMP DATA CASCADE ALIASES",
        "WAIT 1 DUMP DATA",
    ] {
        assert!(
            parse(&format!("DROP DATABASE example {suffix}")).is_err(),
            "{suffix}"
        );
    }
    assert!(parse("RETURN composite, restrict, cascade, dump, destroy, data").is_ok());
}
