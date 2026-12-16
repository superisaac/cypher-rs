//! Dispatch standalone administration commands to a database adapter.

use crate::{AdminCommand, Clause, CypherType, Query, QueryOption, Schema, SemIssue, analyze_with};

/// Executes administration commands in the backend's authorization context.
pub trait AdminBackend {
    type Output;
    type Error;

    /// Supply a known parameter type for pre-dispatch semantic analysis.
    /// Return `None` when the type is unknown.
    fn parameter_type(&self, _name: &str) -> Option<CypherType> {
        None
    }

    /// Apply one command with its Cypher options and return the backend result.
    fn execute_admin(
        &mut self,
        command: &AdminCommand,
        options: &[QueryOption],
    ) -> Result<Self::Output, Self::Error>;
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum AdminExecutionError<E> {
    #[error("expected a single standalone administration command")]
    UnsupportedStatement,
    #[error("administration execution accepts only CYPHER statement options")]
    UnsupportedOption,
    #[error("administration command failed semantic analysis")]
    SemanticErrors(Vec<SemIssue>),
    #[error("administration backend failed: {0}")]
    Backend(E),
}

/// Failure from an administration batch. Statement numbers are one-based.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum AdminBatchExecutionError<T, E> {
    #[error("the number of administration statements and option lists differs")]
    InvalidBatch,
    #[error("administration statement {statement_number} failed validation ({cause})")]
    Validation {
        statement_number: usize,
        cause: AdminExecutionError<E>,
    },
    #[error("administration statement {statement_number} failed in the backend ({cause})")]
    Backend {
        statement_number: usize,
        cause: E,
        /// Outputs returned by earlier statements in source order.
        completed: Vec<T>,
    },
}

/// Validate a parsed administration statement and dispatch it once.
pub fn execute_admin<B: AdminBackend + ?Sized>(
    query: &Query,
    backend: &mut B,
) -> Result<B::Output, AdminExecutionError<B::Error>> {
    if !query.additional_statements.is_empty() || !query.additional_statement_options.is_empty() {
        return Err(AdminExecutionError::UnsupportedStatement);
    }
    let command = validate_statement(&query.clauses, &query.options, backend)?;
    backend
        .execute_admin(command, &query.options)
        .map_err(AdminExecutionError::Backend)
}

/// Validate an administration batch before dispatching it in source order.
pub fn execute_admin_statements<B: AdminBackend + ?Sized>(
    query: &Query,
    backend: &mut B,
) -> Result<Vec<B::Output>, AdminExecutionError<B::Error>> {
    execute_admin_statements_with_details(query, backend).map_err(|error| match error {
        AdminBatchExecutionError::InvalidBatch => AdminExecutionError::UnsupportedStatement,
        AdminBatchExecutionError::Validation { cause, .. } => cause,
        AdminBatchExecutionError::Backend { cause, .. } => AdminExecutionError::Backend(cause),
    })
}

/// Validate an administration batch before dispatching it in source order.
/// A backend error stops dispatch and returns the outputs collected so far.
/// The backend controls the transaction effects of the dispatched commands.
#[allow(clippy::type_complexity)]
pub fn execute_admin_statements_with_details<B: AdminBackend + ?Sized>(
    query: &Query,
    backend: &mut B,
) -> Result<Vec<B::Output>, AdminBatchExecutionError<B::Output, B::Error>> {
    if query.additional_statements.len() != query.additional_statement_options.len() {
        return Err(AdminBatchExecutionError::InvalidBatch);
    }
    let commands = query
        .statements()
        .zip(query.statement_options())
        .enumerate()
        .map(|(index, (clauses, options))| {
            let command = validate_statement(clauses, options, backend).map_err(|cause| {
                AdminBatchExecutionError::Validation {
                    statement_number: index + 1,
                    cause,
                }
            })?;
            Ok((command, options))
        })
        .collect::<Result<Vec<_>, _>>()?;

    let mut completed = Vec::with_capacity(commands.len());
    for (index, (command, options)) in commands.into_iter().enumerate() {
        match backend.execute_admin(command, options) {
            Ok(output) => completed.push(output),
            Err(cause) => {
                return Err(AdminBatchExecutionError::Backend {
                    statement_number: index + 1,
                    cause,
                    completed,
                });
            }
        }
    }
    Ok(completed)
}

fn validate_statement<'a, B: AdminBackend + ?Sized>(
    clauses: &'a [Clause],
    options: &[QueryOption],
    backend: &B,
) -> Result<&'a AdminCommand, AdminExecutionError<B::Error>> {
    let [Clause::AdminCommand(command)] = clauses else {
        return Err(AdminExecutionError::UnsupportedStatement);
    };
    if options
        .iter()
        .any(|option| !matches!(option, QueryOption::Cypher { .. }))
    {
        return Err(AdminExecutionError::UnsupportedOption);
    }
    let report = analyze_with(&Query::new(clauses.to_vec()), &AdminParameters(backend));
    if report.has_errors() {
        return Err(AdminExecutionError::SemanticErrors(report.issues));
    }
    Ok(command)
}

struct AdminParameters<'a, B: ?Sized>(&'a B);

impl<B: AdminBackend + ?Sized> Schema for AdminParameters<'_, B> {
    fn parameter_type(&self, name: &str) -> Option<CypherType> {
        self.0.parameter_type(name)
    }
}
