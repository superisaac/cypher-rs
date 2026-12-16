use cypher_rs_zk::{analyze, parse};

#[test]
fn subquery_rejects_duplicate_output_aliases() {
    let query = parse("CALL { RETURN 1 AS value, 2 AS value } RETURN value").unwrap();
    let report = analyze(&query);
    assert!(report.has_errors());
    assert!(
        report
            .errors()
            .any(|issue| issue.code == "DUPLICATE_SUBQUERY_OUTPUT")
    );
}

#[test]
fn subquery_allows_distinct_output_aliases() {
    let query = parse("CALL { RETURN 1 AS first, 2 AS second }").unwrap();
    assert!(!analyze(&query).has_errors());
}
