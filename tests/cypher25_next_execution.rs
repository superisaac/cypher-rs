use std::collections::BTreeMap;

use cypher_rs_zk::execution::{execute, ExecutionContext, ExecutionError, QueryBackend};
use cypher_rs_zk::{
    analyze, optimize, parse, plan, BinOp, Expr, FunctionArguments, Literal, Plan, SubqueryImports,
};

type Row = BTreeMap<String, i64>;
type Rows = Result<Vec<Row>, ExecutionError<&'static str>>;

#[derive(Default)]
struct Backend {
    writes: Vec<i64>,
    bindings: Row,
    fail_update: bool,
}

impl QueryBackend for Backend {
    type Row = Row;
    type Error = &'static str;

    fn empty_row(&mut self) -> Row {
        Row::new()
    }

    fn execute_operator(&mut self, plan: &Plan, context: &ExecutionContext<'_, Row>) -> Rows {
        match plan {
            Plan::Empty => Ok(vec![self.bindings.clone()]),
            Plan::Unwind {
                input,
                expression: Expr::List(items),
                alias,
            } => {
                let mut result = Vec::new();
                for row in context.execute(input, self)? {
                    for item in items {
                        let mut expanded = row.clone();
                        expanded.insert(alias.clone(), eval(item, &row));
                        result.push(expanded);
                    }
                }
                Ok(result)
            }
            Plan::Create { input, .. } => {
                let rows = context.execute(input, self)?;
                if self.fail_update {
                    return Err(ExecutionError::Backend("update failed"));
                }
                self.writes
                    .extend(rows.iter().map(|row| *row.get("n").unwrap_or(&0)));
                Ok(rows)
            }
            Plan::Project {
                input,
                include_existing,
                exprs,
            } => {
                let rows = context.execute(input, self)?;
                if let [expr] = exprs.as_slice() {
                    if matches!(&expr.expr, Expr::FunctionCall {
                        name, arguments: FunctionArguments::Wildcard, ..
                    } if name == "count")
                    {
                        return Ok(vec![Row::from([(
                            expr.alias.clone().unwrap(),
                            rows.len() as i64,
                        )])]);
                    }
                }
                Ok(rows
                    .into_iter()
                    .map(|row| {
                        let mut scope = self.bindings.clone();
                        scope.extend(row.clone());
                        let mut result = if *include_existing { row } else { Row::new() };
                        for expr in exprs {
                            let column = match (&expr.alias, &expr.expr) {
                                (Some(alias), _) | (None, Expr::Variable(alias)) => alias,
                                _ => panic!("expected a named output column"),
                            };
                            result.insert(column.clone(), eval(&expr.expr, &scope));
                        }
                        result
                    })
                    .collect())
            }
            Plan::Union { left, right, all } => {
                let mut rows = context.execute(left, self)?;
                rows.extend(context.execute(right, self)?);
                if !all {
                    rows.sort();
                    rows.dedup();
                }
                Ok(rows)
            }
            Plan::Subquery { input, subquery } => {
                let mut result = Vec::new();
                for row in context.execute(input, self)? {
                    let upstream = std::mem::replace(&mut self.bindings, row.clone());
                    let rows = context.execute(subquery, self);
                    self.bindings = upstream;
                    for output in rows? {
                        let mut combined = row.clone();
                        combined.extend(output);
                        result.push(combined);
                    }
                }
                Ok(result)
            }
            Plan::SubqueryScope { input, imports } => {
                let mut scope = self.bindings.clone();
                if let SubqueryImports::Named(names) = imports {
                    scope.retain(|name, _| names.contains(name));
                }
                let outer = std::mem::replace(&mut self.bindings, scope);
                let rows = context.execute(input, self);
                self.bindings = outer;
                rows
            }
            Plan::Conditional {
                input,
                branches,
                else_branch,
            } => {
                let mut result = Vec::new();
                for row in context.execute(input, self)? {
                    let selected = branches
                        .iter()
                        .find(|(pred, _)| eval(pred, &row) != 0)
                        .map(|(_, branch)| branch.as_ref())
                        .or(else_branch.as_deref());
                    if let Some(branch) = selected {
                        let outer = std::mem::replace(&mut self.bindings, row);
                        let rows = context.execute(branch, self);
                        self.bindings = outer;
                        result.extend(rows?);
                    }
                }
                Ok(result)
            }
            _ => panic!("unexpected operator: {plan}"),
        }
    }
}

fn eval(expr: &Expr, row: &Row) -> i64 {
    match expr {
        Expr::Literal(Literal::Int(value)) => *value,
        Expr::Literal(Literal::Bool(value)) => i64::from(*value),
        Expr::Variable(name) => row[name],
        Expr::Binary {
            op: BinOp::Add,
            lhs,
            rhs,
        } => eval(lhs, row) + eval(rhs, row),
        Expr::Binary {
            op: BinOp::Eq,
            lhs,
            rhs,
        } => i64::from(eval(lhs, row) == eval(rhs, row)),
        _ => panic!("unexpected expression: {expr:?}"),
    }
}

fn run(query: &str, backend: &mut Backend) -> Rows {
    let query = parse(query).unwrap();
    let report = analyze(&query);
    assert!(!report.has_errors(), "{report:?}");
    execute(&optimize(plan(&query).unwrap()), backend)
}

