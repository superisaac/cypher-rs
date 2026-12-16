use cypher_rs_zk::admin::{AdminBackend, AdminExecutionError, execute_admin};
use cypher_rs_zk::{AdminCommand, Clause, Expr, Literal, QueryOption, analyze, parse, plan};

#[test]
fn parses_terminate_transactions() {
    let query = parse("TERMINATE TRANSACTIONS").unwrap();
    assert!(matches!(
        query.clauses[0],
        Clause::AdminCommand(AdminCommand::TerminateTransactions)
    ));
    assert!(plan(&query).is_err());
}

#[test]
fn sends_explicit_and_parameterized_transaction_ids_to_the_backend() {
    struct Backend;
    impl AdminBackend for Backend {
        type Output = Vec<Expr>;
        type Error = &'static str;

        fn execute_admin(
            &mut self,
            command: &AdminCommand,
            _: &[QueryOption],
        ) -> Result<Self::Output, Self::Error> {
            match command {
                AdminCommand::TerminateTransactionsById { targets } => Ok(targets.clone()),
                _ => panic!("unexpected command"),
            }
        }
    }

    let query = parse("TERMINATE TRANSACTION 'neo4j-transaction-1', $transactions").unwrap();
    assert!(plan(&query).is_err());
    assert_eq!(
        execute_admin(&query, &mut Backend).unwrap(),
        [
            Expr::Literal(Literal::String("neo4j-transaction-1".into())),
            Expr::Param("transactions".into()),
        ],
    );
    for (source, code) in [
        ("TERMINATE TRANSACTIONS", "MISSING_TRANSACTION_TARGET"),
        (
            "TERMINATE TRANSACTIONS ['neo4j-transaction-1', 42]",
            "type-mismatch",
        ),
    ] {
        let query = parse(source).unwrap();
        assert!(matches!(
            execute_admin(&query, &mut Backend),
            Err(AdminExecutionError::SemanticErrors(issues)) if issues.iter().any(|issue| issue.code == code)
        ));
    }
    assert!(
        !analyze(&parse("TERMINATE TRANSACTIONS ['neo4j-transaction-1']").unwrap()).has_errors()
    );
}
