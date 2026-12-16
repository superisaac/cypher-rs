use std::collections::{BTreeMap, HashMap, HashSet};
use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use cypher_rs_zk::execution::{
    execute, BatchTransaction, ExecutionContext, ExecutionError, QueryBackend, TransactionBackend,
    TransactionFailure, TransactionOutput, TransactionStatus,
};
use cypher_rs_zk::{analyze, optimize, output_columns, parse, plan, Expr, Literal, Plan};

#[derive(Debug, Clone, PartialEq, Eq)]
enum Value {
    Int(i64),
    Null,
    Status(TransactionStatus),
}

type Row = BTreeMap<String, Value>;
type Error = &'static str;
type Rows = Result<Vec<Row>, ExecutionError<Error>>;

#[derive(Default)]
struct Store {
    next_id: usize,
    begin_attempts: usize,
    begin_times: Vec<Instant>,
    begin_failures: HashMap<usize, Error>,
    commits: Vec<Vec<i64>>,
    rollbacks: Vec<Vec<i64>>,
    attempts: Vec<i64>,
    failures: HashMap<i64, Vec<Error>>,
    commit_failure: Option<Error>,
    rollback_failure: Option<Error>,
    rollback_failures_by_row: HashMap<i64, Error>,
    rollback_failure_after_retry_worker_exits: bool,
    retry_worker_exited: bool,
    active: usize,
    peak: usize,
    worker_peak: usize,
    worker_creations: usize,
    fail_worker_creation: Option<usize>,
    cancel_on_worker_creation: Option<usize>,
    cancel_on_row: Option<i64>,
    panic_on_row: Option<i64>,
    overlap: Option<(i64, i64)>,
    wait_for: HashMap<i64, i64>,
    arrived: HashSet<i64>,
    release_on_failed_status: Option<i64>,
    insert_calls: usize,
    replace_calls: usize,
}

#[derive(Default)]
struct Backend {
    store: Arc<(Mutex<Store>, Condvar)>,
    parameters: HashMap<String, Literal>,
    explicit: bool,
    scope: Row,
    pending: Vec<i64>,
    open: bool,
    infer_by_default: bool,
    inferred: usize,
    worker_limit: Option<NonZeroUsize>,
    cancellation: Option<Arc<AtomicBool>>,
    direct_insert: bool,
    direct_replace: bool,
}

impl Drop for Backend {
    fn drop(&mut self) {
        let (store, changed) = &*self.store;
        let mut store = store.lock().unwrap();
        if self.open {
            store.active -= 1;
        }
        if store.rollback_failure_after_retry_worker_exits
            && self.scope.get("n") == Some(&Value::Int(1))
        {
            store.retry_worker_exited = true;
            changed.notify_all();
        }
    }
}

fn value(expr: &Expr, row: &Row) -> Value {
    match expr {
        Expr::Literal(Literal::Int(value)) => Value::Int(*value),
        Expr::Variable(name) => row[name].clone(),
        _ => panic!("unexpected expression {expr:?}"),
    }
}

impl QueryBackend for Backend {
    type Row = Row;
    type Error = Error;

    fn empty_row(&mut self) -> Row {
        Row::new()
    }

    fn execute_operator(&mut self, plan: &Plan, context: &ExecutionContext<'_, Row>) -> Rows {
        match plan {
            Plan::Empty => Ok(vec![self.scope.clone()]),
            Plan::Unwind {
                input,
                expression: Expr::List(items),
                alias,
            } => {
                let mut rows = Vec::new();
                for outer in context.execute(input, self)? {
                    for item in items {
                        let mut row = outer.clone();
                        row.insert(alias.clone(), value(item, &outer));
                        rows.push(row);
                    }
                }
                Ok(rows)
            }
            Plan::SubqueryScope { input, .. } => context.execute(input, self),
            Plan::Union {
                left,
                right,
                all: true,
            } => {
                let mut rows = context.execute(left, self)?;
                rows.extend(context.execute(right, self)?);
                Ok(rows)
            }
            Plan::Project {
                input,
                include_existing,
                exprs,
            } => {
                let mut rows = Vec::new();
                for outer in context.execute(input, self)? {
                    let mut row = if *include_existing {
                        outer.clone()
                    } else {
                        Row::new()
                    };
                    for item in exprs {
                        let name = match (&item.alias, &item.expr) {
                            (Some(name), _) | (None, Expr::Variable(name)) => name,
                            _ => panic!("expected named projection"),
                        };
                        row.insert(name.clone(), value(&item.expr, &outer));
                    }
                    rows.push(row);
                }
                Ok(rows)
            }
            Plan::Create { input, .. } => {
                let rows = context.execute(input, self)?;
                for row in &rows {
                    if let Some(Value::Int(n)) = row.get("n") {
                        self.pending.push(*n);
                    }
                }
                Ok(rows)
            }
            _ => panic!("unexpected plan {plan:?}"),
        }
    }

    fn execute_insert(
        &mut self,
        input: &Plan,
        patterns: &[cypher_rs_zk::Pattern],
        context: &ExecutionContext<'_, Row>,
    ) -> Rows {
        if self.direct_insert {
            self.store.0.lock().unwrap().insert_calls += 1;
        }
        self.execute_operator(
            &Plan::Create {
                input: Box::new(input.clone()),
                unique: false,
                patterns: patterns.to_vec(),
            },
            context,
        )
    }

    fn execute_replace(
        &mut self,
        input: &Plan,
        patterns: &[cypher_rs_zk::Pattern],
        context: &ExecutionContext<'_, Row>,
    ) -> Rows {
        if self.direct_replace {
            self.store.0.lock().unwrap().replace_calls += 1;
        }
        self.execute_operator(
            &Plan::Create {
                input: Box::new(input.clone()),
                unique: false,
                patterns: patterns.to_vec(),
            },
            context,
        )
    }

