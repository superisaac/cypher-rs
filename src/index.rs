//! Dispatch modern index plans to a storage adapter.

use crate::Plan;

/// The storage operations required by modern index DDL.
pub trait IndexBackend {
    type Output;
    type Error;

    /// Apply a single modern index plan. The plan is one of
    /// [`Plan::CreateNamedIndex`], [`Plan::CreateVectorIndex`] or
    /// [`Plan::DropNamedIndex`].
    ///
    /// Resolve option parameters using the backend's execution context. Apply
    /// the existence check and schema change atomically inside the backend.
    /// An unqualified drop identifies the index by name.
    fn execute_index(&mut self, plan: &Plan) -> Result<Self::Output, Self::Error>;
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum IndexExecutionError<E> {
    #[error("expected a standalone modern index plan")]
    UnsupportedPlan,
    #[error("index backend failed: {0}")]
    Backend(E),
}

/// Dispatch a modern index plan after the caller has analyzed the query.
///
/// Query wrappers such as `EXPLAIN` and `PROFILE` are handled by the
/// caller's execution pipeline. This entry point accepts standalone DDL.
pub fn execute_index<B: IndexBackend + ?Sized>(
    plan: &Plan,
    backend: &mut B,
) -> Result<B::Output, IndexExecutionError<B::Error>> {
    match plan {
        Plan::CreateNamedIndex { .. }
        | Plan::CreateVectorIndex { .. }
        | Plan::DropNamedIndex { .. } => backend
            .execute_index(plan)
            .map_err(IndexExecutionError::Backend),
        _ => Err(IndexExecutionError::UnsupportedPlan),
    }
}
