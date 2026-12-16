use cypher_rs_zk::ast::Clause;
use cypher_rs_zk::cost::{CardinalityCostModel, estimate_cost};
use cypher_rs_zk::plan::Plan;
use cypher_rs_zk::{
    analyze, estimate, optimize, output_columns, parse, plan, required_input_columns,
};

#[test]
fn nested_next_union_preserves_shared_input_in_logical_plans() {
    let body =
        "RETURN 1 AS n NEXT RETURN n AS result UNION ALL RETURN n + 1 AS result NEXT RETURN result";
    for query in [
        format!("CALL {{ {body} }}"),
        format!("OPTIONAL CALL {{ {body} }}"),
        format!("CALL {{ {body} }} IN TRANSACTIONS"),
        format!("WHEN true THEN {{ {body} }} ELSE {{ RETURN 0 AS result }} NEXT RETURN result"),
    ] {
        let query = parse(&query).unwrap();
        let report = analyze(&query);
        assert!(!report.has_errors(), "{report:?}");
        let logical = optimize(plan(&query).unwrap());
        let rendered = logical.to_string();
        assert_eq!(rendered.matches("NextUnion").count(), 1);
        assert_eq!(rendered.matches("SegmentInput").count(), 2);
    }
}

#[test]
fn nested_union_keeps_local_bindings_and_projections_separate() {
    for source in [
        "CALL { MATCH (hidden) RETURN hidden AS value UNION RETURN hidden AS value }",
        "RETURN EXISTS { MATCH (hidden) RETURN hidden AS value UNION RETURN hidden AS value }",
    ] {
        let report = analyze(&parse(source).unwrap());
        assert!(
            report
                .errors()
                .any(|issue| issue.code == "unbound-variable")
        );
    }
    let query = parse(
        "RETURN COUNT { RETURN 1 AS n NEXT RETURN n AS value UNION ALL RETURN n + 1 AS value }",
    )
    .unwrap();
    assert!(!analyze(&query).has_errors());

    let query =
        parse("CALL { RETURN 1 AS first UNION ALL RETURN 2 AS second NEXT RETURN * }").unwrap();
    assert_eq!(
        plan(&query),
        Err(cypher_rs_zk::PlanError::UnionColumnNameMismatch)
    );
    assert!(parse("CALL { RETURN 1 AS n NEXT UNION RETURN n }").is_err());
}

#[test]
fn union_between_next_boundaries_shares_input_and_exports_results() {
    let query = parse(
        "UNWIND [1, 2] AS n RETURN n
         NEXT RETURN n AS result UNION ALL RETURN n + 1 AS result
         NEXT RETURN *",
    )
    .unwrap();
    let report = analyze(&query);
    assert!(!report.has_errors(), "{report:?}");
    let logical = optimize(plan(&query).unwrap());
    assert_eq!(
        output_columns(&logical),
        ["result".to_owned()].into_iter().collect()
    );
    let Plan::Project { input, .. } = &logical else {
        panic!("expected final projection")
    };
    let Plan::Next { input } = input.as_ref() else {
        panic!("expected NEXT after UNION")
    };
    let Plan::NextUnion { input, union } = input.as_ref() else {
        panic!("expected shared UNION input")
    };
    let Plan::Union {
        left,
        right,
        all: true,
    } = union.as_ref()
    else {
        panic!("expected UNION ALL")
    };
    for branch in [left, right] {
        assert!(matches!(branch.as_ref(), Plan::Project { input, .. }
            if matches!(input.as_ref(), Plan::SegmentInput { columns } if columns == &["n"])));
    }
    let model = CardinalityCostModel::default();
    assert_eq!(
        estimate(&logical, &model).cardinality,
        2.0 * estimate(input, &model).cardinality
    );
}

#[test]
fn union_branches_isolate_local_bindings_and_validate_exports() {
    let query = parse(
        "MATCH (hidden) RETURN 1 AS n
         NEXT MATCH (local) RETURN n AS result UNION ALL RETURN local AS result",
    )
    .unwrap();
    assert!(
        analyze(&query)
            .errors()
            .any(|issue| issue.message.contains("`local`"))
    );

    let query = parse("RETURN 1 AS first UNION RETURN 2 AS second NEXT RETURN *").unwrap();
    assert_eq!(
        plan(&query),
        Err(cypher_rs_zk::PlanError::UnionColumnNameMismatch)
    );
    assert!(parse("RETURN 1 UNION RETURN 2 AS result NEXT RETURN result").is_err());
}