fn values(rows: Rows, column: &str) -> Vec<i64> {
    let mut values: Vec<_> = rows.unwrap().into_iter().map(|row| row[column]).collect();
    values.sort_unstable();
    values
}

#[test]
fn union_segments_receive_the_entire_table_after_one_upstream_execution() {
    let mut backend = Backend::default();
    let rows = run(
        "UNWIND [1, 2] AS n CREATE (:Probe) RETURN n
         NEXT RETURN count(*) AS value UNION ALL RETURN n AS value
         NEXT RETURN value",
        &mut backend,
    );
    assert_eq!(values(rows, "value"), [1, 2, 2]);
    assert_eq!(backend.writes, [1, 2]);
}

#[test]
fn empty_results_and_unit_segments_have_different_cardinalities() {
    let mut backend = Backend::default();
    assert!(
        run("UNWIND [] AS x RETURN x NEXT RETURN 1 AS n", &mut backend)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        values(
            run(
                "UNWIND [] AS x RETURN x NEXT RETURN count(*) AS n",
                &mut backend
            ),
            "n"
        ),
        [0]
    );
    for source in [
        "FINISH NEXT RETURN 1 AS n",
        "CREATE (:Probe) NEXT RETURN 1 AS n",
        "UNWIND [] AS x CREATE (:Probe) FINISH NEXT RETURN 1 AS n",
        "FINISH UNION ALL FINISH NEXT RETURN 1 AS n",
        "FINISH NEXT RETURN 1 AS n UNION RETURN 1 AS n",
    ] {
        assert_eq!(values(run(source, &mut backend), "n"), [1], "{source}");
    }
    assert!(run("RETURN 2 AS n NEXT CREATE (:Probe)", &mut backend)
        .unwrap()
        .is_empty());
    assert!(run("CREATE (:Probe) FINISH", &mut backend)
        .unwrap()
        .is_empty());
    assert_eq!(backend.writes, [0, 2, 0]);
}

#[test]
fn nested_union_inputs_do_not_escape_their_branches() {
    let rows = run(
        "UNWIND [1, 2] AS n RETURN n NEXT
         {
             RETURN n + 10 AS inner_value
             NEXT RETURN inner_value AS value UNION ALL RETURN inner_value + 10 AS value
         }
         UNION ALL RETURN n AS value
         NEXT RETURN value",
        &mut Backend::default(),
    );
    assert_eq!(values(rows, "value"), [1, 2, 11, 12, 21, 22]);
}

#[test]
fn conditional_segments_apply_the_selected_branch_to_each_row() {
    let rows = run(
        "UNWIND [1, 2] AS n RETURN n NEXT
         WHEN n = 1 THEN { RETURN n + 10 AS inner_value NEXT RETURN inner_value + n AS value }
         ELSE RETURN n AS value
         NEXT RETURN value",
        &mut Backend::default(),
    );
    assert_eq!(values(rows, "value"), [2, 12]);
    for source in [
        "WHEN true THEN FINISH ELSE RETURN 1 AS n NEXT RETURN n",
        "WHEN true THEN RETURN 1 AS n ELSE FINISH NEXT RETURN n",
    ] {
        assert!(matches!(
            plan(&parse(source).unwrap()),
            Err(cypher_rs_zk::PlanError::ConditionalColumnCountMismatch { .. })
        ));
    }
}

#[test]
fn a_failed_unit_segment_never_runs_the_following_updates() {
    let mut backend = Backend {
        fail_update: true,
        ..Backend::default()
    };
    assert_eq!(
        run(
            "CREATE (:Probe) NEXT CREATE (:Other) RETURN 1 AS n",
            &mut backend
        ),
        Err(ExecutionError::Backend("update failed")),
    );
    assert!(backend.writes.is_empty());
}

#[test]
fn segment_input_requires_a_materialized_table() {
    assert_eq!(
        execute(
            &Plan::SegmentInput { columns: vec![] },
            &mut Backend::default()
        ),
        Err(ExecutionError::MissingSegmentInput),
    );
}

#[test]
fn call_runs_each_next_chain_with_its_own_imported_row() {
    for scope in ["n", "*"] {
        let rows = run(
            &format!(
                "CYPHER 25 UNWIND [1, 2] AS n
                 CALL ({scope}) {{
                     RETURN n + 10 AS local
                     NEXT RETURN local + n AS value UNION ALL RETURN local AS value
                     NEXT RETURN value
                 }}
                 RETURN value"
            ),
            &mut Backend::default(),
        );
        assert_eq!(values(rows, "value"), [11, 12, 12, 14]);
    }
    let query = parse("RETURN 1 AS n NEXT CALL () { RETURN n AS value } RETURN 1").unwrap();
    assert!(analyze(&query).has_errors());

    assert!(parse("CALL () { RETURN 1 AS n } NEXT RETURN 2 AS value").is_err());
    assert!(parse("CYPHER 25 CALL { RETURN 1 AS n NEXT RETURN n }").is_err());
    assert!(parse("CYPHER 25 OPTIONAL CALL { RETURN 1 AS n NEXT RETURN n }").is_err());
    assert!(parse("CYPHER 25 CALL () { RETURN 1 AS n NEXT RETURN n }").is_ok());
    assert!(parse("RETURN 1 AS n NEXT MATCH (node)").is_err());
}
