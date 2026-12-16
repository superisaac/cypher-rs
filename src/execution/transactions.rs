use std::collections::{HashSet, VecDeque};
use std::fmt::Display;
use std::num::NonZeroUsize;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use super::{ExecutionContext, ExecutionError, QueryBackend};
use crate::{
    Expr, Literal, Plan, TransactionDisjoint, TransactionErrorMode, TransactionRetryFallback,
};

/// Storage operations needed by the transaction batching executor.
///
/// Implement [`QueryBackend::execute_transaction_subquery`] by delegating to
/// [`ExecutionContext::execute_transactions`] to enable batching on the normal
/// execution path.
pub trait TransactionBackend: QueryBackend {
    type Batch: BatchTransaction<Row = Self::Row, Error = Self::Error> + Send;

    /// Whether the outer transaction was opened implicitly for this query.
    fn is_implicit_transaction(&self) -> bool;

    /// Whether the outer transaction contains uncommitted writes. The executor
    /// checks this after evaluating the input and before launching any batch.
    /// Commits from previous inner transactions belong to those transactions.
    fn outer_transaction_has_writes(&self) -> bool;

    /// Create an independent batch worker without opening its transaction.
    fn batch_worker(&mut self) -> Result<Self::Batch, Self::Error>;

    /// Optional per-call limit on live workers, including those waiting to retry.
    /// A smaller limit also lowers the number of transactions that can run at once.
    fn transaction_worker_limit(&self) -> Option<NonZeroUsize> {
        None
    }

    /// Optional query-scoped flag that the caller can set to cancel batching.
    /// Backend operations already in progress return before the worker can
    /// observe cancellation. A backend can also observe this flag itself.
    fn transaction_cancellation(&self) -> Option<Arc<AtomicBool>> {
        None
    }

    /// Evaluate an option in the outer query's parameter context.
    fn transaction_option(&mut self, expression: &Expr) -> Result<Literal, Self::Error>;

    /// Resolve automatic lock expressions using the backend's schema and indexes.
    fn infer_disjoint_expressions(&mut self, _subquery: &Plan) -> Result<Vec<Expr>, Self::Error> {
        Ok(Vec::new())
    }

    /// Default lock strategy when a concurrent call omits DISJOINT BY.
    fn infer_disjoint_by_default(&self) -> bool {
        false
    }

    /// Evaluate lock expressions in the outer row. Return canonical resource
    /// keys so equal lock values (including across expressions) compare equal.
    fn disjoint_keys(
        &mut self,
        row: &Self::Row,
        expressions: &[Expr],
    ) -> Result<Vec<Vec<u8>>, Self::Error>;

    /// Merge an outer row with the inner result or null output columns and,
    /// when requested, add the Cypher REPORT STATUS map under the given alias.
    fn transaction_output(
        &mut self,
        outer: &Self::Row,
        output: TransactionOutput<'_, Self::Row>,
        status: Option<(&str, &TransactionStatus)>,
    ) -> Result<Self::Row, Self::Error>;
}

/// Storage transaction used for one batch at a time. Retries use a fresh
/// transaction on the same worker. A worker must release open transactions
/// on drop, including if an operator panics.
pub trait BatchTransaction {
    type Row;
    type Error;

    /// Open a transaction and return its ID. A failed begin leaves no transaction open.
    fn begin(&mut self) -> Result<String, Self::Error>;

    /// Execute the subquery once, with this input row as its correlated scope.
    /// Use the supplied context to execute the plan inside this transaction.
    fn execute_row(
        &mut self,
        subquery: &Plan,
        context: &ExecutionContext<'_, Self::Row>,
        row: &Self::Row,
    ) -> Result<Vec<Self::Row>, ExecutionError<Self::Error>>;

    /// Commit the batch. A failed commit must allow rollback or cleanup.
    /// Classify an indeterminate commit outcome as fatal to prevent duplicate writes.
    fn commit(&mut self) -> Result<(), Self::Error>;