    fn execute_transaction_subquery(
        &mut self,
        plan: &Plan,
        context: &ExecutionContext<'_, Row>,
    ) -> Rows {
        context.execute_transactions(plan, self)
    }
}

impl TransactionBackend for Backend {
    type Batch = Self;

    fn is_implicit_transaction(&self) -> bool {
        !self.explicit
    }

    fn outer_transaction_has_writes(&self) -> bool {
        !self.pending.is_empty()
    }

    fn batch_worker(&mut self) -> Result<Self, Error> {
        let store = Arc::clone(&self.store);
        {
            let mut state = store.0.lock().unwrap();
            state.worker_creations += 1;
            if state.cancel_on_worker_creation == Some(state.worker_creations) {
                self.cancellation
                    .as_ref()
                    .unwrap()
                    .store(true, Ordering::Release);
                state.arrived.insert(0);
                store.1.notify_all();
            }
            if state.fail_worker_creation == Some(state.worker_creations) {
                // Release the peer transaction when the replacement worker fails.
                state.arrived.insert(0);
                store.1.notify_all();
                return Err("worker creation failed");
            }
            state.worker_peak = state.worker_peak.max(Arc::strong_count(&store) - 1);
        }
        let mut worker = Self::default();
        worker.store = store;
        worker.cancellation = self.cancellation.clone();
        worker.direct_insert = self.direct_insert;
        worker.direct_replace = self.direct_replace;
        Ok(worker)
    }

    fn transaction_worker_limit(&self) -> Option<NonZeroUsize> {
        self.worker_limit
    }

    fn transaction_cancellation(&self) -> Option<Arc<AtomicBool>> {
        self.cancellation.clone()
    }

    fn transaction_option(&mut self, expression: &Expr) -> Result<Literal, Error> {
        let Expr::Param(name) = expression else {
            panic!("expected parameter")
        };
        self.parameters
            .get(name)
            .cloned()
            .ok_or("missing parameter")
    }

    fn infer_disjoint_by_default(&self) -> bool {
        self.infer_by_default
    }

    fn infer_disjoint_expressions(&mut self, _subquery: &Plan) -> Result<Vec<Expr>, Error> {
        self.inferred += 1;
        Ok(vec![Expr::Variable("n".into())])
    }

    fn disjoint_keys(&mut self, row: &Row, expressions: &[Expr]) -> Result<Vec<Vec<u8>>, Error> {
        Ok(expressions
            .iter()
            .map(|expression| {
                let Value::Int(n) = value(expression, row) else {
                    unreachable!()
                };
                n.to_le_bytes().to_vec()
            })
            .collect())
    }

    fn transaction_output(
        &mut self,
        outer: &Row,
        output: TransactionOutput<'_, Row>,
        status: Option<(&str, &TransactionStatus)>,
    ) -> Result<Row, Error> {
        let mut row = outer.clone();
        match output {
            TransactionOutput::Unit => {}
            TransactionOutput::Returned(inner) => row.extend(inner.clone()),
            TransactionOutput::Missing(plan) => {
                row.extend(
                    output_columns(plan)
                        .into_iter()
                        .map(|name| (name, Value::Null)),
                );
            }
        }
        if let Some((name, status)) = status {
            if status.error_message.as_deref() == Some("bad row") {
                let (store, changed) = &*self.store;
                let mut store = store.lock().unwrap();
                if let Some(signal) = store.release_on_failed_status.take() {
                    store.arrived.insert(signal);
                    changed.notify_all();
                }
            }
            row.insert(name.to_owned(), Value::Status(status.clone()));
        }
        Ok(row)
    }
}

impl BatchTransaction for Backend {
    type Row = Row;
    type Error = Error;

    fn begin(&mut self) -> Result<String, Error> {
        assert!(!self.open);
        let mut store = self.store.0.lock().unwrap();
        store.begin_attempts += 1;
        store.begin_times.push(Instant::now());
        let attempt = store.begin_attempts;
        if let Some(error) = store.begin_failures.remove(&attempt) {
            return Err(error);
        }
        self.open = true;
        store.next_id += 1;
        store.active += 1;
        store.peak = store.peak.max(store.active);
        Ok(store.next_id.to_string())
    }

    fn execute_row(&mut self, plan: &Plan, context: &ExecutionContext<'_, Row>, row: &Row) -> Rows {
        assert!(self.open);
        let Value::Int(n) = row["n"] else {
            unreachable!()
        };
        self.scope = row.clone();
        let (store, changed) = &*self.store;
        let mut state = store.lock().unwrap();
        state.attempts.push(n);
        // Coordinate concurrent batches without relying on their startup order.
        state.arrived.insert(n);
        changed.notify_all();
        let peer = match state.overlap {
            Some((first, second)) if n == first => Some(second),
            Some((first, second)) if n == second => Some(first),
            _ => state.wait_for.get(&n).copied(),
        };
        if let Some(peer) = peer {
            let (guard, _) = changed
                .wait_timeout_while(state, Duration::from_secs(3), |store| {
                    !store.arrived.contains(&peer)
                })
                .unwrap();
            state = guard;
            if !state.arrived.contains(&peer) {
                return Err("concurrency was not reached".into());
            }
        }
        if let Some(failures) = state.failures.get_mut(&n) {
            if let Some(error) = failures.pop() {
                return Err(error.into());
            }
        }
        let panic_on_row = state.panic_on_row == Some(n);
        let cancel_on_row = state.cancel_on_row == Some(n);
        drop(state);
        assert!(!panic_on_row, "batch operator panicked");
        let result = context.execute(plan, self);
        if cancel_on_row {
            self.cancellation
                .as_ref()
                .unwrap()
                .store(true, Ordering::Release);
        }
        result
    }

