use cypher_rs_zk::admin::{execute_admin, AdminBackend};
use cypher_rs_zk::ast::{
    AdminCommand, AdminCommandKind, Clause, RoutineExecutableBy, ShowFunctionCategory,
};
use cypher_rs_zk::{parse, QueryOption};

#[test]
fn parses_show_routines() {
    assert!(matches!(
        parse("SHOW PROCEDURES").unwrap().clauses[0],
        Clause::AdminCommand(AdminCommand::ShowProcedures)
    ));
    assert!(matches!(
        parse("SHOW FUNCTIONS").unwrap().clauses[0],
        Clause::AdminCommand(AdminCommand::ShowFunctions)
    ));
}

#[test]
fn dispatches_routine_filters_and_checks_projection_columns() {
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

    for (source, kind, category, user) in [
        (
            "SHOW BUILT IN FUNCTION EXECUTABLE BY CURRENT USER YIELD name, isBuiltIn",
            AdminCommandKind::Functions,
            Some(ShowFunctionCategory::BuiltIn),
            Some(RoutineExecutableBy::CurrentUser),
        ),
        (
            "SHOW USER DEFINED FUNCTIONS YIELD * RETURN name, aggregating",
            AdminCommandKind::Functions,
            Some(ShowFunctionCategory::UserDefined),
            None,
        ),
        (
            "SHOW ALL FUNCTIONS",
            AdminCommandKind::Functions,
            Some(ShowFunctionCategory::All),
            None,
        ),
        (
            "SHOW PROCEDURE EXECUTABLE BY `reporting user` YIELD name, signature",
            AdminCommandKind::Procedures,
            None,
            Some(RoutineExecutableBy::User("reporting user".into())),
        ),
        (
            "SHOW PROCEDURES EXECUTABLE WHERE worksOnSystem",
            AdminCommandKind::Procedures,
            None,
            Some(RoutineExecutableBy::CurrentUser),
        ),
    ] {
        let query = parse(source).unwrap();
        assert!(
            matches!(
                execute_admin(&query, &mut Backend),
                Ok(AdminCommand::ShowWithYield {
                    kind: actual_kind,
                    function_category,
                    executable_by,
                    ..
                }) if actual_kind == kind && function_category == category && executable_by == user
            ),
            "{source}"
        );
    }

    for source in [
        "SHOW ALL PROCEDURES",
        "SHOW PROCEDURES EXECUTABLE BY $user",
        "SHOW FUNCTIONS WHERE isBuiltIn",
        "SHOW PROCEDURES WHERE signature = 'x'",
        "SHOW FUNCTIONS YIELD worksOnSystem",
    ] {
        assert!(parse(source).is_err(), "{source}");
    }
}