    fn rollback(&mut self) -> Result<(), Self::Error>;

    fn classify(&self, error: &Self::Error) -> TransactionFailure;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransactionFailure {
    /// The batch can be ignored by CONTINUE or BREAK.
    Recoverable,
    /// The batch can also be retried.
    Transient,
    /// The outer query must fail.
    Fatal,
}

pub enum TransactionOutput<'a, R> {
    Unit,
    Returned(&'a R),
    /// The backend can use the inner plan's output schema to fill null columns.
    Missing(&'a Plan),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransactionStatus {
    /// Whether any attempt opened an inner transaction.
    pub started: bool,
    pub committed: bool,
    /// ID of the most recent inner transaction that opened successfully.
    pub transaction_id: Option<String>,
    /// Error from the final attempt, including a failure to open a transaction.
    pub error_message: Option<String>,
}

struct Settings {
    batch_size: usize,
    concurrency: usize,
    worker_limit: usize,
    retry: Option<Duration>,
    returns_rows: bool,
    fallback: TransactionRetryFallback,
}

type Rows<R, E> = Result<Vec<R>, ExecutionError<E>>;

impl<R: Clone + Send + Sync> ExecutionContext<'_, R> {
    /// Execute the transaction operator using the backend's storage hooks.
    /// Serial batches observe earlier commits. Concurrent batches in flight
    /// may finish their current transaction after dispatch stops. Waiting
    /// retries wake up and the executor drains the workers before returning.
    pub fn execute_transactions<B>(&self, plan: &Plan, backend: &mut B) -> Rows<R, B::Error>
    where
        B: TransactionBackend<Row = R> + ?Sized,
        B::Error: Display + Send,
    {
        let Plan::SubqueryInTransactions {
            input,
            subquery,
            returns_rows,
            concurrent,
            batch_size,
            batch_size_parameter,
            concurrency,
            concurrency_parameter,
            on_error,
            status_variable,
            disjoint,
        } = plan
        else {
            return Err(invalid("expected a transaction subquery plan"));
        };
        if self.in_transaction_batch {
            return Err(ExecutionError::NestedTransaction);
        }
        if !backend.is_implicit_transaction() {
            return Err(ExecutionError::ExplicitTransaction);
        }
        let stop = BatchStop {
            cancellation: backend.transaction_cancellation(),
            ..BatchStop::default()
        };
        stop.check_cancellation()?;

        let concurrency = if *concurrent {
            resolve_concurrency(backend, *concurrency, concurrency_parameter.as_deref())?
        } else {
            if disjoint.is_some() || concurrency.is_some() || concurrency_parameter.is_some() {
                return Err(invalid(
                    "concurrency and DISJOINT BY require CONCURRENT TRANSACTIONS",
                ));
            }
            1
        };
        let (retry, fallback) = error_policy(backend, on_error.as_ref())?;
        if status_variable.is_some() && fallback == TransactionRetryFallback::Fail {
            return Err(invalid("REPORT STATUS requires CONTINUE or BREAK"));
        }
        let worker_limit = backend
            .transaction_worker_limit()
            .map_or(usize::MAX, NonZeroUsize::get);
        let settings = Settings {
            batch_size: positive_integer(
                backend,
                *batch_size,
                batch_size_parameter.as_deref(),
                "batch size",
            )?
            .unwrap_or(1000),
            concurrency: concurrency.min(worker_limit),
            worker_limit,
            retry,
            returns_rows: *returns_rows,
            fallback,
        };
        let infer = matches!(disjoint, Some(TransactionDisjoint::Auto))
            || (*concurrent && disjoint.is_none() && backend.infer_disjoint_by_default());
        let inferred = if infer {
            backend.infer_disjoint_expressions(subquery)?
        } else {
            Vec::new()
        };
        let expressions = match disjoint {
            Some(TransactionDisjoint::Expressions(expressions)) => expressions,
            _ => &inferred,
        };
        stop.check_cancellation()?;
        let rows = self.execute(input, backend)?;
        stop.check_cancellation()?;
        if !rows.is_empty() && backend.outer_transaction_has_writes() {
            return Err(ExecutionError::OuterTransactionHasWrites);
        }
        let batches = rows
            .chunks(settings.batch_size)
            .map(|rows| {
                stop.check_cancellation()?;
                let mut keys = HashSet::new();
                if settings.concurrency > 1 && !expressions.is_empty() {
                    for row in rows {
                        stop.check_cancellation()?;
                        keys.extend(backend.disjoint_keys(row, expressions)?);
                    }
                }
                Ok(Batch { rows, keys })
            })
            .collect::<Result<Vec<_>, ExecutionError<B::Error>>>()?;
        let shape = OutputShape {
            subquery,
            returns_rows: *returns_rows,
            status_variable: status_variable.as_deref(),
        };
        run_batches(backend, &batches, &shape, &settings, &stop)
    }
}

fn invalid<E>(message: &str) -> ExecutionError<E> {
    ExecutionError::InvalidTransactionOption(message.to_owned())
}

fn option_value<B: TransactionBackend + ?Sized>(
    backend: &mut B,
    expression: &Expr,
) -> Result<Literal, ExecutionError<B::Error>> {
    match expression {
        Expr::Literal(value) => Ok(value.clone()),
        _ => Ok(backend.transaction_option(expression)?),
    }
}

fn positive_integer<B: TransactionBackend + ?Sized>(
    backend: &mut B,
    literal: Option<u64>,
    parameter: Option<&str>,
    name: &str,
) -> Result<Option<usize>, ExecutionError<B::Error>> {
    let value = match parameter {
        Some(parameter) => match option_value(backend, &Expr::Param(parameter.to_owned()))? {
            Literal::Int(value) => u64::try_from(value).ok(),
            _ => None,
        },
        None if literal.is_none() => return Ok(None),
        None => literal,
    };
    value
        .and_then(|value| usize::try_from(value).ok())
        .filter(|value| *value > 0)
        .map(Some)
        .ok_or_else(|| invalid(&format!("{name} must be a positive integer")))
}

fn resolve_concurrency<B: TransactionBackend + ?Sized>(
    backend: &mut B,
    literal: Option<u64>,
    parameter: Option<&str>,
) -> Result<usize, ExecutionError<B::Error>> {
    let offset = if let Some(name) = parameter {
        match option_value(backend, &Expr::Param(name.to_owned()))? {
            Literal::Int(value) if value > 0 => {
                return usize::try_from(value).map_err(|_| invalid("concurrency is out of range"));
            }
            Literal::Int(value) => value.unsigned_abs(),
            _ => return Err(invalid("concurrency must be an integer")),
        }
    } else if let Some(value) = literal {
        return usize::try_from(value)
            .ok()
            .filter(|value| *value > 0)
            .ok_or_else(|| invalid("literal concurrency must be a positive integer"));
    } else {
        0
    };
    let processors = thread::available_parallelism().map_or(1, |count| count.get());
    Ok(processors
        .saturating_sub(usize::try_from(offset).unwrap_or(usize::MAX))
        .max(1))
}

fn error_policy<B: TransactionBackend + ?Sized>(
    backend: &mut B,
    policy: Option<&TransactionErrorMode>,
) -> Result<(Option<Duration>, TransactionRetryFallback), ExecutionError<B::Error>> {
    use TransactionRetryFallback as Fallback;

    Ok(match policy {
        Some(TransactionErrorMode::Continue) => (None, Fallback::Continue),
        Some(TransactionErrorMode::Break) => (None, Fallback::Break),
        Some(TransactionErrorMode::Retry { seconds, fallback }) => {
            let seconds = match seconds {
                Some(expression) => match option_value(backend, expression)? {
                    Literal::Int(value) => value as f64,
                    Literal::Float(value) => value,
                    _ => return Err(invalid("retry duration must be numeric")),
                },
                None => 30.0,
            };
            let duration = Duration::try_from_secs_f64(seconds)
                .map_err(|_| invalid("retry duration must be finite and non-negative"))?;
            (Some(duration), *fallback)
        }
        _ => (None, Fallback::Fail),
    })
}

struct Batch<'a, R> {
    rows: &'a [R],
    keys: HashSet<Vec<u8>>,
}