    fn commit(&mut self) -> Result<(), Error> {
        let mut state = self.store.0.lock().unwrap();
        if let Some(error) = state.commit_failure.take() {
            return Err(error);
        }
        state.commits.push(std::mem::take(&mut self.pending));
        state.active -= 1;
        self.open = false;
        Ok(())
    }

    fn rollback(&mut self) -> Result<(), Error> {
        let (store, changed) = &*self.store;
        let mut state = store.lock().unwrap();
        state.rollbacks.push(std::mem::take(&mut self.pending));
        state.active -= 1;
        self.open = false;
        if state.rollback_failure_after_retry_worker_exits
            && self.scope.get("n") == Some(&Value::Int(2))
        {
            let (state, _) = changed
                .wait_timeout_while(state, Duration::from_secs(3), |state| {
                    !state.retry_worker_exited
                })
                .unwrap();
            return Err(if state.retry_worker_exited {
                "rollback failed"
            } else {
                "retry worker did not exit"
            });
        }
        let failure = match self.scope.get("n") {
            Some(Value::Int(n)) => state.rollback_failures_by_row.remove(n),
            _ => None,
        };
        failure
            .or_else(|| state.rollback_failure.take())
            .map_or(Ok(()), Err)
    }

    fn classify(&self, error: &Error) -> TransactionFailure {
        match *error {
            "transient" => TransactionFailure::Transient,
            "bad row" | "begin failed" => TransactionFailure::Recoverable,
            _ => TransactionFailure::Fatal,
        }
    }
}

fn run(source: &str, backend: &mut Backend) -> Rows {
    let query = parse(source).unwrap();
    let report = analyze(&query);
    assert!(!report.has_errors(), "{report:?}");
    execute(&optimize(plan(&query).unwrap()), backend)
}

#[test]
fn ordinary_backends_reject_transaction_plans_at_the_public_execution_entrypoint() {
    struct PlainBackend;
    impl QueryBackend for PlainBackend {
        type Row = Row;
        type Error = Error;

        fn empty_row(&mut self) -> Row {
            Row::new()
        }

        fn execute_operator(&mut self, plan: &Plan, context: &ExecutionContext<'_, Row>) -> Rows {
            match plan {
                Plan::Empty => Ok(vec![Row::new()]),
                Plan::Project { input, .. } => context.execute(input, self),
                _ => panic!("unexpected ordinary plan {plan:?}"),
            }
        }
    }

    let query = parse("CALL () { CREATE (n:Item) } IN TRANSACTIONS").unwrap();
    let logical = optimize(plan(&query).unwrap());
    assert_eq!(
        execute(&logical, &mut PlainBackend),
        Err(ExecutionError::InvalidTransactionOption(
            "backend must implement execute_transaction_subquery for IN TRANSACTIONS".into(),
        )),
    );
}

#[test]
fn ordinary_backends_reject_replace_without_a_storage_override() {
    struct PlainBackend;
    impl QueryBackend for PlainBackend {
        type Row = Row;
        type Error = Error;

        fn empty_row(&mut self) -> Row {
            Row::new()
        }

        fn execute_operator(&mut self, plan: &Plan, context: &ExecutionContext<'_, Row>) -> Rows {
            match plan {
                Plan::Empty => Ok(vec![Row::new()]),
                Plan::Project { input, .. } => context.execute(input, self),
                _ => panic!("unexpected ordinary plan {plan:?}"),
            }
        }
    }

    let query = parse("REPLACE (n:Item) RETURN n").unwrap();
    let logical = optimize(plan(&query).unwrap());
    assert_eq!(
        execute(&logical, &mut PlainBackend),
        Err(ExecutionError::InvalidTransactionOption(
            "backend must implement execute_replace for REPLACE".into(),
        )),
    );
}

#[test]
fn replace_uses_its_dedicated_backend_override_inside_transactions() {
    let mut backend = Backend::default();
    backend.direct_replace = true;
    let rows = run(
        "UNWIND [1, 2] AS n CALL (n) { REPLACE (created:Item) }
         IN TRANSACTIONS OF 1 ROW RETURN *",
        &mut backend,
    )
    .unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(backend.store.0.lock().unwrap().replace_calls, 2);
    assert_eq!(backend.store.0.lock().unwrap().insert_calls, 0);
}

fn status(row: &Row) -> &TransactionStatus {
    let Value::Status(status) = &row["status"] else {
        unreachable!()
    };
    status
}

const RETURNING: &str =
    "UNWIND [1, 2, 3, 4, 5] AS n CALL (n) { CREATE (:Item) RETURN n AS result }";

#[test]
fn failed_batch_rolls_back_and_continue_null_fills_every_row_in_it() {
    let mut backend = Backend::default();
    backend
        .store
        .0
        .lock()
        .unwrap()
        .failures
        .insert(4, vec!["bad row"]);
    let rows = run(
        "UNWIND [1, 2, 3, 4, 5] AS n
         CALL (n) { CREATE (:Item) RETURN n AS result, 42 AS marker }
         IN TRANSACTIONS OF 2 ROWS ON ERROR CONTINUE REPORT STATUS AS status RETURN *",
        &mut backend,
    )
    .unwrap();
    assert_eq!(
        rows.iter()
            .map(|row| row["result"].clone())
            .collect::<Vec<_>>(),
        [
            Value::Int(1),
            Value::Int(2),
            Value::Null,
            Value::Null,
            Value::Int(5)
        ]
    );
    assert_eq!(
        rows.iter()
            .map(|row| row["marker"].clone())
            .collect::<Vec<_>>(),
        [
            Value::Int(42),
            Value::Int(42),
            Value::Null,
            Value::Null,
            Value::Int(42)
        ],
    );
    assert_eq!(
        rows.iter().map(|row| row["n"].clone()).collect::<Vec<_>>(),
        [1, 2, 3, 4, 5].map(Value::Int),
    );
    assert!(status(&rows[0]).committed);
    assert!(status(&rows[2]).started);
    assert!(!status(&rows[2]).committed);
    assert_eq!(status(&rows[2]), status(&rows[3]));
    assert_eq!(status(&rows[2]).error_message.as_deref(), Some("bad row"));
    let store = backend.store.0.lock().unwrap();
    assert_eq!(store.commits, [vec![1, 2], vec![5]]);
    assert_eq!(store.rollbacks, [vec![3]]);
}