#[test]
fn parses_next_as_a_query_control_clause() {
    let query = parse("MATCH (n) RETURN n NEXT RETURN n").unwrap();
    assert!(matches!(query.clauses[2], Clause::Next));
    assert!(!analyze(&query).has_errors());
    let logical = plan(&query).unwrap();
    assert!(estimate_cost(&logical, &CardinalityCostModel::default()) >= 0.0);
}

#[test]
fn next_consumes_the_projected_and_paginated_result() {
    let query = parse(
        "MATCH (n) RETURN DISTINCT n.name AS name ORDER BY name SKIP 1 LIMIT 2 \
         NEXT RETURN name AS result LIMIT 3",
    )
    .unwrap();
    let report = analyze(&query);
    assert!(!report.has_errors(), "{report:?}");
    let logical = optimize(plan(&query).unwrap());
    assert_eq!(
        output_columns(&logical).into_iter().collect::<Vec<_>>(),
        ["result"]
    );
    let Plan::Limit { input, .. } = logical else {
        panic!("expected final limit")
    };
    let Plan::Project { input, .. } = *input else {
        panic!("expected final projection")
    };
    let Plan::Next { input } = *input else {
        panic!("expected NEXT")
    };
    let Plan::Limit { input, .. } = *input else {
        panic!("expected preceding limit")
    };
    let Plan::Skip { input, .. } = *input else {
        panic!("expected preceding skip")
    };
    let Plan::Sort { input, .. } = *input else {
        panic!("expected preceding sort")
    };
    assert!(matches!(*input, Plan::Distinct { .. }));
}

#[test]
fn next_checks_scope_and_segment_boundaries() {
    for source in [
        "NEXT RETURN 1",
        "MATCH (n) RETURN n NEXT",
        "RETURN 1 AS value NEXT NEXT RETURN value",
        "RETURN 1 NEXT RETURN 2",
    ] {
        assert!(parse(source).is_err(), "{source}");
    }

    for source in [
        "MATCH (n) RETURN n AS exported NEXT RETURN n",
        "RETURN later AS first NEXT MATCH (later) RETURN later",
        "RETURN 'text' AS value NEXT RETURN value + 1",
    ] {
        let report = analyze(&parse(source).unwrap());
        assert!(report.has_errors(), "{source}");
    }
    let query = parse("MATCH (n) RETURN * NEXT RETURN n AS exported").unwrap();
    assert!(!analyze(&query).has_errors());
}

#[test]
fn nested_next_passes_only_projected_bindings_and_types() {
    for source in [
        "CALL { MATCH (n) RETURN n AS exported NEXT RETURN exported } RETURN 1",
        "OPTIONAL CALL { MATCH (n) RETURN n AS exported NEXT RETURN exported } RETURN 1",
        "CALL { MATCH (n) RETURN n AS exported NEXT RETURN exported } IN TRANSACTIONS RETURN 1",
        "MATCH (n) RETURN EXISTS { RETURN * NEXT RETURN n }",
        "RETURN COUNT { MATCH (n) RETURN n AS exported NEXT RETURN exported }",
    ] {
        let report = analyze(&parse(source).unwrap());
        assert!(!report.has_errors(), "{source}: {report:?}");
    }

    for source in [
        "CALL { MATCH (n) RETURN n AS exported NEXT RETURN n } RETURN 1",
        "MATCH (n) RETURN EXISTS { RETURN 1 AS exported NEXT RETURN n }",
        "RETURN COUNT { RETURN 'text' AS exported NEXT RETURN exported + 1 }",
        "CALL { CREATE (hidden) } RETURN * NEXT RETURN hidden",
    ] {
        assert!(analyze(&parse(source).unwrap()).has_errors(), "{source}");
    }
}

#[test]
fn next_separates_when_branches() {
    let query =
        cypher_rs_zk::parse("WHEN true THEN RETURN 1 NEXT WHEN false THEN RETURN 2").unwrap();
    let cypher_rs_zk::ast::Clause::When(when) = &query.clauses[0] else {
        panic!("expected WHEN")
    };
    assert_eq!(when.branches.len(), 2);
}