struct Outcome<R> {
    outputs: Option<Vec<Vec<R>>>,
    status: TransactionStatus,
}

impl<R> Outcome<R> {
    fn should_break(&self, settings: &Settings) -> bool {
        self.outputs.is_none() && settings.fallback == TransactionRetryFallback::Break
    }

    fn skipped() -> Self {
        Self {
            outputs: None,
            status: TransactionStatus {
                started: false,
                committed: false,
                transaction_id: None,
                error_message: None,
            },
        }
    }
}

type BatchResult<R, E> = Result<Outcome<R>, ExecutionError<E>>;

enum BatchEvent<R, E> {
    Finished(usize, BatchResult<R, E>),
    Retry(Instant, mpsc::SyncSender<()>),
}

#[derive(Default)]
struct BatchStop {
    stopped: Mutex<bool>,
    changed: Condvar,
    cancellation: Option<Arc<AtomicBool>>,
}

impl BatchStop {
    const CANCELLATION_POLL_INTERVAL: Duration = Duration::from_millis(10);

    fn check_cancellation<E>(&self) -> Result<(), ExecutionError<E>> {
        if self
            .cancellation
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::Acquire))
        {
            return Err(ExecutionError::TransactionCancelled);
        }
        Ok(())
    }

    fn wait_timeout(&self, timeout: Option<Duration>) -> Option<Duration> {
        if self.cancellation.is_some() {
            Some(
                timeout
                    .unwrap_or(Self::CANCELLATION_POLL_INTERVAL)
                    .min(Self::CANCELLATION_POLL_INTERVAL),
            )
        } else {
            timeout
        }
    }

    fn stop(&self) {
        *self.stopped.lock().unwrap() = true;
        self.changed.notify_all();
    }

    fn is_stopped(&self) -> bool {
        *self.stopped.lock().unwrap()
    }

    fn stop_with_error<R, E>(
        &self,
        events: &mpsc::Receiver<BatchEvent<R, E>>,
        buffered: &mut VecDeque<BatchEvent<R, E>>,
        error: ExecutionError<E>,
    ) -> ExecutionError<E> {
        // Worker failures use the same lock when publishing their result.
        let mut stopped = self.stopped.lock().unwrap();
        *stopped = true;
        buffered.extend(events.try_iter());
        let worker_error = buffered.iter_mut().find_map(|event| match event {
            BatchEvent::Finished(_, outcome) if outcome.is_err() => {
                std::mem::replace(outcome, Ok(Outcome::skipped())).err()
            }
            _ => None,
        });
        self.changed.notify_all();
        worker_error.unwrap_or(error)
    }

    fn wait_to_retry(&self, delay: Duration) -> bool {
        let start = Instant::now();
        let mut stopped = self.stopped.lock().unwrap();
        while !*stopped && self.check_cancellation::<()>().is_ok() {
            let remaining = delay.saturating_sub(start.elapsed());
            if remaining.is_zero() {
                return true;
            }
            (stopped, _) = self
                .changed
                .wait_timeout_while(
                    stopped,
                    self.wait_timeout(Some(remaining)).unwrap(),
                    |stopped| !*stopped,
                )
                .unwrap();
        }
        false
    }
}