#[test]
fn break_preserves_unit_rows_and_marks_skipped_batches() {
    let mut backend = Backend::default();
    backend
        .store
        .0
        .lock()
        .unwrap()
        .failures
        .insert(2, vec!["bad row"]);
    let rows = run(
        "UNWIND [1, 2, 3] AS n CALL (n) { CREATE (:Item) } IN TRANSACTIONS OF 1 ROW
         ON ERROR BREAK REPORT STATUS AS status RETURN *",
        &mut backend,
    )
    .unwrap();
    assert_eq!(rows.len(), 3);
    assert!(status(&rows[0]).committed);
    assert!(status(&rows[1]).started);
    assert!(!status(&rows[2]).started);
    assert_eq!(status(&rows[2]).transaction_id, None);
    assert_eq!(backend.store.0.lock().unwrap().attempts, [1, 2]);
}

#[test]
fn fail_keeps_previous_commits_and_fatal_errors_override_continue() {
    for (error, suffix) in [("bad row", ""), ("fatal", " ON ERROR CONTINUE")] {
        let mut backend = Backend::default();
        backend
            .store
            .0
            .lock()
            .unwrap()
            .failures
            .insert(2, vec![error]);
        assert_eq!(
            run(
                &format!("{RETURNING} IN TRANSACTIONS OF 1 ROW{suffix} RETURN *"),
                &mut backend
            ),
            Err(ExecutionError::Backend(error)),
        );
        let store = backend.store.0.lock().unwrap();
        assert_eq!(store.attempts, [1, 2]);
        assert_eq!(store.commits, [vec![1]]);
    }
}

#[test]
fn rollback_failure_preserves_the_original_error_and_stops_retries() {
    let mut backend = Backend::default();
    {
        let mut store = backend.store.0.lock().unwrap();
        store.failures.insert(2, vec!["transient"]);
        store.rollback_failure = Some("rollback failed");
    }
    assert_eq!(
        run(
            &format!(
                "{RETURNING} IN TRANSACTIONS OF 1 ROW
                      ON ERROR RETRY FOR 30 SECONDS THEN CONTINUE RETURN *"
            ),
            &mut backend,
        ),
        Err(ExecutionError::Rollback {
            transaction_id: "2".into(),
            cause: Box::new(ExecutionError::Backend("transient")),
            rollback_error: "rollback failed",
        }),
    );
    let store = backend.store.0.lock().unwrap();
    assert_eq!(store.attempts, [1, 2]);
    assert_eq!(store.commits, [vec![1]]);
    assert_eq!(store.rollbacks.len(), 1);
}

#[test]
fn transient_commit_failure_retries_the_whole_batch_with_a_fresh_transaction() {
    let mut backend = Backend::default();
    backend.parameters.insert("batch".into(), Literal::Int(10));
    backend
        .parameters
        .insert("seconds".into(), Literal::Float(0.0));
    backend.store.0.lock().unwrap().commit_failure = Some("transient");
    let rows = run(
        &format!(
            "{RETURNING} IN TRANSACTIONS OF $batch ROWS ON ERROR RETRY FOR $seconds SECOND
                  THEN CONTINUE REPORT STATUS AS status RETURN *"
        ),
        &mut backend,
    )
    .unwrap();
    assert_eq!(rows.len(), 5);
    assert_eq!(status(&rows[0]).transaction_id.as_deref(), Some("2"));
    let store = backend.store.0.lock().unwrap();
    assert_eq!(store.attempts, [1, 2, 3, 4, 5, 1, 2, 3, 4, 5]);
    assert_eq!(store.rollbacks, [vec![1, 2, 3, 4, 5]]);
    assert_eq!(store.commits, store.rollbacks);
}

#[test]
fn report_status_keeps_the_last_open_transaction_if_begin_fails_on_retry() {
    for first_begin_fails in [false, true] {
        let mut backend = Backend::default();
        {
            let mut store = backend.store.0.lock().unwrap();
            store.begin_failures.insert(2, "begin failed");
            if first_begin_fails {
                store.begin_failures.insert(1, "transient");
            } else {
                store.failures.insert(1, vec!["transient"]);
            }
        }
        let rows = run(
            "UNWIND [1] AS n CALL (n) { CREATE (:Item) } IN TRANSACTIONS
             ON ERROR RETRY FOR 0 SECONDS THEN CONTINUE REPORT STATUS AS status RETURN *",
            &mut backend,
        )
        .unwrap();
        assert_eq!(rows.len(), 1);
        let status = status(&rows[0]);
        assert_eq!(status.started, !first_begin_fails);
        assert_eq!(
            status.transaction_id.as_deref(),
            (!first_begin_fails).then_some("1")
        );
        assert!(!status.committed);
        assert_eq!(status.error_message.as_deref(), Some("begin failed"));
        let store = backend.store.0.lock().unwrap();
        assert_eq!(store.begin_attempts, 2);
        assert_eq!(store.rollbacks.len(), usize::from(!first_begin_fails));
        assert_eq!(store.active, 0);
    }
}

