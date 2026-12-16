use cypher_rs_zk::admin::{AdminBackend, AdminExecutionError, execute_admin};
use cypher_rs_zk::ast::{
    AdminCommand, AdminCommandKind, Clause, DatabaseTarget, LocalAliasOperation,
};
use cypher_rs_zk::{CypherType, Expr, QueryOption, parse};

#[test]
fn parses_show_aliases() {
    assert!(matches!(
        parse("SHOW ALIASES").unwrap().clauses[0],
        Clause::AdminCommand(AdminCommand::ShowAliases)
    ));
    for source in ["SHOW ALIAS FOR DATABASE", "SHOW ALIASES FOR DATABASE"] {
        assert_eq!(
            parse(source).unwrap().clauses,
            vec![Clause::AdminCommand(AdminCommand::ShowAliases)]
        );
    }

    let query = parse(
        "SHOW ALIASES composite.`reporting.eu` FOR DATABASE YIELD * RETURN name, credentials, defaultLanguage",
    )
    .unwrap();
    assert!(matches!(
        query.clauses.as_slice(),
        [Clause::AdminCommand(AdminCommand::ShowWithYield {
            kind: AdminCommandKind::Aliases,
            alias_target: Some(DatabaseTarget::Qualified(parts)),
            yield_all: true,
            ..
        })] if parts == &["composite", "reporting.eu"]
    ));
    assert!(!cypher_rs_zk::analyze(&query).has_errors());

    for source in [
        "SHOW ALIAS reporting",
        "SHOW ALIASES FOR DATABASE WHERE properties = {}",
        "SHOW ALIAS reporting FOR DATABASE YIELD missing",
    ] {
        assert!(parse(source).is_err(), "{source}");
    }
}

#[test]
fn parses_alias_lifecycle_commands() {
    assert!(
        matches!(&parse("CREATE ALIAS reporting").unwrap().clauses[0], Clause::AdminCommand(AdminCommand::CreateAlias(name)) if name == "reporting")
    );
    assert!(
        matches!(&parse("DROP ALIAS reporting").unwrap().clauses[0], Clause::AdminCommand(AdminCommand::DropAlias(name)) if name == "reporting")
    );
    assert!(
        matches!(&parse("ALTER ALIAS reporting").unwrap().clauses[0], Clause::AdminCommand(AdminCommand::AlterAlias(name)) if name == "reporting")
    );
}

#[test]
fn dispatches_local_alias_operations_and_validates_parameters() {
    struct Backend;

    impl AdminBackend for Backend {
        type Output = AdminCommand;
        type Error = ();

        fn parameter_type(&self, name: &str) -> Option<CypherType> {
            match name {
                "alias" | "db" => Some(CypherType::String),
                "props" => Some(CypherType::Map),
                _ => None,
            }
        }

        fn execute_admin(
            &mut self,
            command: &AdminCommand,
            _: &[QueryOption],
        ) -> Result<AdminCommand, ()> {
            Ok(command.clone())
        }
    }

    for (source, name, operation) in [
        (
            "CREATE ALIAS composite.`reporting.eu` IF NOT EXISTS FOR DATABASE $db PROPERTIES $props",
            DatabaseTarget::Qualified(vec!["composite".into(), "reporting.eu".into()]),
            LocalAliasOperation::Create {
                target: DatabaseTarget::Parameter("db".into()),
                if_not_exists: true,
                or_replace: false,
                properties: Some(Expr::Param("props".into())),
            },
        ),
        (
            "CREATE OR REPLACE ALIAS `composite.reporting` FOR DATABASE sales",
            DatabaseTarget::Name("composite.reporting".into()),
            LocalAliasOperation::Create {
                target: DatabaseTarget::Name("sales".into()),
                if_not_exists: false,
                or_replace: true,
                properties: None,
            },
        ),
        (
            "ALTER ALIAS $alias IF EXISTS SET DATABASE PROPERTIES {} TARGET sales",
            DatabaseTarget::Parameter("alias".into()),
            LocalAliasOperation::Alter {
                if_exists: true,
                target: Some(DatabaseTarget::Name("sales".into())),
                properties: Some(Expr::Map(vec![])),
            },
        ),
        (
            "DROP ALIAS $alias IF EXISTS FOR DATABASE",
            DatabaseTarget::Parameter("alias".into()),
            LocalAliasOperation::Drop { if_exists: true },
        ),
    ] {
        assert_eq!(
            execute_admin(&parse(source).unwrap(), &mut Backend),
            Ok(AdminCommand::LocalAlias {
                name,
                operation: Box::new(operation)
            }),
            "{source}"
        );
    }

    let query = parse(
        "SHOW ALIAS $alias FOR DATABASE YIELD name AS alias, properties RETURN alias, properties ORDER BY alias",
    )
    .unwrap();
    assert!(matches!(
        execute_admin(&query, &mut Backend),
        Ok(AdminCommand::ShowWithYield {
            alias_target: Some(DatabaseTarget::Parameter(name)),
            projection: Some(_),
            ..
        }) if name == "alias"
    ));

    for source in [
        "CREATE ALIAS $props FOR DATABASE sales",
        "ALTER ALIAS reporting SET DATABASE TARGET $props",
        "ALTER ALIAS reporting SET DATABASE PROPERTIES $db",
        "SHOW ALIAS $props FOR DATABASE",
    ] {
        assert!(
            matches!(
                execute_admin(&parse(source).unwrap(), &mut Backend),
                Err(AdminExecutionError::SemanticErrors(issues))
                    if issues.iter().any(|issue| issue.code == "type-mismatch")
            ),
            "{source}"
        );
    }
}

#[test]
fn rejects_invalid_local_alias_clauses() {
    for source in [
        "CREATE OR REPLACE ALIAS reporting IF NOT EXISTS FOR DATABASE sales",
        "ALTER ALIAS reporting SET DATABASE TARGET sales TARGET movies",
        "ALTER ALIAS reporting SET DATABASE PROPERTIES {} PROPERTIES {}",
        "DROP ALIAS reporting IF EXISTS",
    ] {
        assert!(parse(source).is_err(), "{source}");
    }
}
