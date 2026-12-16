use cypher_rs_zk::admin::{AdminBackend, AdminExecutionError, execute_admin};
use cypher_rs_zk::ast::{
    AdminCommand, AdminCommandKind, Clause, ShowPrivilegeOptions, ShowPrivilegeSubject,
};
use cypher_rs_zk::parse;
use cypher_rs_zk::{CypherType, QueryOption};

#[test]
fn parses_show_privileges() {
    assert!(matches!(
        parse("SHOW PRIVILEGES").unwrap().clauses[0],
        Clause::AdminCommand(AdminCommand::ShowPrivileges)
    ));
    for (source, expected) in [
        (
            "SHOW SUPPORTED PRIVILEGES",
            ShowPrivilegeOptions {
                ..Default::default()
            },
        ),
        (
            "SHOW ALL PRIVILEGES AS COMMANDS",
            ShowPrivilegeOptions {
                all: true,
                as_commands: true,
                ..Default::default()
            },
        ),
        (
            "SHOW PRIVILEGES AS REVOKE COMMANDS",
            ShowPrivilegeOptions {
                as_commands: true,
                as_revoke_commands: true,
                ..Default::default()
            },
        ),
        (
            "SHOW ROLE neo4j PRIVILEGES AS COMMANDS",
            ShowPrivilegeOptions {
                subject: Some(ShowPrivilegeSubject::Role(vec![
                    cypher_rs_zk::ast::DatabaseTarget::Name("neo4j".into()),
                ])),
                as_commands: true,
                ..Default::default()
            },
        ),
        (
            "SHOW USER alice, bob PRIVILEGES",
            ShowPrivilegeOptions {
                subject: Some(ShowPrivilegeSubject::User(vec![
                    cypher_rs_zk::ast::DatabaseTarget::Name("alice".into()),
                    cypher_rs_zk::ast::DatabaseTarget::Name("bob".into()),
                ])),
                ..Default::default()
            },
        ),
    ] {
        let query = parse(source).unwrap();
        if source.starts_with("SHOW SUPPORTED") {
            assert!(matches!(
                query.clauses.as_slice(),
                [Clause::AdminCommand(AdminCommand::ShowSupportedPrivileges)]
            ));
            continue;
        }
        assert!(
            matches!(
                query.clauses.as_slice(),
                [Clause::AdminCommand(AdminCommand::ShowWithYield {
                    kind: AdminCommandKind::Privileges,
                    privilege_options: Some(actual),
                    ..
                })] if *actual == expected
            ),
            "{source}"
        );
    }
    for source in [
        "SHOW AUTH RULE native PRIVILEGES",
        "SHOW PRIVILEGES AS REVOKE",
        "SHOW SUPPORTED PRIVILEGES AS COMMANDS",
        "SHOW PRIVILEGES YIELD command",
    ] {
        assert!(parse(source).is_err(), "{source}");
    }

    struct Backend;
    impl AdminBackend for Backend {
        type Output = AdminCommand;
        type Error = ();

        fn parameter_type(&self, name: &str) -> Option<CypherType> {
            match name {
                "role" | "user" => Some(CypherType::String),
                "bad" => Some(CypherType::Integer),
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

    let query = parse("SHOW ROLE $role PRIVILEGES AS COMMANDS YIELD command").unwrap();
    assert!(matches!(
        execute_admin(&query, &mut Backend),
        Ok(AdminCommand::ShowWithYield {
            privilege_options: Some(ShowPrivilegeOptions {
                subject: Some(ShowPrivilegeSubject::Role(names)),
                as_commands: true,
                ..
            }),
            ..
        }) if names == vec![cypher_rs_zk::ast::DatabaseTarget::Parameter("role".into())]
    ));

    for source in ["SHOW ROLE $bad PRIVILEGES", "SHOW USER $bad PRIVILEGES"] {
        let query = parse(source).unwrap();
        assert!(
            matches!(
                execute_admin(&query, &mut Backend),
                Err(AdminExecutionError::SemanticErrors(issues))
                    if issues.iter().any(|issue| issue.code == "type-mismatch")
            ),
            "{source}"
        );
    }
    assert!(parse("SHOW PRIVILEGES AS COMMANDS YIELD action").is_err());
    let supported =
        parse("SHOW SUPPORTED PRIVILEGES YIELD action, qualifier RETURN action").unwrap();
    assert!(matches!(
        supported.clauses.as_slice(),
        [Clause::AdminCommand(AdminCommand::ShowWithYield {
            kind: AdminCommandKind::SupportedPrivileges,
            yields,
            projection: Some(_),
            ..
        })] if yields.len() == 2
    ));
}