fn run_batches<B: TransactionBackend + ?Sized>(
    backend: &mut B,
    batches: &[Batch<'_, B::Row>],
    shape: &OutputShape<'_>,
    settings: &Settings,
    stop: &BatchStop,
) -> Rows<B::Row, B::Error>
where
    B::Row: Clone + Send + Sync,
    B::Error: Display + Send,
{
    let mut pending: VecDeque<_> = (0..batches.len()).collect();
    let mut results = vec![Vec::new(); batches.len()];
    let mut record = |backend: &mut B, index: usize, outcome: Outcome<B::Row>| {
        results[index] = output_rows(backend, shape, batches[index].rows, outcome)?;
        Ok::<_, ExecutionError<B::Error>>(())
    };

    if settings.concurrency == 1 || batches.len() <= 1 {
        while let Some(index) = pending.pop_front() {
            stop.check_cancellation()?;
            let outcome = run_worker(
                backend.batch_worker()?,
                shape.subquery,
                batches[index].rows,
                settings,
                stop,
                |delay| stop.wait_to_retry(delay),
            )?;
            let should_break = outcome.should_break(settings);
            record(backend, index, outcome)?;
            if should_break {
                break;
            }
        }
    } else {
        thread::scope(|scope| {
            // Stop dispatch before the scope joins workers on any exit.
            struct StopOnExit<'a>(&'a BatchStop);
            impl Drop for StopOnExit<'_> {
                fn drop(&mut self) {
                    self.0.stop();
                }
            }
            let (sender, receiver) = mpsc::channel::<BatchEvent<B::Row, B::Error>>();
            let mut active = 0;
            let mut active_keys = HashSet::new();
            let mut completion = None;
            let mut retries = Vec::new();
            let mut failure = None;
            let mut buffered = VecDeque::new();
            let _stop_on_exit = StopOnExit(stop);

            loop {
                if let Err(error) = stop.check_cancellation() {
                    failure.get_or_insert(error);
                    stop.stop();
                }
                // Process queued failures before filling free slots.
                while let Some(event) = completion
                    .take()
                    .or_else(|| buffered.pop_front())
                    .or_else(|| receiver.try_recv().ok())
                {
                    active -= 1;
                    match event {
                        BatchEvent::Finished(index, outcome) => {
                            for key in &batches[index].keys {
                                active_keys.remove(key);
                            }
                            // Keep draining after failure so a late rollback error
                            // is visible to the caller.
                            if let Err(error) = stop.check_cancellation() {
                                failure.get_or_insert(error);
                                stop.stop();
                            }
                            if let Some(error) = failure.take() {
                                let mut error = error;
                                if let Err(worker_error) = outcome {
                                    error = retain_worker_error(error, worker_error);
                                }
                                failure = Some(error);
                                continue;
                            }
                            match outcome {
                                Ok(outcome) => {
                                    if let Err(error) = record(backend, index, outcome) {
                                        failure = Some(stop.stop_with_error(
                                            &receiver,
                                            &mut buffered,
                                            error,
                                        ));
                                    }
                                }
                                Err(error) => {
                                    stop.stop();
                                    failure = Some(error);
                                }
                            }
                        }
                        BatchEvent::Retry(ready_at, resume) => retries.push((ready_at, resume)),
                    }
                }

                if stop.is_stopped() {
                    // Dropping the senders releases workers waiting to retry. Each
                    // will report a final outcome for its last failed attempt.
                    active += retries.len();
                    retries.clear();
                }

                let next_retry = retries
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, (ready_at, _))| *ready_at)
                    .map(|(position, (ready_at, _))| (position, *ready_at));
                if !stop.is_stopped() && active < settings.concurrency {
                    if let Some((position, ready_at)) = next_retry {
                        if Instant::now() >= ready_at {
                            let (_, resume) = retries.swap_remove(position);
                            active += 1;
                            let _ = resume.send(());
                            continue;
                        }
                    }
                    // Bound the number of parked workers while still letting
                    // independent batches use slots freed during backoff.
                    let ready = if retries.len() < settings.concurrency
                        && active + retries.len() < settings.worker_limit
                    {
                        pending.iter().position(|&index| {
                            batches[index]
                                .keys
                                .iter()
                                .all(|key| !active_keys.contains(key))
                        })
                    } else {
                        None
                    };
                    if let Some(position) = ready {
                        let index = pending.remove(position).expect("ready batch is queued");
                        let batch = &batches[index];
                        let worker = match backend.batch_worker() {
                            Ok(worker) => worker,
                            Err(error) => {
                                failure = Some(stop.stop_with_error(
                                    &receiver,
                                    &mut buffered,
                                    ExecutionError::Backend(error),
                                ));
                                continue;
                            }
                        };
                        let sender = sender.clone();
                        let subquery = shape.subquery;
                        let spawned = thread::Builder::new().spawn_scoped(scope, move || {
                            let outcome =
                                run_worker(worker, subquery, batch.rows, settings, stop, |delay| {
                                    let (resume, wait) = mpsc::sync_channel(1);
                                    sender
                                        .send(BatchEvent::Retry(Instant::now() + delay, resume))
                                        .is_ok()
                                        && wait.recv().is_ok()
                                        && !stop.is_stopped()
                                });
                            if outcome
                                .as_ref()
                                .map_or(true, |result| result.should_break(settings))
                            {
                                // Queue the original failure before waking other workers.
                                let mut stopped = stop.stopped.lock().unwrap();
                                let _ = sender.send(BatchEvent::Finished(index, outcome));
                                *stopped = true;
                                stop.changed.notify_all();
                            } else {
                                let _ = sender.send(BatchEvent::Finished(index, outcome));
                            }
                        });
                        if let Err(error) = spawned {
                            failure = Some(stop.stop_with_error(
                                &receiver,
                                &mut buffered,
                                ExecutionError::BatchWorker(error.to_string()),
                            ));
                            continue;
                        }
                        active_keys.extend(batch.keys.iter());
                        active += 1;
                        continue;
                    }
                }

                if !retries.is_empty() && stop.is_stopped() {
                    continue;
                }
                if active == 0 && retries.is_empty() {
                    break;
                }
                let retry_timeout = next_retry
                    .filter(|_| active < settings.concurrency)
                    .map(|(_, ready_at)| ready_at.saturating_duration_since(Instant::now()));
                completion = match stop.wait_timeout(retry_timeout) {
                    Some(timeout) => receiver.recv_timeout(timeout).ok(),
                    None => Some(receiver.recv().expect("active worker reports completion")),
                };
            }
            failure.map_or(Ok(()), Err)
        })?;
    }

    for index in pending {
        stop.check_cancellation()?;
        record(backend, index, Outcome::skipped())?;
    }
    stop.check_cancellation()?;
    Ok(results.into_iter().flatten().collect())
}

