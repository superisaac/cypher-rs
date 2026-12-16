use cypher_rs_zk::ast::{AdminCommand, Clause, PermissionAction};
use cypher_rs_zk::parse;

#[test]
fn parses_permission_commands() {
    assert!(
        matches!(&parse("GRANT admin TO alice").unwrap().clauses[0], Clause::AdminCommand(AdminCommand::Permission { action: PermissionAction::Grant, privilege, role }) if privilege == "admin" && role == "alice")
    );
    assert!(matches!(
        parse("DENY write TO analysts").unwrap().clauses[0],
        Clause::AdminCommand(AdminCommand::Permission {
            action: PermissionAction::Deny,
            ..
        })
    ));
    assert!(matches!(
        parse("REVOKE read TO analysts").unwrap().clauses[0],
        Clause::AdminCommand(AdminCommand::Permission {
            action: PermissionAction::Revoke,
            ..
        })
    ));
}