#[test]
fn zero_retry_window_retries_once_then_applies_the_fallback() {
    let mut backend = Backend::default();
    backend
        .store
        .0
        .lock()
        .unwrap()
        .failures
        .insert(1, vec!["transient"; 3]);
    let rows = run(
        &format!(
            "{RETURNING} IN TRANSACTIONS OF 2 ROWS ON ERROR RETRY FOR 0 SECONDS
                   THEN BREAK REPORT STATUS AS status RETURN *"
        ),
        &mut backend,
    )
    .unwrap();
    assert_eq!(rows.len(), 5);
    assert!(status(&rows[0]).started);
    assert!(!status(&rows[2]).started);
    let store = backend.store.0.lock().unwrap();
    assert_eq!(store.attempts, [1, 1]);
    assert!(store.begin_times[1].duration_since(store.begin_times[0]) >= Duration::from_millis(10));
}

#[test]
fn concurrent_batches_respect_disjoint_keys_and_the_parameterized_limit() {
    for policy in [
        "DISJOINT BY (n)",
        "DISJOINT BY AUTO",
        "",
        "DISJOINT BY NONE",
    ] {
        let unrestricted = policy.ends_with("NONE");
        let mut backend = Backend::default();
        backend.infer_by_default = true;
        backend.parameters.insert("workers".into(), Literal::Int(2));
        backend.store.0.lock().unwrap().overlap = Some((1, 2));
        let inputs = if unrestricted {
            [1, 2, 1, 3]
        } else {
            [1, 1, 2, 3]
        };
        let rows = run(
            &format!(
                "UNWIND {inputs:?} AS n CALL (n) {{ CREATE (:Item) }}
                     IN $workers CONCURRENT TRANSACTIONS OF 1 ROW {policy} RETURN *"
            ),
            &mut backend,
        )
        .unwrap();
        assert_eq!(
            rows.iter().map(|row| row["n"].clone()).collect::<Vec<_>>(),
            inputs.map(Value::Int)
        );
        let store = backend.store.0.lock().unwrap();
        assert_eq!(store.peak, 2);
        if !unrestricted {
            let second = store.attempts.iter().rposition(|&n| n == 1).unwrap();
            let peer = store.attempts.iter().position(|&n| n == 2).unwrap();
            assert!(peer < second);
        }
        assert_eq!(
            backend.inferred,
            usize::from(policy.ends_with("AUTO") || policy.is_empty())
        );
    }
}

#[test]
fn resolves_cpu_relative_concurrency_parameters() {
    let processors = std::thread::available_parallelism().map_or(1, |count| count.get());
    let one_worker = -(processors as i64).max(1);
    let two_workers = if processors > 2 {
        2 - processors as i64
    } else {
        0
    };
    for (parameter, expected_peak) in [
        (i64::MIN, 1),
        (one_worker, 1),
        (0, processors.min(2)),
        (two_workers, processors.min(2)),
    ] {
        let mut backend = Backend::default();
        backend
            .parameters
            .insert("workers".into(), Literal::Int(parameter));
        if expected_peak == 2 {
            backend.store.0.lock().unwrap().overlap = Some((1, 2));
        }
        let rows = run(
            "UNWIND [1, 2] AS n CALL (n) { CREATE (:Item) }
             IN $workers CONCURRENT TRANSACTIONS OF 1 ROW RETURN *",
            &mut backend,
        )
        .unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(backend.store.0.lock().unwrap().peak, expected_peak);
    }
}

#[test]
fn validates_parameters_and_outer_transaction_before_starting_batches() {
    let mut backend = Backend::default();
    for parameter in [
        Literal::Int(0),
        Literal::Int(-2),
        Literal::Float(1.0),
        Literal::Null,
    ] {
        backend.parameters.insert("batch".into(), parameter);
        assert!(matches!(
            run(
                &format!("{RETURNING} IN TRANSACTIONS OF $batch ROWS RETURN *"),
                &mut backend
            ),
            Err(ExecutionError::InvalidTransactionOption(_)),
        ));
    }
    for parameter in [Literal::Float(1.0), Literal::Null] {
        backend.parameters.insert("workers".into(), parameter);
        assert!(matches!(
            run(
                &format!("{RETURNING} IN $workers CONCURRENT TRANSACTIONS RETURN *"),
                &mut backend
            ),
            Err(ExecutionError::InvalidTransactionOption(_)),
        ));
    }
    backend.explicit = true;
    assert_eq!(
        run(
            &format!("{RETURNING} IN TRANSACTIONS RETURN *"),
            &mut backend
        ),
        Err(ExecutionError::ExplicitTransaction)
    );
    assert_eq!(backend.store.0.lock().unwrap().next_id, 0);
}

#[test]
fn runs_inside_a_next_union_branch_and_preserves_correlated_scope() {
    let mut backend = Backend::default();
    let rows = run(
        "CYPHER 25 UNWIND [1, 2] AS n RETURN n NEXT
         CALL (n) { RETURN n AS projected NEXT RETURN projected AS value }
         IN TRANSACTIONS OF 2 ROWS RETURN value AS result
         UNION ALL RETURN n AS result",
        &mut backend,
    );
    assert_eq!(
        rows.unwrap()
            .into_iter()
            .map(|row| row["result"].clone())
            .collect::<Vec<_>>(),
        [Value::Int(1), Value::Int(2), Value::Int(1), Value::Int(2)],
    );
}