#[test]
fn next_can_start_a_new_conditional_after_else() {
    let query = parse(
        "WHEN true THEN RETURN 1 AS value ELSE RETURN 2 AS value \
         NEXT WHEN value = 1 THEN RETURN value",
    )
    .unwrap();
    assert!(matches!(
        query.clauses.as_slice(),
        [Clause::When(_), Clause::Next, Clause::When(_)]
    ));
    assert!(!analyze(&query).has_errors());
}

#[test]
fn conditional_next_preserves_its_input_and_exports_branch_columns() {
    let query = parse(
        "MATCH (n) RETURN n.name AS name, n.active AS active \
         NEXT WHEN active THEN RETURN name AS result \
         WHEN NOT active THEN RETURN 'inactive' AS result LIMIT 1 \
         NEXT RETURN result",
    )
    .unwrap();
    let report = analyze(&query);
    assert!(!report.has_errors(), "{report:?}");
    let logical = optimize(plan(&query).unwrap());
    assert_eq!(
        output_columns(&logical),
        ["result".to_owned()].into_iter().collect()
    );
    let Plan::Project { input, .. } = logical else {
        panic!("expected final projection")
    };
    let Plan::Next { input: conditional } = *input else {
        panic!("expected output boundary")
    };
    let Plan::Conditional {
        input, branches, ..
    } = conditional.as_ref()
    else {
        panic!("expected conditional");
    };
    assert_eq!(branches.len(), 2);
    assert!(matches!(input.as_ref(), Plan::Next { .. }));
    let demand = required_input_columns(&conditional, &output_columns(&conditional));
    assert!(demand.contains("active") && demand.contains("name"));
    let model = CardinalityCostModel::default();
    let incoming = estimate(input, &model);
    let outgoing = estimate(&conditional, &model);
    assert_eq!(incoming.cardinality, outgoing.cardinality);
    assert!(outgoing.cost >= incoming.cost);

    let invalid =
        parse("RETURN 1 AS value NEXT WHEN true THEN RETURN value AS result NEXT RETURN value")
            .unwrap();
    assert!(analyze(&invalid).has_errors());
    assert!(parse("WHEN true THEN RETURN 1 NEXT RETURN 2").is_err());
}

#[test]
fn next_is_reserved_but_escaped_names_work() {
    assert!(parse("RETURN NEXT").is_err());
    assert!(parse("RETURN `NEXT`").is_ok());
}

#[test]
fn next_inside_braced_conditional_branches_preserves_outer_scope() {
    let query = parse(
        "RETURN 10 AS original NEXT
         WHEN original > 0 THEN {
             RETURN original + 1 AS adjusted NEXT RETURN adjusted + original AS result
         } ELSE {
             RETURN 0 AS adjusted NEXT RETURN adjusted AS result
         }
         NEXT RETURN result",
    )
    .unwrap();
    let report = analyze(&query);
    assert!(!report.has_errors(), "{report:?}");
    let logical = optimize(plan(&query).unwrap());
    assert_eq!(
        output_columns(&logical),
        ["result".to_owned()].into_iter().collect()
    );
    let Plan::Project { input, .. } = logical else {
        panic!("expected the final projection");
    };
    let Plan::Next { input } = *input else {
        panic!("expected the boundary after WHEN");
    };
    let Plan::Conditional {
        branches,
        else_branch,
        ..
    } = *input
    else {
        panic!("expected WHEN");
    };
    for branch in [branches[0].1.as_ref(), else_branch.as_deref().unwrap()] {
        assert!(
            matches!(branch, Plan::Project { input, .. } if matches!(input.as_ref(), Plan::Next { .. }))
        );
    }

    let invalid =
        parse("WHEN true THEN { MATCH (local) RETURN 1 AS adjusted NEXT RETURN local }").unwrap();
    assert!(
        analyze(&invalid)
            .errors()
            .any(|issue| issue.code == "unbound-variable")
    );
    assert!(parse("WHEN true THEN { RETURN 1 AS adjusted NEXT }").is_err());
}
