use cypher_rs_zk::admin::{execute_admin, AdminBackend};
use cypher_rs_zk::ast::{
    AdminCommand, AdminCommandKind, Clause, ShowRoleDetails, ShowRoleOptions, ShowRoleSelection,
};
use cypher_rs_zk::{parse, QueryOption};

#[test]
fn parses_user_and_role_lifecycle_commands() {
    assert!(
        matches!(&parse("CREATE USER alice").unwrap().clauses[0], Clause::AdminCommand(AdminCommand::CreateUser(name)) if name == "alice")
    );
    assert!(
        matches!(&parse("DROP USER alice").unwrap().clauses[0], Clause::AdminCommand(AdminCommand::DropUser(name)) if name == "alice")
    );
    assert!(
        matches!(&parse("CREATE ROLE analysts").unwrap().clauses[0], Clause::AdminCommand(AdminCommand::CreateRole(name)) if name == "analysts")
    );
    assert!(
        matches!(&parse("DROP ROLE analysts").unwrap().clauses[0], Clause::AdminCommand(AdminCommand::DropRole(name)) if name == "analysts")
    );
}

#[test]
fn show_users_uses_columns_for_the_requested_view() {
    struct Backend;

    impl AdminBackend for Backend {
        type Output = AdminCommand;
        type Error = ();

        fn execute_admin(
            &mut self,
            command: &AdminCommand,
            _: &[QueryOption],
        ) -> Result<AdminCommand, ()> {
            Ok(command.clone())
        }
    }

    for (source, expected) in [
        ("SHOW USER", AdminCommand::ShowUsers),
        ("SHOW USERS WITH AUTH", AdminCommand::ShowUsersWithAuth),
        ("SHOW CURRENT USER", AdminCommand::ShowCurrentUser),
    ] {
        assert_eq!(
            execute_admin(&parse(source).unwrap(), &mut Backend),
            Ok(expected)
        );
    }
    for (source, expected) in [
        ("SHOW USERS WHERE suspended", AdminCommandKind::Users),
        (
            "SHOW USER WITH AUTH YIELD user, provider, auth RETURN user, provider, auth",
            AdminCommandKind::UsersWithAuth,
        ),
        (
            "SHOW CURRENT USER YIELD * RETURN user, home, tags",
            AdminCommandKind::CurrentUser,
        ),
    ] {
        assert!(
            matches!(
                execute_admin(&parse(source).unwrap(), &mut Backend),
                Ok(AdminCommand::ShowWithYield { kind, .. }) if kind == expected
            ),
            "{source}"
        );
    }
    for source in [
        "SHOW CURRENT USER WITH AUTH",
        "SHOW USERS YIELD auth",
        "SHOW USERS YIELD status",
        "SHOW USERS WITH AUTH WHERE tags IS NOT NULL",
    ] {
        assert!(parse(source).is_err(), "{source}");
    }

    let query = parse(
        "CYPHER 25 SHOW POPULATED ROLES WITH USERS AS COMMANDS YIELD role, member, command RETURN command",
    )
    .unwrap();
    assert!(matches!(
        execute_admin(&query, &mut Backend),
        Ok(AdminCommand::ShowWithYield {
            kind: AdminCommandKind::Roles,
            role_options: Some(ShowRoleOptions {
                selection: Some(ShowRoleSelection::Populated),
                details: Some(ShowRoleDetails::Users),
                as_commands: true,
            }),
            ..
        })
    ));
    assert!(parse("SHOW ALL ROLE WITH USER WHERE member IS NOT NULL").is_ok());
    assert!(parse("SHOW ROLES WITH AUTH RULE YIELD * RETURN role, authRule").is_ok());
    for source in [
        "SHOW ROLES YIELD member",
        "SHOW ROLES WITH USERS YIELD authRule",
        "SHOW ROLES WITH AUTH RULES YIELD command",
        "SHOW ROLES AS COMMANDS WHERE role = 'public'",
        "CYPHER 5 SHOW ROLES AS COMMANDS",
    ] {
        assert!(parse(source).is_err(), "{source}");
    }
}