#[test]
fn rejects_batches_after_upstream_writes_in_the_outer_transaction() {
    for mode in ["TRANSACTIONS", "2 CONCURRENT TRANSACTIONS"] {
        let mut backend = Backend::default();
        assert_eq!(
            run(
                &format!(
                    "UNWIND [1, 2] AS n CREATE (:Outer)
                     CALL (n) {{ CREATE (:Inner) }} IN {mode} OF 1 ROW
                     ON ERROR CONTINUE RETURN *"
                ),
                &mut backend,
            ),
            Err(ExecutionError::OuterTransactionHasWrites),
        );
        assert_eq!(backend.pending, [1, 2]);
        let store = backend.store.0.lock().unwrap();
        assert_eq!(store.next_id, 0);
        assert!(store.commits.is_empty());
    }
}

#[test]
fn previous_inner_commits_allow_a_later_transaction_subquery() {
    let mut backend = Backend::default();
    let rows = run(
        "UNWIND [1] AS n
         CALL (n) { CREATE (:First) } IN TRANSACTIONS
         CALL (n) { CREATE (:Second) } IN TRANSACTIONS RETURN *",
        &mut backend,
    )
    .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(backend.store.0.lock().unwrap().commits, [vec![1], vec![1]]);
}

#[test]
fn empty_input_opens_no_transactions() {
    let mut backend = Backend::default();
    backend.pending.push(1);
    let rows = run(
        "UNWIND [] AS n CALL (n) { CREATE (:Item) } IN TRANSACTIONS RETURN *",
        &mut backend,
    )
    .unwrap();
    assert!(rows.is_empty());
    assert_eq!(backend.store.0.lock().unwrap().next_id, 0);
}

#[test]
fn nested_transaction_call_rolls_back_the_parent_batch() {
    let mut backend = Backend::default();
    assert_eq!(
        run(
            "UNWIND [1] AS n CALL (n) {
                 CREATE (:Item)
                 CALL (n) { CREATE (:Nested) } IN TRANSACTIONS
             } IN TRANSACTIONS ON ERROR CONTINUE RETURN *",
            &mut backend,
        ),
        Err(ExecutionError::NestedTransaction),
    );
    let store = backend.store.0.lock().unwrap();
    assert_eq!(store.rollbacks.len(), 1);
    assert_eq!(store.next_id, 1);
    assert!(store.commits.is_empty());
}

#[test]
fn concurrent_scheduler_refills_slots_while_an_earlier_batch_is_running() {
    let mut backend = Backend::default();
    backend.store.0.lock().unwrap().wait_for = HashMap::from([(1, 3), (2, 1)]);
    let rows = run(
        "UNWIND [1, 2, 3, 1] AS n CALL (n) { CREATE (:Item) }
         IN 2 CONCURRENT TRANSACTIONS OF 1 ROW DISJOINT BY (n) RETURN *",
        &mut backend,
    )
    .unwrap();
    assert_eq!(
        rows.iter().map(|row| row["n"].clone()).collect::<Vec<_>>(),
        [1, 2, 3, 1].map(Value::Int)
    );
    let store = backend.store.0.lock().unwrap();
    assert_eq!(store.peak, 2);
    assert_eq!(store.active, 0);
    assert_eq!(store.commits[0], [2]);
}

#[test]
fn concurrent_backoff_frees_a_slot_while_reserving_disjoint_keys() {
    for (concurrency, worker_limit) in [(2, 3), (2, 2), (4, 2)] {
        let mut backend = Backend::default();
        backend.worker_limit = NonZeroUsize::new(worker_limit);
        {
            let mut store = backend.store.0.lock().unwrap();
            store.overlap = Some((2, 3));
            store.failures.insert(1, vec!["transient"; 5]);
        }
        let rows = run(
            &format!(
                "UNWIND [1, 2, 1, 3] AS n CALL (n) {{ CREATE (:Item) }}
                 IN {concurrency} CONCURRENT TRANSACTIONS OF 1 ROW DISJOINT BY (n)
                 ON ERROR RETRY FOR 3 SECONDS THEN CONTINUE REPORT STATUS AS status RETURN *"
            ),
            &mut backend,
        )
        .unwrap();
        assert!(rows.iter().all(|row| status(row).committed));
        let transaction_id = |index| {
            status(&rows[index])
                .transaction_id
                .as_ref()
                .unwrap()
                .parse::<usize>()
                .unwrap()
        };
        assert_eq!(transaction_id(3) < transaction_id(0), worker_limit == 3);
        assert!(transaction_id(0) < transaction_id(2));
        let store = backend.store.0.lock().unwrap();
        assert_eq!(store.rollbacks.len(), 5);
        assert_eq!(store.peak, 2);
        assert_eq!(store.worker_peak, worker_limit);
        assert_eq!(store.active, 0);
    }
}

#[test]
fn concurrent_failure_drains_running_batches_and_does_not_start_queued_work() {
    for (error, policy) in [
        ("bad row", "BREAK REPORT STATUS AS status"),
        ("fatal", "FAIL"),
    ] {
        let mut backend = Backend::default();
        {
            let mut store = backend.store.0.lock().unwrap();
            store.overlap = Some((1, 2));
            store.failures.insert(2, vec![error]);
        }
        let rows = run(
            &format!(
                "UNWIND [1, 2, 2, 2] AS n CALL (n) {{ CREATE (:Item) }}
                      IN 2 CONCURRENT TRANSACTIONS OF 1 ROW DISJOINT BY (n)
                      ON ERROR {policy} RETURN *"
            ),
            &mut backend,
        );
        if error == "bad row" {
            let rows = rows.unwrap();
            assert!(status(&rows[0]).committed);
            assert!(status(&rows[1]).started);
            assert!(!status(&rows[1]).committed);
            assert!(!status(&rows[2]).started);
            assert!(!status(&rows[3]).started);
        } else {
            assert_eq!(rows, Err(ExecutionError::Backend(error)));
        }
        let store = backend.store.0.lock().unwrap();
        assert_eq!(store.active, 0);
        assert_eq!(store.commits, [vec![1]]);
        assert_eq!(store.attempts.len(), 2);
    }
}

