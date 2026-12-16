//! Execute sequential query control operators with a caller-supplied backend.

mod transactions;

pub use transactions::{
    BatchTransaction, TransactionBackend, TransactionFailure, TransactionOutput, TransactionStatus,
};

use crate::Plan;

/// Evaluates the ordinary operators of a logical plan.
///
/// Evaluate children with [`ExecutionContext::execute`] so that nested queries
/// can read the current segment table. A UNION evaluates both branches in
/// that context and applies its own duplicate handling. For CALL and WHEN,
/// bind each incoming row before evaluating the corresponding child plan.
/// Keep explicitly imported CALL variables in scope across subsequent segments.
/// The backend also handles expression evaluation and transaction lifecycle.
pub trait QueryBackend {
    type Row: Clone;
    type Error;

    /// Construct a row with no segment-local variable bindings.
    ///
    /// The backend may retain correlated bindings outside this row.
    fn empty_row(&mut self) -> Self::Row;

    fn execute_operator(
        &mut self,
        plan: &Plan,
        context: &ExecutionContext<'_, Self::Row>,
    ) -> Result<Vec<Self::Row>, ExecutionError<Self::Error>>;

    /// Execute an INSERT plan using the backend's CREATE operator by default.
    /// A backend can override this hook to handle INSERT directly.
    fn execute_insert(
        &mut self,
        input: &Plan,
        patterns: &[crate::Pattern],
        context: &ExecutionContext<'_, Self::Row>,
    ) -> Result<Vec<Self::Row>, ExecutionError<Self::Error>> {
        self.execute_operator(
            &Plan::Create {
                input: Box::new(input.clone()),
                unique: false,
                patterns: patterns.to_vec(),
            },
            context,
        )
    }

    /// Execute a REPLACE plan. There is no portable default because REPLACE
    /// storage semantics differ from CREATE and INSERT.
    fn execute_replace(
        &mut self,
        _input: &Plan,
        _patterns: &[crate::Pattern],
        _context: &ExecutionContext<'_, Self::Row>,
    ) -> Result<Vec<Self::Row>, ExecutionError<Self::Error>> {
        Err(ExecutionError::InvalidTransactionOption(
            "backend must implement execute_replace for REPLACE".into(),
        ))
    }

    /// Transaction-aware backends can delegate to
    /// [`ExecutionContext::execute_transactions`] from this hook.
    fn execute_transaction_subquery(
        &mut self,
        plan: &Plan,
        context: &ExecutionContext<'_, Self::Row>,
    ) -> Result<Vec<Self::Row>, ExecutionError<Self::Error>> {
        let _ = (plan, context);
        Err(ExecutionError::InvalidTransactionOption(
            "backend must implement execute_transaction_subquery for IN TRANSACTIONS".into(),
        ))
    }
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum ExecutionError<E> {
    #[error("SegmentInput requires an enclosing NextUnion operator")]
    MissingSegmentInput,
    #[error("query backend failed: {0}")]
    Backend(#[from] E),
    #[error("invalid transaction option: {0}")]
    InvalidTransactionOption(String),
    #[error("transaction subqueries require an implicit outer transaction")]
    ExplicitTransaction,
    #[error(
        "transaction subqueries cannot start batches when the outer transaction has uncommitted writes"
    )]
    OuterTransactionHasWrites,
    #[error("transaction subqueries cannot run inside an inner transaction")]
    NestedTransaction,
    #[error("transaction subquery was cancelled")]
    TransactionCancelled,
    #[error("batch worker failed: {0}")]
    BatchWorker(String),
    #[error(
        "inner transaction `{transaction_id}` failed ({cause}) and rollback failed ({rollback_error})"
    )]
    Rollback {
        transaction_id: String,
        #[source]
        cause: Box<ExecutionError<E>>,
        rollback_error: E,
    },
    #[error("multiple inner transactions failed to roll back ({} total): {first}", additional.len() + 1)]
    MultipleRollbackFailures {
        #[source]
        first: Box<ExecutionError<E>>,
        additional: Vec<ExecutionError<E>>,
    },
    #[error("transaction batching failed ({cause}); cleanup also failed ({rollback})")]
    BatchFailureWithRollbackFailures {
        #[source]
        cause: Box<ExecutionError<E>>,
        rollback: Box<ExecutionError<E>>,
    },
}

/// The table visible to `SegmentInput` within the current UNION segment.
pub struct ExecutionContext<'a, R> {
    segment_input: Option<&'a [R]>,
    in_transaction_batch: bool,
}

/// Execute a logical plan. Each NEXT completes its input before forwarding
/// the materialized table. A unit segment starts the next segment with a
/// single empty binding row. A returning segment forwards its actual rows,
/// including an empty table.
///
/// The backend owns the query's transaction context.
pub fn execute<B: QueryBackend + ?Sized>(
    plan: &Plan,
    backend: &mut B,
) -> Result<Vec<B::Row>, ExecutionError<B::Error>> {
    ExecutionContext {
        segment_input: None,
        in_transaction_batch: false,
    }
    .execute(plan, backend)
}

impl<R: Clone> ExecutionContext<'_, R> {
    /// Evaluate a child plan in the current segment.
    pub fn execute<B: QueryBackend<Row = R> + ?Sized>(
        &self,
        plan: &Plan,
        backend: &mut B,
    ) -> Result<Vec<R>, ExecutionError<B::Error>> {
        match plan {
            Plan::Next { input } => self.execute_preceding_segment(input, backend),
            Plan::NextUnion { input, union } => {
                let rows = self.execute_preceding_segment(input, backend)?;
                ExecutionContext {
                    segment_input: Some(&rows),
                    in_transaction_batch: self.in_transaction_batch,
                }
                .execute(union, backend)
            }
            Plan::SegmentInput { .. } => self
                .segment_input
                .map(<[R]>::to_vec)
                .ok_or(ExecutionError::MissingSegmentInput),
            Plan::Finish { input } => {
                self.execute(input, backend)?;
                Ok(Vec::new())
            }
            Plan::Insert { input, patterns } => backend.execute_insert(input, patterns, self),
            Plan::Replace { input, patterns } => backend.execute_replace(input, patterns, self),
            Plan::SubqueryInTransactions { .. } => {
                if self.in_transaction_batch {
                    return Err(ExecutionError::NestedTransaction);
                }
                backend.execute_transaction_subquery(plan, self)
            }
            _ => backend.execute_operator(plan, self),
        }
    }

    fn execute_preceding_segment<B: QueryBackend<Row = R> + ?Sized>(
        &self,
        input: &Plan,
        backend: &mut B,
    ) -> Result<Vec<R>, ExecutionError<B::Error>> {
        let rows = self.execute(input, backend)?;
        if matches!(input, Plan::Finish { .. }) {
            Ok(vec![backend.empty_row()])
        } else {
            Ok(rows)
        }
    }
}