fn retain_worker_error<E>(
    error: ExecutionError<E>,
    worker_error: ExecutionError<E>,
) -> ExecutionError<E> {
    match (error, worker_error) {
        (
            ExecutionError::MultipleRollbackFailures {
                first,
                mut additional,
            },
            rollback @ ExecutionError::Rollback { .. },
        ) => {
            additional.push(rollback);
            ExecutionError::MultipleRollbackFailures { first, additional }
        }
        (first @ ExecutionError::Rollback { .. }, rollback @ ExecutionError::Rollback { .. }) => {
            ExecutionError::MultipleRollbackFailures {
                first: Box::new(first),
                additional: vec![rollback],
            }
        }
        (
            ExecutionError::BatchFailureWithRollbackFailures { cause, rollback },
            worker_error @ ExecutionError::Rollback { .. },
        ) => ExecutionError::BatchFailureWithRollbackFailures {
            cause,
            rollback: Box::new(retain_worker_error(*rollback, worker_error)),
        },
        (ExecutionError::TransactionCancelled, rollback @ ExecutionError::Rollback { .. })
            if matches!(&rollback, ExecutionError::Rollback { cause, .. }
                if matches!(cause.as_ref(), ExecutionError::TransactionCancelled)) =>
        {
            rollback
        }
        (cause, rollback @ ExecutionError::Rollback { .. }) => {
            ExecutionError::BatchFailureWithRollbackFailures {
                cause: Box::new(cause),
                rollback: Box::new(rollback),
            }
        }
        (ExecutionError::TransactionCancelled, worker_error) => worker_error,
        (error, _) => error,
    }
}