#[test]
fn concurrent_break_cancels_peer_retries_and_preserves_the_failed_attempt_status() {
    let mut backend = Backend::default();
    {
        let mut store = backend.store.0.lock().unwrap();
        store.wait_for = HashMap::from([(1, 0), (2, 1)]);
        store.release_on_failed_status = Some(0);
        store.failures.insert(1, vec!["transient"]);
        store.failures.insert(2, vec!["bad row"]);
    }
    let rows = run(
        "UNWIND [1, 2, 2] AS n CALL (n) { CREATE (:Item) }
         IN 2 CONCURRENT TRANSACTIONS OF 1 ROW DISJOINT BY (n)
         ON ERROR RETRY FOR 60 SECONDS THEN BREAK REPORT STATUS AS status RETURN *",
        &mut backend,
    )
    .unwrap();
    assert!(status(&rows[0]).started);
    assert!(!status(&rows[0]).committed);
    assert!(status(&rows[0]).transaction_id.is_some());
    assert_eq!(status(&rows[0]).error_message.as_deref(), Some("transient"));
    assert_eq!(status(&rows[1]).error_message.as_deref(), Some("bad row"));
    assert!(!status(&rows[2]).started);
    let store = backend.store.0.lock().unwrap();
    assert_eq!(store.next_id, 2);
    assert_eq!(store.active, 0);
    assert_eq!(store.rollbacks.len(), 2);
    assert!(store.commits.is_empty());
}

#[test]
fn worker_creation_failure_releases_a_parked_retry() {
    let mut backend = Backend::default();
    {
        let mut store = backend.store.0.lock().unwrap();
        store.failures.insert(1, vec!["transient"]);
        store.wait_for = HashMap::from([(1, 2), (2, 0)]);
        store.fail_worker_creation = Some(3);
    }
    assert_eq!(
        run(
            "UNWIND [1, 2, 3] AS n CALL (n) { CREATE (:Item) }
             IN 2 CONCURRENT TRANSACTIONS OF 1 ROW
             ON ERROR RETRY FOR 30 SECONDS THEN CONTINUE RETURN *",
            &mut backend,
        ),
        Err(ExecutionError::Backend("worker creation failed")),
    );
    let store = backend.store.0.lock().unwrap();
    assert_eq!(store.begin_attempts, 2);
    assert_eq!(store.rollbacks.len(), 1);
    assert_eq!(store.commits, [vec![2]]);
    assert_eq!(store.active, 0);
    assert_eq!(Arc::strong_count(&backend.store), 1);
}

#[test]
fn cancellation_releases_a_parked_retry_and_rolls_back_the_running_batch() {
    let mut backend = Backend::default();
    backend.cancellation = Some(Arc::new(AtomicBool::new(false)));
    {
        let mut store = backend.store.0.lock().unwrap();
        store.failures.insert(1, vec!["transient"]);
        store.wait_for = HashMap::from([(1, 2), (2, 0)]);
        store.cancel_on_worker_creation = Some(3);
    }
    assert_eq!(
        run(
            "UNWIND [1, 2, 3] AS n CALL (n) { CREATE (:Item) }
             IN 2 CONCURRENT TRANSACTIONS OF 1 ROW
             ON ERROR RETRY FOR 30 SECONDS THEN CONTINUE RETURN *",
            &mut backend,
        ),
        Err(ExecutionError::TransactionCancelled),
    );
    let store = backend.store.0.lock().unwrap();
    assert_eq!(store.begin_attempts, 2);
    assert_eq!(store.rollbacks.len(), 2);
    assert!(store.commits.is_empty());
    assert_eq!(store.active, 0);
    assert_eq!(Arc::strong_count(&backend.store), 1);
}

#[test]
fn concurrent_shutdown_reports_every_failed_rollback() {
    let mut backend = Backend::default();
    {
        let mut store = backend.store.0.lock().unwrap();
        store.overlap = Some((1, 2));
        store.failures.insert(1, vec!["first row failed"]);
        store.failures.insert(2, vec!["second row failed"]);
        store.rollback_failures_by_row =
            HashMap::from([(1, "first rollback failed"), (2, "second rollback failed")]);
    }
    let error = run(
        "UNWIND [1, 2] AS n CALL (n) { CREATE (:Item) }
         IN 2 CONCURRENT TRANSACTIONS OF 1 ROW RETURN *",
        &mut backend,
    )
    .unwrap_err();
    let ExecutionError::MultipleRollbackFailures { first, additional } = error else {
        panic!("expected both rollback failures, got {error:?}");
    };
    let mut causes = HashMap::new();
    let mut ids = HashSet::new();
    for failure in std::iter::once(*first).chain(additional) {
        let ExecutionError::Rollback {
            transaction_id,
            cause,
            rollback_error,
        } = failure
        else {
            panic!("expected a rollback failure, got {failure:?}");
        };
        ids.insert(transaction_id);
        causes.insert(rollback_error, *cause);
    }
    assert_eq!(ids, HashSet::from(["1".into(), "2".into()]));
    assert_eq!(
        causes,
        HashMap::from([
            (
                "first rollback failed",
                ExecutionError::Backend("first row failed")
            ),
            (
                "second rollback failed",
                ExecutionError::Backend("second row failed")
            ),
        ])
    );
}

