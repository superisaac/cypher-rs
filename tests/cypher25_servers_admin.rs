use cypher_rs_zk::ast::{AdminCommand, Clause};
use cypher_rs_zk::parse;

#[test]
fn parses_show_servers() {
    assert!(matches!(
        parse("SHOW SERVERS").unwrap().clauses[0],
        Clause::AdminCommand(AdminCommand::ShowServers)
    ));
}