fn run_worker<W>(
    mut worker: W,
    subquery: &Plan,
    rows: &[W::Row],
    settings: &Settings,
    stop: &BatchStop,
    wait_to_retry: impl Fn(Duration) -> bool,
) -> BatchResult<W::Row, W::Error>
where
    W: BatchTransaction,
    W::Error: Display,
{
    catch_unwind(AssertUnwindSafe(move || {
        run_batch(&mut worker, subquery, rows, settings, stop, wait_to_retry)
    }))
    .unwrap_or_else(|_| Err(ExecutionError::BatchWorker("worker panicked".into())))
}

fn run_batch<W>(
    worker: &mut W,
    subquery: &Plan,
    rows: &[W::Row],
    settings: &Settings,
    stop: &BatchStop,
    wait_to_retry: impl Fn(Duration) -> bool,
) -> BatchResult<W::Row, W::Error>
where
    W: BatchTransaction,
    W::Error: Display,
{
    if stop.is_stopped() {
        return Ok(Outcome::skipped());
    }
    let context = ExecutionContext {
        segment_input: None,
        in_transaction_batch: true,
    };
    let mut last_transaction_id = None;
    let mut retry_started_at = None::<Instant>;
    let mut delay = Duration::from_millis(10);
    loop {
        stop.check_cancellation()?;
        let error = match worker.begin() {
            Ok(id) => {
                let result = rows
                    .iter()
                    .map(|row| {
                        stop.check_cancellation()?;
                        let output = worker.execute_row(subquery, &context, row)?;
                        Ok(if settings.returns_rows {
                            output
                        } else {
                            Vec::new()
                        })
                    })
                    .collect::<Result<Vec<_>, _>>();
                let result = result.and_then(|outputs| {
                    stop.check_cancellation()?;
                    worker.commit()?;
                    Ok(outputs)
                });
                match result {
                    Ok(outputs) => {
                        return Ok(Outcome {
                            outputs: Some(outputs),
                            status: TransactionStatus {
                                started: true,
                                committed: true,
                                transaction_id: Some(id),
                                error_message: None,
                            },
                        })
                    }
                    Err(error) => {
                        if let Err(rollback_error) = worker.rollback() {
                            return Err(ExecutionError::Rollback {
                                transaction_id: id,
                                cause: Box::new(error),
                                rollback_error,
                            });
                        }
                        last_transaction_id = Some(id);
                        error
                    }
                }
            }
            Err(error) => ExecutionError::Backend(error),
        };
        let ExecutionError::Backend(backend_error) = &error else {
            return Err(error);
        };
        let failure = worker.classify(backend_error);
        if failure == TransactionFailure::Fatal {
            return Err(error);
        }
        if let Some(budget) = settings
            .retry
            .filter(|_| failure == TransactionFailure::Transient)
        {
            // The first retry is allowed even when its delay exceeds the budget.
            let first_retry = retry_started_at.is_none();
            let start = *retry_started_at.get_or_insert_with(Instant::now);
            if (first_retry || delay < budget.saturating_sub(start.elapsed()))
                && wait_to_retry(delay)
                && (first_retry || start.elapsed() < budget)
            {
                delay = delay.saturating_mul(2).min(Duration::from_secs(1));
                continue;
            }
        }
        stop.check_cancellation()?;
        if settings.fallback == TransactionRetryFallback::Fail {
            return Err(error);
        }
        return Ok(Outcome {
            outputs: None,
            status: TransactionStatus {
                started: last_transaction_id.is_some(),
                committed: false,
                transaction_id: last_transaction_id,
                error_message: Some(backend_error.to_string()),
            },
        });
    }
}