#[test]
fn shutdown_reports_a_rollback_failure_after_releasing_parked_retries() {
    for (cancel, row_fails) in [(true, false), (true, true), (false, true)] {
        let mut backend = Backend::default();
        backend.cancellation = cancel.then(|| Arc::new(AtomicBool::new(false)));
        {
            let mut store = backend.store.0.lock().unwrap();
            store.failures.insert(1, vec!["transient"]);
            store.wait_for = HashMap::from([(1, 2), (2, 0)]);
            if cancel {
                store.cancel_on_worker_creation = Some(3);
            } else {
                store.fail_worker_creation = Some(3);
            }
            if row_fails {
                store.failures.insert(2, vec!["bad row"]);
            }
            store.rollback_failure_after_retry_worker_exits = true;
        }
        let error = run(
            "UNWIND [1, 2, 3] AS n CALL (n) { CREATE (:Item) }
             IN 2 CONCURRENT TRANSACTIONS OF 1 ROW ON ERROR RETRY THEN CONTINUE RETURN *",
            &mut backend,
        )
        .unwrap_err();
        let error = if row_fails {
            let ExecutionError::BatchFailureWithRollbackFailures { cause, rollback } = error else {
                panic!("expected both shutdown and rollback errors, got {error:?}");
            };
            let expected = if cancel {
                ExecutionError::TransactionCancelled
            } else {
                ExecutionError::Backend("worker creation failed")
            };
            assert_eq!(*cause, expected);
            *rollback
        } else {
            error
        };
        let ExecutionError::Rollback {
            transaction_id,
            cause,
            rollback_error,
        } = error
        else {
            panic!("expected rollback failure, got {error:?}");
        };
        assert!(["1", "2"].contains(&transaction_id.as_str()));
        let expected = if row_fails {
            ExecutionError::Backend("bad row")
        } else {
            ExecutionError::TransactionCancelled
        };
        assert_eq!(*cause, expected);
        assert_eq!(rollback_error, "rollback failed");
        let store = backend.store.0.lock().unwrap();
        assert_eq!(store.begin_attempts, 2);
        assert_eq!(store.rollbacks.len(), 2);
        assert!(store.commits.is_empty());
        assert_eq!(store.active, 0);
    }
}

#[test]
fn cancellation_preserves_earlier_commits_and_stops_before_the_next_row() {
    let mut backend = Backend::default();
    backend.cancellation = Some(Arc::new(AtomicBool::new(false)));
    backend.store.0.lock().unwrap().cancel_on_row = Some(3);
    assert_eq!(
        run(
            &format!("{RETURNING} IN TRANSACTIONS OF 2 ROWS ON ERROR CONTINUE RETURN *"),
            &mut backend,
        ),
        Err(ExecutionError::TransactionCancelled),
    );
    let store = backend.store.0.lock().unwrap();
    assert_eq!(store.attempts, [1, 2, 3]);
    assert_eq!(store.commits, [vec![1, 2]]);
    assert_eq!(store.rollbacks, [vec![3]]);
    assert_eq!(store.active, 0);
}

#[test]
fn serial_worker_panic_releases_its_transaction_and_returns_an_error() {
    let mut backend = Backend::default();
    backend.store.0.lock().unwrap().panic_on_row = Some(1);
    assert_eq!(
        run(
            "UNWIND [1, 2] AS n CALL (n) { CREATE (:Item) }
             IN TRANSACTIONS OF 1 ROW ON ERROR CONTINUE RETURN *",
            &mut backend,
        ),
        Err(ExecutionError::BatchWorker("worker panicked".into())),
    );
    let store = backend.store.0.lock().unwrap();
    assert_eq!(store.attempts, [1]);
    assert_eq!(store.active, 0);
    assert_eq!(Arc::strong_count(&backend.store), 1);
}

#[test]
fn failed_wildcard_batch_null_fills_local_output_and_preserves_imports() {
    let mut backend = Backend::default();
    backend
        .store
        .0
        .lock()
        .unwrap()
        .failures
        .insert(2, vec!["bad row"]);
    let rows = run(
        "UNWIND [1, 2] AS n CALL (n) { WITH n, 10 AS marker RETURN *, 42 AS marker }
         IN TRANSACTIONS OF 1 ROW ON ERROR CONTINUE RETURN *",
        &mut backend,
    )
    .unwrap();
    assert_eq!(
        rows,
        [
            Row::from([
                ("n".into(), Value::Int(1)),
                ("marker".into(), Value::Int(42))
            ]),
            Row::from([("n".into(), Value::Int(2)), ("marker".into(), Value::Null)]),
        ]
    );
}

#[test]
fn insert_uses_the_backend_override_in_normal_and_transaction_execution() {
    let mut backend = Backend::default();
    backend.direct_insert = true;
    let rows = run("INSERT (n:Item) RETURN 1 AS value", &mut backend).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(backend.store.0.lock().unwrap().insert_calls, 1);

    let mut backend = Backend::default();
    backend.direct_insert = true;
    let rows = run(
        "UNWIND [1, 2] AS n CALL (n) { INSERT (created:Item) } IN TRANSACTIONS RETURN *",
        &mut backend,
    )
    .unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(backend.store.0.lock().unwrap().insert_calls, 2);
}

#[test]
fn insert_reuses_the_create_operator_inside_transaction_batches() {
    let mut backend = Backend::default();
    let rows = run(
        "UNWIND [1, 2, 3] AS n CALL (n) { INSERT (:Item {value: n}) }
         IN TRANSACTIONS OF 2 ROWS RETURN *",
        &mut backend,
    )
    .unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(
        backend.store.0.lock().unwrap().commits,
        [vec![1, 2], vec![3]]
    );
}
