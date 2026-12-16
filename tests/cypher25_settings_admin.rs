use cypher_rs_zk::admin::{AdminBackend, AdminExecutionError, execute_admin};
use cypher_rs_zk::ast::{AdminCommand, AdminCommandKind, Clause};
use cypher_rs_zk::{CypherType, Expr, Literal, QueryOption, parse};

#[test]
fn parses_show_settings() {
    assert!(matches!(
        parse("SHOW SETTINGS").unwrap().clauses[0],
        Clause::AdminCommand(AdminCommand::ShowSettings)
    ));
}

#[test]
fn dispatches_settings_selectors_and_validates_columns_and_types() {
    struct Backend;
    impl AdminBackend for Backend {
        type Output = AdminCommand;
        type Error = ();

        fn parameter_type(&self, name: &str) -> Option<CypherType> {
            match name {
                "names" => Some(CypherType::List(Box::new(CypherType::String))),
                "number" => Some(CypherType::Integer),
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

    let setting = |name: &str| Expr::Literal(Literal::String(name.into()));
    for (source, expected) in [
        (
            "SHOW SETTINGS 'a', 'b' YIELD name, validValues",
            vec![setting("a"), setting("b")],
        ),
        (
            "SHOW SETTING ['a'] YIELD * RETURN name, startupValue",
            vec![Expr::List(vec![setting("a")])],
        ),
        (
            "SHOW SETTINGS $names YIELD name AS setting ORDER BY setting RETURN setting",
            vec![Expr::Param("names".into())],
        ),
    ] {
        let query = parse(source).unwrap();
        assert!(
            matches!(
                execute_admin(&query, &mut Backend),
                Ok(AdminCommand::ShowWithYield {
                    kind: AdminCommandKind::Settings,
                    setting_targets,
                    ..
                }) if setting_targets == expected
            ),
            "{source}"
        );
    }

    for source in [
        "SHOW SETTINGS 1",
        "SHOW SETTINGS ['a', 1]",
        "SHOW SETTINGS $number",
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
    assert!(parse("SHOW SETTINGS WHERE isDynamic").is_ok());
    for source in [
        "SHOW SETTINGS WHERE startupValue IS NOT NULL",
        "SHOW SETTINGS YIELD missing",
        "SHOW SETTINGS 'a', $b",
        "SHOW SETTINGS $a, $b",
    ] {
        assert!(parse(source).is_err(), "{source}");
    }
}