struct OutputShape<'a> {
    subquery: &'a Plan,
    returns_rows: bool,
    status_variable: Option<&'a str>,
}

fn output_rows<B: TransactionBackend + ?Sized>(
    backend: &mut B,
    shape: &OutputShape<'_>,
    rows: &[B::Row],
    outcome: Outcome<B::Row>,
) -> Rows<B::Row, B::Error> {
    let mut result = Vec::new();
    let status = shape.status_variable.map(|name| (name, &outcome.status));
    for (index, row) in rows.iter().enumerate() {
        if !shape.returns_rows {
            result.push(match status {
                Some(_) => backend.transaction_output(row, TransactionOutput::Unit, status)?,
                None => row.clone(),
            });
        } else if let Some(outputs) = &outcome.outputs {
            for inner in &outputs[index] {
                result.push(backend.transaction_output(
                    row,
                    TransactionOutput::Returned(inner),
                    status,
                )?);
            }
        } else {
            result.push(backend.transaction_output(
                row,
                TransactionOutput::Missing(shape.subquery),
                status,
            )?);
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn published_worker_failure_takes_precedence_over_a_dispatch_error() {
        let stop = BatchStop::default();
        let (events, receiver) = mpsc::channel::<BatchEvent<(), &'static str>>();
        let (resume, wait) = mpsc::sync_channel(1);
        events
            .send(BatchEvent::Retry(Instant::now(), resume))
            .ok()
            .unwrap();
        events
            .send(BatchEvent::Finished(
                1,
                Err(ExecutionError::Backend("inner failure")),
            ))
            .ok()
            .unwrap();
        events
            .send(BatchEvent::Finished(
                2,
                Err(ExecutionError::Backend("later failure")),
            ))
            .ok()
            .unwrap();

        let mut buffered = VecDeque::new();
        assert_eq!(
            stop.stop_with_error(
                &receiver,
                &mut buffered,
                ExecutionError::Backend("dispatch failure")
            ),
            ExecutionError::Backend("inner failure"),
        );
        assert!(stop.is_stopped());
        assert_eq!(buffered.len(), 3);
        buffered.clear();
        assert_eq!(wait.try_recv(), Err(mpsc::TryRecvError::Disconnected));
    }

    #[test]
    fn dispatched_batch_skips_begin_after_dispatch_stops() {
        struct UnstartedWorker;

        impl BatchTransaction for UnstartedWorker {
            type Row = ();
            type Error = &'static str;

            fn begin(&mut self) -> Result<String, Self::Error> {
                panic!("a stopped batch must skip begin")
            }

            fn execute_row(
                &mut self,
                _: &Plan,
                _: &ExecutionContext<'_, Self::Row>,
                _: &Self::Row,
            ) -> Rows<Self::Row, Self::Error> {
                unreachable!()
            }

            fn commit(&mut self) -> Result<(), Self::Error> {
                unreachable!()
            }

            fn rollback(&mut self) -> Result<(), Self::Error> {
                unreachable!()
            }

            fn classify(&self, _: &Self::Error) -> TransactionFailure {
                unreachable!()
            }
        }

        let stop = BatchStop::default();
        stop.stop();
        let settings = Settings {
            batch_size: 1,
            concurrency: 2,
            worker_limit: 2,
            retry: None,
            returns_rows: true,
            fallback: TransactionRetryFallback::Break,
        };
        let outcome = run_batch(
            &mut UnstartedWorker,
            &Plan::Empty,
            &[()],
            &settings,
            &stop,
            |_| unreachable!(),
        )
        .unwrap();
        assert!(outcome.outputs.is_none());
        assert_eq!(outcome.status, Outcome::<()>::skipped().status);
    }
}
