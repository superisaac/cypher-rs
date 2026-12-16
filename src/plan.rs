//! Logical query plan and AST-to-plan lowering.
//!
//! v0.4 introduced a small algebra (`Scan` / `Expand` / `Filter` /
//! `Project` / `Sort` / `Skip` / `Limit`) and lowered single-MATCH /
//! single-pattern queries.
//!
//! v0.5 extends that:
//!   - **Multi-pattern MATCH** (`MATCH (a), (b)`) lowers to a
//!     `Cartesian` of per-pattern lowerings.
//!   - **Multiple MATCH clauses** lower to a `Cartesian` chain
//!     (left-deep).
//!   - **OPTIONAL MATCH** lowers to `Optional`, a left-outer apply
//!     that emits a row from the input even when the optional plan
//!     produces nothing.
//!
//! No optimization, no cost model. The plan is data, not code -
//! print it, serialize it, optimize it, send it across a wire. See
//! the [`std::fmt::Display`] impl for the indented tree rendering.

use std::collections::HashSet;
use std::fmt;

use crate::ast::*;

/// Logical plan operator. Plans are trees; every operator carries
/// its input(s).
#[derive(Debug, Clone, PartialEq)]
pub enum Plan {
    /// Empty input. Used for queries with no `MATCH` (e.g. `RETURN 1`).
    Empty,
    /// Scan all nodes (optionally filtered by `label`), binding them
    /// to `var`.
    Scan {
        var: Option<String>,
        label: Option<String>,
    },
    /// Extend each row by following a relationship from `src` to `dst`.
    Expand {
        input: Box<Plan>,
        src: Option<String>,
        rel_var: Option<String>,
        rel_types: Vec<String>,
        range: Option<RelationshipRange>,
        direction: Direction,
        dst: Option<String>,
        dst_label: Option<String>,
    },
    /// Keep only rows where `pred` evaluates to true.
    Filter {
        input: Box<Plan>,
        pred: Expr,
    },
    /// Match an entity's properties against a complete map supplied at runtime.
    PropertyMapFilter {
        input: Box<Plan>,
        variable: String,
        map: Expr,
    },
    /// Replace columns with the projected expressions.
    Project {
        input: Box<Plan>,
        include_existing: bool,
        exprs: Vec<ProjectExpr>,
    },
    /// Sort rows by `keys` (left-to-right priority).
    Sort {
        input: Box<Plan>,
        keys: Vec<SortKey>,
    },
    /// Discard the first `count` rows.
    Skip {
        input: Box<Plan>,
        count: Expr,
    },
    /// Keep at most `count` rows after any prior `Skip`.
    Limit {
        input: Box<Plan>,
        count: Expr,
    },
    /// Cartesian product of two plan trees. Left-deep by convention
    /// (the lowerer reduces a list of patterns left-to-right).
    Cartesian {
        left: Box<Plan>,
        right: Box<Plan>,
    },
    /// Outer-apply: for each row from `input`, evaluate `optional`.
    /// If `optional` produces rows, emit them. If it produces nothing,
    /// emit one row from `input` with the optional bindings as null.
    Optional {
        input: Box<Plan>,
        optional: Box<Plan>,
    },
    /// Select shortest paths from an expanded pattern path.
    ShortestPath {
        input: Box<Plan>,
        all: bool,
    },
    /// Bind the complete path produced by the input pattern to `variable`.
    NamedPath {
        input: Box<Plan>,
        variable: String,
    },
    /// Preserve a planner directive attached to a MATCH clause.
    PlannerHint {
        input: Box<Plan>,
        hint: MatchHint,
    },
    /// Invoke a procedure for each input row and append its yielded fields.
    ProcedureCall {
        input: Box<Plan>,
        name: String,
        arguments: Vec<Expr>,
        yields: Vec<YieldItem>,
    },
    /// Read CSV records for each input row and bind each record to `variable`.
    LoadCsv {
        input: Box<Plan>,
        with_headers: bool,
        url: Expr,
        variable: String,
        field_terminator: Option<String>,
    },
    /// Create graph entities described by `patterns` for every input row.
    Create {
        input: Box<Plan>,
        unique: bool,
        patterns: Vec<Pattern>,
    },
    Insert {
        input: Box<Plan>,
        patterns: Vec<Pattern>,
    },
    Replace {
        input: Box<Plan>,
        patterns: Vec<Pattern>,
    },
    /// Match an existing pattern or create it, then apply the corresponding
    /// `ON MATCH` / `ON CREATE` updates for every input row.
    Merge {
        input: Box<Plan>,
        pattern: Pattern,
        actions: Vec<MergeAction>,
    },
    /// Update properties or labels for every input row.
    Set {
        input: Box<Plan>,
        items: Vec<SetItem>,
    },
    /// Remove properties or labels for every input row.
    Remove {
        input: Box<Plan>,
        items: Vec<RemoveItem>,
    },
    /// Delete entities referenced by `expressions` for every input row.
    Delete {
        input: Box<Plan>,
        detach: bool,
        expressions: Vec<Expr>,
    },
    /// Expand a collection expression into one row per element and bind it.
    Unwind {
        input: Box<Plan>,
        expression: Expr,
        alias: String,
    },
    /// Execute an update plan once for each element of a collection.
    Foreach {
        input: Box<Plan>,
        variable: String,
        expression: Expr,
        updates: Box<Plan>,
    },
    /// Resolve legacy START lookup points and bind their entities.
    Start {
        input: Box<Plan>,
        points: Vec<StartPoint>,
        predicate: Option<Expr>,
    },
    /// Create a legacy schema index over one or more label properties.
    CreateIndex {
        label: String,
        properties: Vec<String>,
    },
    /// Drop a legacy schema index over one or more label properties.
    DropIndex {
        label: String,
        properties: Vec<String>,
    },
    CreateNamedIndex {
        name: String,
        variable: String,
        label: String,
        properties: Vec<String>,
        kind: IndexKind,
        if_not_exists: bool,
        options: Option<Expr>,
    },
    CreateVectorIndex {
        name: String,
        variable: String,
        label: String,
        property: String,
        dimensions: Option<u64>,
        similarity_function: Option<String>,
        if_not_exists: bool,
        options: Option<Expr>,
    },
    DropNamedIndex {
        name: String,
        kind: NamedIndexKind,
        if_exists: bool,
    },
    CreateNamedNodeConstraint {
        name: String,
        variable: String,
        label: String,
        property: String,
        mode: NamedConstraintMode,
    },
    DropNamedConstraint {
        name: String,
        if_exists: bool,
    },
    /// Create a uniqueness or property-existence constraint on nodes.
    CreateNodeConstraint {
        variable: String,
        label: String,
        expression: Expr,
        unique: bool,
    },
    /// Create a property-existence constraint on relationships.
    CreateRelationshipConstraint {
        variable: String,
        relationship_type: String,
        expression: Expr,
    },
    /// Drop a uniqueness or property-existence constraint on nodes.
    DropNodeConstraint {
        variable: String,
        label: String,
        expression: Expr,
        unique: bool,
    },
    /// Drop a property-existence constraint on relationships.
    DropRelationshipConstraint {
        variable: String,
        relationship_type: String,
        expression: Expr,
    },
    /// Execute the query in transaction batches of an optional explicit size.
    PeriodicCommit {
        input: Box<Plan>,
        limit: Option<u64>,
    },
    /// Return execution-plan information instead of executing the query.
    Explain {
        input: Box<Plan>,
    },
    /// Execute the query while collecting runtime profile information.
    Profile {
        input: Box<Plan>,
    },
    /// Remove duplicate rows from `input`. Corresponds to `RETURN DISTINCT`
    /// or `WITH DISTINCT` in openCypher.
    Distinct {
        input: Box<Plan>,
    },
    /// Combine rows from two independently planned query branches.
    /// Plain `UNION` removes duplicates; `UNION ALL` preserves them.
    Union {
        left: Box<Plan>,
        right: Box<Plan>,
        all: bool,
    },
    /// Select the first conditional branch whose predicate is true.
    Conditional {
        input: Box<Plan>,
        branches: Vec<(Expr, Box<Plan>)>,
        else_branch: Option<Box<Plan>>,
    },
    Subquery {
        input: Box<Plan>,
        subquery: Box<Plan>,
    },
    /// Restrict the correlated bindings available throughout a CALL body.
    SubqueryScope {
        input: Box<Plan>,
        imports: SubqueryImports,
    },
    SubqueryInTransactions {
        input: Box<Plan>,
        subquery: Box<Plan>,
        /// Returning calls emit the subquery's rows. Unit calls preserve the input rows.
        returns_rows: bool,
        concurrent: bool,
        batch_size: Option<u64>,
        batch_size_parameter: Option<String>,
        concurrency: Option<u64>,
        concurrency_parameter: Option<String>,
        on_error: Option<TransactionErrorMode>,
        status_variable: Option<String>,
        disjoint: Option<TransactionDisjoint>,
    },
    Use {
        input: Box<Plan>,
        graph: Expr,
    },
    Next {
        input: Box<Plan>,
    },
    /// Evaluate the preceding segment once and supply its table to every UNION arm.
    NextUnion {
        input: Box<Plan>,
        union: Box<Plan>,
    },
    /// Read the table supplied by the enclosing NextUnion operator.
    SegmentInput {
        columns: Vec<String>,
    },
    /// Evaluate the input, including its updates, and emit no result rows.
    Finish {
        input: Box<Plan>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexKind {
    Range,
    Vector,
    Text,
    Point,
    Fulltext,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProjectExpr {
    pub expr: Expr,
    pub alias: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SortKey {
    pub expr: Expr,
    pub desc: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanError {
    /// The query had no clauses at all.
    EmptyQuery,
    /// The logical-plan API returns one plan and cannot represent a batch.
    MultipleStatementsUnsupported,
    /// `OPTIONAL MATCH` requires a prior plan to attach to.
    OptionalMatchWithoutAnchor,
    /// Every UNION branch must end in a projection.
    UnionBranchWithoutReturn,
    /// UNION branches must project the same number of columns.
    UnionColumnCountMismatch {
        left: usize,
        right: usize,
    },
    UnionColumnNameMismatch,
    ConditionalColumnCountMismatch {
        expected: usize,
        actual: usize,
    },
    ConditionalColumnNameMismatch,
    TransactionOutputConflict(String),
    UnnamedTransactionOutput,
    EmptyTransactionWildcard,
    /// The parser supports the clause, but the logical planner does not.
    UnsupportedClause(&'static str),
}

impl fmt::Display for PlanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PlanError::EmptyQuery => f.write_str("plan: empty query"),
            PlanError::MultipleStatementsUnsupported => {
                f.write_str("plan: multiple statements are not supported")
            }
            PlanError::OptionalMatchWithoutAnchor => {
                f.write_str("plan: OPTIONAL MATCH must follow at least one regular MATCH clause")
            }
            PlanError::UnionBranchWithoutReturn => {
                f.write_str("plan: every UNION branch must contain a RETURN clause")
            }
            PlanError::UnionColumnCountMismatch { left, right } => write!(
                f,
                "plan: UNION branches project different column counts ({left} and {right})"
            ),
            PlanError::UnionColumnNameMismatch => {
                f.write_str("plan: UNION branches project different column names")
            }
            PlanError::ConditionalColumnCountMismatch { expected, actual } => write!(
                f,
                "plan: WHEN branches project different column counts ({expected} and {actual})"
            ),
            PlanError::ConditionalColumnNameMismatch => {
                f.write_str("plan: WHEN branches project different column names")
            }
            PlanError::TransactionOutputConflict(column) => {
                write!(
                    f,
                    "plan: transaction subquery output `{column}` conflicts with another binding"
                )
            }
            PlanError::UnnamedTransactionOutput => f.write_str(
                "plan: RETURN expressions in a transaction subquery must use AS to name the output",
            ),
            PlanError::EmptyTransactionWildcard => f.write_str(
                "plan: RETURN * in a transaction subquery requires a local output column",
            ),
            PlanError::UnsupportedClause(clause) => {
                write!(f, "plan: {clause} clauses are not supported")
            }
        }
    }
}

impl std::error::Error for PlanError {}

/// Lower a parsed query into a logical plan tree.
pub fn plan(query: &Query) -> Result<Plan, PlanError> {
    if !query.additional_statements.is_empty() {
        return Err(PlanError::MultipleStatementsUnsupported);
    }
    if query.clauses.is_empty() {
        return Err(PlanError::EmptyQuery);
    }

    let (logical, _) = plan_query_body(&query.clauses)?;
    Ok(apply_query_options(logical, &query.options))
}

fn plan_query_body(clauses: &[Clause]) -> Result<(Plan, Option<usize>), PlanError> {
    plan_query_body_with_input(clauses, Plan::Empty, None)
}

fn plan_call_body(
    clauses: &[Clause],
    transaction_imports: Option<&HashSet<String>>,
) -> Result<(Plan, Option<usize>), PlanError> {
    let (scope, body) = subquery_body(clauses);
    let (mut plan, columns) = plan_query_body_with_input(body, Plan::Empty, transaction_imports)?;
    if columns.is_none()
        && final_query_branches(body)
            .all(|branch| terminal_clause(branch).is_some_and(is_unit_clause))
    {
        plan = finish_unit(plan);
    }
    if let Some(imports) = scope {
        plan = Plan::SubqueryScope {
            input: Box::new(plan),
            imports: imports.clone(),
        };
    }
    Ok((plan, columns))
}

fn plan_query_body_with_input(
    clauses: &[Clause],
    input: Plan,
    transaction_imports: Option<&HashSet<String>>,
) -> Result<(Plan, Option<usize>), PlanError> {
    let sequential = !matches!(input, Plan::Empty)
        || clauses.iter().any(|clause| matches!(clause, Clause::Next));
    let mut result = (input, None);
    for segment in clauses.split(|clause| matches!(clause, Clause::Next)) {
        result = plan_segment(segment, result.0, sequential, transaction_imports)?;
    }
    Ok(result)
}

fn plan_segment(
    clauses: &[Clause],
    input: Plan,
    sequential: bool,
    transaction_imports: Option<&HashSet<String>>,
) -> Result<(Plan, Option<usize>), PlanError> {
    let mut parts = clauses.split_inclusive(|clause| matches!(clause, Clause::Union(_)));
    let first = parts.next().ok_or(PlanError::EmptyQuery)?;
    if !matches!(first.last(), Some(Clause::Union(_))) {
        let (plan, columns) =
            plan_branch_with_input(first, input, sequential, transaction_imports)?;
        let plan = if sequential && columns.is_none() {
            finish_unit(plan)
        } else {
            plan
        };
        return Ok((plan, columns));
    }

    let branch_input = if matches!(input, Plan::Empty) {
        Plan::Empty
    } else {
        let mut columns: Vec<_> = crate::prune::output_columns(&input).into_iter().collect();
        columns.sort();
        Plan::SegmentInput { columns }
    };

    let mut branches = Vec::new();
    let mut operators = Vec::new();
    for part in std::iter::once(first).chain(parts) {
        let branch = if let Some(Clause::Union(union)) = part.last() {
            operators.push(*union);
            &part[..part.len() - 1]
        } else {
            part
        };
        let (plan, columns) = plan_branch_with_input(
            branch,
            branch_input.clone(),
            sequential,
            transaction_imports,
        )?;
        let plan = if columns.is_none() {
            if !terminal_clause(branch).is_some_and(is_unit_clause) {
                return Err(PlanError::UnionBranchWithoutReturn);
            }
            finish_unit(plan)
        } else {
            plan
        };
        branches.push((plan, columns));
    }
    if branches.len() != operators.len() + 1 {
        return Err(PlanError::UnionBranchWithoutReturn);
    }

    let expected_columns = branches[0].1;
    for (_, columns) in branches.iter().skip(1) {
        match (expected_columns, *columns) {
            (Some(left), Some(right)) if left != right => {
                return Err(PlanError::UnionColumnCountMismatch { left, right });
            }
            (Some(_), None) | (None, Some(_)) => {
                return Err(PlanError::UnionBranchWithoutReturn);
            }
            _ => {}
        }
    }
    if sequential
        || transaction_imports.is_some()
        || clauses
            .iter()
            .any(|clause| matches!(clause, Clause::QueryBlock(_)))
    {
        let expected = crate::prune::output_columns(&branches[0].0);
        for (branch, _) in &branches[1..] {
            if crate::prune::output_columns(branch) != expected {
                return Err(PlanError::UnionColumnNameMismatch);
            }
        }
    }

    let mut plans = branches.into_iter().map(|(plan, _)| plan);
    let mut combined = plans.next().ok_or(PlanError::EmptyQuery)?;
    for (right, union) in plans.zip(operators) {
        combined = Plan::Union {
            left: Box::new(combined),
            right: Box::new(right),
            all: union.all,
        };
    }
    if !matches!(input, Plan::Empty) {
        combined = Plan::NextUnion {
            input: Box::new(input),
            union: Box::new(combined),
        };
    }
    if expected_columns.is_none() {
        combined = finish_unit(combined);
    }
    Ok((combined, expected_columns))
}

fn finish_unit(plan: Plan) -> Plan {
    match plan {
        Plan::Finish { .. } => plan,
        input => Plan::Finish {
            input: Box::new(input),
        },
    }
}

fn apply_query_options(mut plan: Plan, options: &[QueryOption]) -> Plan {
    for option in options.iter().rev() {
        match option {
            QueryOption::Explain => {
                plan = Plan::Explain {
                    input: Box::new(plan),
                };
            }
            QueryOption::Profile => {
                plan = Plan::Profile {
                    input: Box::new(plan),
                };
            }
            QueryOption::Cypher { .. } => {}
            QueryOption::UsingPeriodicCommit { limit } => {
                plan = Plan::PeriodicCommit {
                    input: Box::new(plan),
                    limit: *limit,
                };
            }
        }
    }
    plan
}

fn plan_branch_with_input(
    clauses: &[Clause],
    mut plan: Plan,
    sequential: bool,
    transaction_imports: Option<&HashSet<String>>,
) -> Result<(Plan, Option<usize>), PlanError> {
    if let [Clause::QueryBlock(clauses)] = clauses {
        return plan_query_body_with_input(clauses, plan, transaction_imports);
    }
    let mut visible_bindings: HashSet<_> = crate::prune::output_columns(&plan);
    if !matches!(plan, Plan::Empty | Plan::SegmentInput { .. }) {
        plan = Plan::Next {
            input: Box::new(plan),
        };
    }
    let mut project = None;
    let mut return_columns = None;
    let mut sort: Option<Vec<SortKey>> = None;
    let mut skip: Option<Expr> = None;
    let mut limit: Option<Expr> = None;

    for clause in clauses {
        match clause {
            Clause::SchemaCommand(SchemaCommand::CreateIndex { label, properties }) => {
                plan = Plan::CreateIndex {
                    label: label.clone(),
                    properties: properties.clone(),
                };
            }
            Clause::AdminCommand(_) => return Err(PlanError::UnsupportedClause("administration")),
            Clause::SchemaCommand(
                SchemaCommand::CreateNamedIndex {
                    name,
                    variable,
                    label,
                    properties,
                    if_not_exists,
                    options,
                }
                | SchemaCommand::CreateRangeIndex {
                    name,
                    variable,
                    label,
                    properties,
                    if_not_exists,
                    options,
                },
            ) => {
                plan = Plan::CreateNamedIndex {
                    name: name.clone(),
                    variable: variable.clone(),
                    label: label.clone(),
                    properties: properties.clone(),
                    kind: IndexKind::Range,
                    if_not_exists: *if_not_exists,
                    options: options.clone(),
                };
            }
            Clause::SchemaCommand(SchemaCommand::DropNamedIndex {
                name,
                kind,
                if_exists,
            }) => {
                plan = Plan::DropNamedIndex {
                    name: name.clone(),
                    kind: *kind,
                    if_exists: *if_exists,
                };
            }
            Clause::SchemaCommand(SchemaCommand::CreateNamedNodeConstraint { .. }) => {
                if let Clause::SchemaCommand(SchemaCommand::CreateNamedNodeConstraint {
                    name,
                    variable,
                    label,
                    property,
                    mode,
                }) = clause
                {
                    plan = Plan::CreateNamedNodeConstraint {
                        name: name.clone(),
                        variable: variable.clone(),
                        label: label.clone(),
                        property: property.clone(),
                        mode: *mode,
                    };
                }
            }
            Clause::SchemaCommand(SchemaCommand::CreateNamedRelationshipConstraint { .. }) => {
                return Err(PlanError::UnsupportedClause(
                    "named relationship constraint",
                ));
            }
            Clause::SchemaCommand(SchemaCommand::DropNamedConstraint { name, if_exists }) => {
                plan = Plan::DropNamedConstraint {
                    name: name.clone(),
                    if_exists: *if_exists,
                };
            }
            Clause::SchemaCommand(SchemaCommand::CreateVectorIndex {
                name,
                variable,
                label,
                property,
                dimensions,
                similarity_function,
                if_not_exists,
                options,
            }) => {
                plan = Plan::CreateVectorIndex {
                    name: name.clone(),
                    variable: variable.clone(),
                    label: label.clone(),
                    property: property.clone(),
                    dimensions: *dimensions,
                    similarity_function: similarity_function.clone(),
                    if_not_exists: *if_not_exists,
                    options: options.clone(),
                };
            }
            Clause::SchemaCommand(
                command @ (SchemaCommand::CreateTextIndex {
                    name,
                    variable,
                    label,
                    property,
                    if_not_exists,
                    options,
                }
                | SchemaCommand::CreatePointIndex {
                    name,
                    variable,
                    label,
                    property,
                    if_not_exists,
                    options,
                }),
            ) => {
                let kind = if matches!(command, SchemaCommand::CreateTextIndex { .. }) {
                    IndexKind::Text
                } else {
                    IndexKind::Point
                };
                plan = Plan::CreateNamedIndex {
                    name: name.clone(),
                    variable: variable.clone(),
                    label: label.clone(),
                    properties: vec![property.clone()],
                    kind,
                    if_not_exists: *if_not_exists,
                    options: options.clone(),
                };
            }
            Clause::SchemaCommand(SchemaCommand::CreateFulltextIndex {
                name,
                variable,
                relationship_type,
                properties,
                if_not_exists,
                options,
            }) => {
                plan = Plan::CreateNamedIndex {
                    name: name.clone(),
                    variable: variable.clone(),
                    label: relationship_type.clone(),
                    properties: properties.clone(),
                    kind: IndexKind::Fulltext,
                    if_not_exists: *if_not_exists,
                    options: options.clone(),
                };
            }
            Clause::SchemaCommand(SchemaCommand::DropIndex { label, properties }) => {
                plan = Plan::DropIndex {
                    label: label.clone(),
                    properties: properties.clone(),
                };
            }
            Clause::SchemaCommand(SchemaCommand::CreateNodeConstraint {
                variable,
                label,
                expression,
                unique,
            }) => {
                plan = Plan::CreateNodeConstraint {
                    variable: variable.clone(),
                    label: label.clone(),
                    expression: expression.clone(),
                    unique: *unique,
                };
            }
            Clause::SchemaCommand(SchemaCommand::CreateRelationshipConstraint {
                variable,
                relationship_type,
                expression,
            }) => {
                plan = Plan::CreateRelationshipConstraint {
                    variable: variable.clone(),
                    relationship_type: relationship_type.clone(),
                    expression: expression.clone(),
                };
            }
            Clause::SchemaCommand(SchemaCommand::DropNodeConstraint {
                variable,
                label,
                expression,
                unique,
            }) => {
                plan = Plan::DropNodeConstraint {
                    variable: variable.clone(),
                    label: label.clone(),
                    expression: expression.clone(),
                    unique: *unique,
                };
            }
            Clause::SchemaCommand(SchemaCommand::DropRelationshipConstraint {
                variable,
                relationship_type,
                expression,
            }) => {
                plan = Plan::DropRelationshipConstraint {
                    variable: variable.clone(),
                    relationship_type: relationship_type.clone(),
                    expression: expression.clone(),
                };
            }
            Clause::Match(m) => {
                collect_match_bindings(m, &mut visible_bindings);
                let lowered = lower_match(m)?;
                if m.optional {
                    if matches!(plan, Plan::Empty) {
                        return Err(PlanError::OptionalMatchWithoutAnchor);
                    }
                    plan = Plan::Optional {
                        input: Box::new(plan),
                        optional: Box::new(lowered),
                    };
                } else {
                    plan = match plan {
                        Plan::Empty => lowered,
                        existing => Plan::Cartesian {
                            left: Box::new(existing),
                            right: Box::new(lowered),
                        },
                    };
                }
            }
            Clause::Where(e) => {
                plan = Plan::Filter {
                    input: Box::new(plan),
                    pred: e.clone(),
                };
            }
            Clause::Call(call) => {
                visible_bindings.extend(call.yields.iter().map(|item| item.binding().to_string()));
                plan = Plan::ProcedureCall {
                    input: Box::new(plan),
                    name: call.name.clone(),
                    arguments: call.arguments.clone(),
                    yields: call.yields.clone(),
                };
                if let Some(predicate) = &call.predicate {
                    plan = Plan::Filter {
                        input: Box::new(plan),
                        pred: predicate.clone(),
                    };
                }
            }
            Clause::LoadCsv(load_csv) => {
                visible_bindings.insert(load_csv.variable.clone());
                plan = Plan::LoadCsv {
                    input: Box::new(plan),
                    with_headers: load_csv.with_headers,
                    url: load_csv.url.clone(),
                    variable: load_csv.variable.clone(),
                    field_terminator: load_csv.field_terminator.clone(),
                };
            }
            Clause::With(r) => {
                let exprs = r
                    .items
                    .iter()
                    .map(|i| ProjectExpr {
                        expr: i.expr.clone(),
                        alias: i.alias.clone(),
                    })
                    .collect();
                plan = Plan::Project {
                    input: Box::new(plan),
                    include_existing: r.include_existing,
                    exprs,
                };
                if !r.include_existing {
                    visible_bindings.clear();
                }
                visible_bindings.extend(r.items.iter().filter_map(return_item_name));
                if r.distinct {
                    plan = Plan::Distinct {
                        input: Box::new(plan),
                    };
                }
            }
            Clause::Let(items) => {
                let exprs = items
                    .iter()
                    .map(|i| ProjectExpr {
                        expr: i.expr.clone(),
                        alias: i.alias.clone(),
                    })
                    .collect();
                plan = Plan::Project {
                    input: Box::new(plan),
                    include_existing: true,
                    exprs,
                };
                visible_bindings.extend(items.iter().filter_map(return_item_name));
            }
            Clause::Use(graph) => {
                plan = Plan::Use {
                    input: Box::new(plan),
                    graph: graph.clone(),
                };
            }
            Clause::When(when) => {
                let mut expected_columns = None;
                let mut expected_names = None;
                let mut expected_bindings = None;
                let branches = when
                    .branches
                    .iter()
                    .enumerate()
                    .map(|(index, branch)| {
                        plan_query_body_with_input(
                            &branch.clauses,
                            Plan::Empty,
                            transaction_imports,
                        )
                        .map(|(plan, columns)| {
                            let names = projection_names(&branch.clauses);
                            if (sequential || transaction_imports.is_some())
                                && index > 0
                                && expected_columns != columns
                            {
                                return Err(PlanError::ConditionalColumnCountMismatch {
                                    expected: expected_columns.unwrap_or(0),
                                    actual: columns.unwrap_or(0),
                                });
                            }
                            if let Some(expected) = expected_columns {
                                if Some(expected) != columns {
                                    return Err(PlanError::ConditionalColumnCountMismatch {
                                        expected,
                                        actual: columns.unwrap_or(0),
                                    });
                                }
                            } else {
                                expected_columns = columns;
                                expected_names = names.clone();
                            }
                            if let (Some(expected), Some(actual)) = (&expected_names, &names)
                                && expected.len() == actual.len()
                                && expected.iter().zip(actual).any(|(left, right)| {
                                    left.is_some() && right.is_some() && left != right
                                })
                            {
                                return Err(PlanError::ConditionalColumnNameMismatch);
                            }
                            if transaction_imports.is_some() && columns.is_some() {
                                let bindings = crate::prune::output_columns(&plan);
                                let expected =
                                    expected_bindings.get_or_insert_with(|| bindings.clone());
                                if *expected != bindings {
                                    return Err(PlanError::ConditionalColumnNameMismatch);
                                }
                            }
                            Ok((branch.predicate.clone(), Box::new(plan)))
                        })
                    })
                    .collect::<Result<Result<Vec<_>, _>, _>>()??;
                let else_branch = when
                    .else_branch
                    .as_ref()
                    .map(|clauses| {
                        plan_query_body_with_input(clauses, Plan::Empty, transaction_imports).map(
                            |(plan, columns)| {
                                let names = projection_names(clauses);
                                if (sequential || transaction_imports.is_some())
                                    && expected_columns != columns
                                {
                                    return Err(PlanError::ConditionalColumnCountMismatch {
                                        expected: expected_columns.unwrap_or(0),
                                        actual: columns.unwrap_or(0),
                                    });
                                }
                                if let (Some(expected), Some(actual)) = (expected_columns, columns)
                                    && expected != actual
                                {
                                    return Err(PlanError::ConditionalColumnCountMismatch {
                                        expected,
                                        actual,
                                    });
                                }
                                if let (Some(expected), Some(actual)) = (&expected_names, &names)
                                    && expected.len() == actual.len()
                                    && expected.iter().zip(actual).any(|(left, right)| {
                                        left.is_some() && right.is_some() && left != right
                                    })
                                {
                                    return Err(PlanError::ConditionalColumnNameMismatch);
                                }
                                if let Some(expected) = &expected_bindings
                                    && crate::prune::output_columns(&plan) != *expected
                                {
                                    return Err(PlanError::ConditionalColumnNameMismatch);
                                }
                                Ok(Box::new(plan))
                            },
                        )
                    })
                    .transpose()?
                    .transpose()?;
                plan = Plan::Conditional {
                    input: Box::new(plan),
                    branches,
                    else_branch,
                };
                visible_bindings = crate::prune::output_columns(&plan);
                return_columns = expected_columns;
            }
            Clause::Finish => {
                let input =
                    finish_projection(plan, project.take(), sort.take(), skip.take(), limit.take());
                plan = Plan::Finish {
                    input: Box::new(input),
                };
                visible_bindings.clear();
                return_columns = None;
            }
            Clause::Return(r) => {
                let mut include_existing = r.include_existing;
                let mut exprs: Vec<_> = r
                    .items
                    .iter()
                    .map(|item| ProjectExpr {
                        expr: item.expr.clone(),
                        alias: item.alias.clone(),
                    })
                    .collect();
                if let Some(imports) = transaction_imports {
                    let mut explicit_names = HashSet::new();
                    for item in &r.items {
                        let name =
                            return_item_name(item).ok_or(PlanError::UnnamedTransactionOutput)?;
                        if !explicit_names.insert(name.clone()) {
                            return Err(PlanError::TransactionOutputConflict(name));
                        }
                    }
                    if include_existing {
                        let mut columns: Vec<_> = visible_bindings.difference(imports).collect();
                        if columns.is_empty() {
                            return Err(PlanError::EmptyTransactionWildcard);
                        }
                        columns.sort();
                        let wildcard = columns
                            .into_iter()
                            .filter(|column| !explicit_names.contains(*column))
                            .map(|column| ProjectExpr {
                                expr: Expr::Variable(column.clone()),
                                alias: None,
                            });
                        exprs.splice(..0, wildcard);
                        include_existing = false;
                    }
                }
                return_columns = Some(
                    exprs.len()
                        + if include_existing {
                            visible_bindings.len()
                        } else {
                            0
                        },
                );
                project = Some((include_existing, r.distinct, exprs));
                visible_bindings.extend(r.items.iter().filter_map(return_item_name));
            }
            Clause::OrderBy(items) => {
                sort = Some(
                    items
                        .iter()
                        .map(|i| SortKey {
                            expr: i.expr.clone(),
                            desc: i.desc,
                        })
                        .collect(),
                );
            }
            Clause::Skip(e) => skip = Some(e.clone()),
            Clause::Limit(e) => limit = Some(e.clone()),
            Clause::Create(create) => {
                for pattern in &create.patterns {
                    collect_pattern_bindings(pattern, &mut visible_bindings);
                }
                plan = Plan::Create {
                    input: Box::new(plan),
                    unique: create.unique,
                    patterns: create.patterns.clone(),
                };
            }
            Clause::Insert(insert) => {
                for pattern in &insert.patterns {
                    collect_pattern_bindings(pattern, &mut visible_bindings);
                }
                plan = Plan::Insert {
                    input: Box::new(plan),
                    patterns: insert.patterns.clone(),
                };
            }
            Clause::Replace(replace) => {
                for pattern in &replace.patterns {
                    collect_pattern_bindings(pattern, &mut visible_bindings);
                }
                plan = Plan::Replace {
                    input: Box::new(plan),
                    patterns: replace.patterns.clone(),
                };
            }
            Clause::Subquery(clauses) => {
                let (subplan, columns) = plan_call_body(clauses, None)?;
                if columns.is_some() && subquery_body(clauses).0.is_some() {
                    visible_bindings.extend(crate::prune::output_columns(&subplan));
                }
                plan = Plan::Subquery {
                    input: Box::new(plan),
                    subquery: Box::new(subplan),
                };
            }
            Clause::OptionalSubquery(clauses) => {
                let (subplan, columns) = plan_call_body(clauses, None)?;
                if columns.is_some() && subquery_body(clauses).0.is_some() {
                    visible_bindings.extend(crate::prune::output_columns(&subplan));
                }
                plan = Plan::Optional {
                    input: Box::new(plan),
                    optional: Box::new(subplan),
                };
            }
            Clause::SubqueryInTransactions {
                clauses,
                concurrent,
                batch_size,
                batch_size_parameter,
                concurrency,
                concurrency_parameter,
                on_error,
                status_variable,
                disjoint,
            } => {
                let imports = match subquery_body(clauses).0 {
                    Some(SubqueryImports::Named(names)) => names.iter().cloned().collect(),
                    Some(SubqueryImports::All) => visible_bindings.clone(),
                    None => HashSet::new(),
                };
                let (subplan, columns) = plan_call_body(clauses, Some(&imports))?;
                let returns_rows = columns.is_some();
                let mut output = if returns_rows {
                    crate::prune::output_columns(&subplan)
                } else {
                    HashSet::new()
                };
                if let Some(status) = status_variable
                    && !output.insert(status.clone())
                {
                    return Err(PlanError::TransactionOutputConflict(status.clone()));
                }
                if let Some(column) = output.intersection(&visible_bindings).min() {
                    return Err(PlanError::TransactionOutputConflict(column.clone()));
                }
                visible_bindings.extend(output);
                plan = Plan::SubqueryInTransactions {
                    input: Box::new(plan),
                    subquery: Box::new(subplan),
                    returns_rows,
                    concurrent: *concurrent,
                    batch_size: *batch_size,
                    batch_size_parameter: batch_size_parameter.clone(),
                    concurrency: *concurrency,
                    concurrency_parameter: concurrency_parameter.clone(),
                    on_error: on_error.clone(),
                    status_variable: status_variable.clone(),
                    disjoint: disjoint.clone(),
                };
            }
            Clause::Merge(merge) => {
                collect_pattern_bindings(&merge.pattern, &mut visible_bindings);
                plan = Plan::Merge {
                    input: Box::new(plan),
                    pattern: merge.pattern.clone(),
                    actions: merge.actions.clone(),
                };
            }
            Clause::Set(set) => {
                plan = Plan::Set {
                    input: Box::new(plan),
                    items: set.items.clone(),
                };
            }
            Clause::Remove(remove) => {
                plan = Plan::Remove {
                    input: Box::new(plan),
                    items: remove.items.clone(),
                };
            }
            Clause::Delete(delete) => {
                plan = Plan::Delete {
                    input: Box::new(plan),
                    detach: delete.detach,
                    expressions: delete.expressions.clone(),
                };
            }
            Clause::Unwind(unwind) => {
                visible_bindings.insert(unwind.alias.clone());
                plan = Plan::Unwind {
                    input: Box::new(plan),
                    expression: unwind.expr.clone(),
                    alias: unwind.alias.clone(),
                };
            }
            Clause::Foreach(foreach) => {
                let (updates, _) = plan_query_body(&foreach.clauses)?;
                plan = Plan::Foreach {
                    input: Box::new(plan),
                    variable: foreach.variable.clone(),
                    expression: foreach.expression.clone(),
                    updates: Box::new(updates),
                };
            }
            Clause::Start(start) => {
                visible_bindings.extend(start.points.iter().map(|point| point.variable.clone()));
                plan = Plan::Start {
                    input: Box::new(plan),
                    points: start.points.clone(),
                    predicate: start.predicate.clone(),
                };
            }
            Clause::Next | Clause::Union(_) | Clause::QueryBlock(_) | Clause::SubqueryScope(_) => {
                unreachable!("query composition is handled before branch planning")
            }
        }
    }

    Ok((
        finish_projection(plan, project, sort, skip, limit),
        return_columns,
    ))
}

fn finish_projection(
    mut plan: Plan,
    project: Option<(bool, bool, Vec<ProjectExpr>)>,
    sort: Option<Vec<SortKey>>,
    skip: Option<Expr>,
    limit: Option<Expr>,
) -> Plan {
    if let Some((include_existing, distinct, exprs)) = project {
        plan = Plan::Project {
            input: Box::new(plan),
            include_existing,
            exprs,
        };
        if distinct {
            plan = Plan::Distinct {
                input: Box::new(plan),
            };
        }
    }
    if let Some(keys) = sort {
        plan = Plan::Sort {
            input: Box::new(plan),
            keys,
        };
    }
    if let Some(count) = skip {
        plan = Plan::Skip {
            input: Box::new(plan),
            count,
        };
    }
    if let Some(count) = limit {
        plan = Plan::Limit {
            input: Box::new(plan),
            count,
        };
    }

    plan
}

fn collect_match_bindings(clause: &MatchClause, bindings: &mut std::collections::HashSet<String>) {
    for pattern in &clause.patterns {
        collect_pattern_bindings(pattern, bindings);
    }
}

fn collect_pattern_bindings(pattern: &Pattern, bindings: &mut std::collections::HashSet<String>) {
    bindings.extend(pattern.path_variable.iter().cloned());
    bindings.extend(pattern.anchor.var.iter().cloned());
    for chain in &pattern.chain {
        bindings.extend(chain.rel.var.iter().cloned());
        bindings.extend(chain.node.var.iter().cloned());
    }
}

fn return_item_name(item: &ReturnItem) -> Option<String> {
    item.alias.clone().or_else(|| match &item.expr {
        Expr::Variable(variable) => Some(variable.clone()),
        _ => None,
    })
}

fn projection_names(clauses: &[Clause]) -> Option<Vec<Option<String>>> {
    let projection = match terminal_clause(final_query_branches(clauses).next()?)? {
        Clause::Return(return_clause) | Clause::With(return_clause) => return_clause,
        Clause::QueryBlock(clauses) => return projection_names(clauses),
        _ => return None,
    };
    Some(projection.items.iter().map(return_item_name).collect())
}

fn lower_match(m: &MatchClause) -> Result<Plan, PlanError> {
    if m.patterns.is_empty() {
        return Err(PlanError::EmptyQuery);
    }
    let mut iter = m.patterns.iter();
    let first = iter.next().expect("non-empty patterns");
    let mut combined = lower_pattern(first);
    for pattern in iter {
        combined = Plan::Cartesian {
            left: Box::new(combined),
            right: Box::new(lower_pattern(pattern)),
        };
    }
    for hint in &m.hints {
        combined = Plan::PlannerHint {
            input: Box::new(combined),
            hint: hint.clone(),
        };
    }
    Ok(combined)
}

fn lower_pattern(pattern: &Pattern) -> Plan {
    let mut synth = Synth::default();

    // Anchor: synthesize a binding only if it has properties but no var.
    let anchor_var = effective_var(
        &pattern.anchor.var,
        &pattern.anchor.properties,
        pattern.anchor.property_map.is_some(),
        "node",
        &mut synth,
    );
    let mut current = Plan::Scan {
        var: anchor_var.clone(),
        label: pattern.anchor.labels.first().cloned(),
    };
    if let Some(filter) = pattern_property_filter(&anchor_var, &pattern.anchor.properties) {
        current = Plan::Filter {
            input: Box::new(current),
            pred: filter,
        };
    }
    if let (Some(variable), Some(map)) = (&anchor_var, &pattern.anchor.property_map) {
        current = Plan::PropertyMapFilter {
            input: Box::new(current),
            variable: variable.clone(),
            map: map.clone(),
        };
    }
    let mut head = anchor_var;

    for chain in &pattern.chain {
        let rel_var = effective_var(
            &chain.rel.var,
            &chain.rel.properties,
            chain.rel.property_map.is_some(),
            "rel",
            &mut synth,
        );
        let dst_var = effective_var(
            &chain.node.var,
            &chain.node.properties,
            chain.node.property_map.is_some(),
            "node",
            &mut synth,
        );

        current = Plan::Expand {
            input: Box::new(current),
            src: head.clone(),
            rel_var: rel_var.clone(),
            rel_types: chain.rel.types.clone(),
            range: chain.rel.range,
            direction: chain.rel.direction,
            dst: dst_var.clone(),
            dst_label: chain.node.labels.first().cloned(),
        };
        if let Some(filter) = pattern_property_filter(&rel_var, &chain.rel.properties) {
            current = Plan::Filter {
                input: Box::new(current),
                pred: filter,
            };
        }
        if let (Some(variable), Some(map)) = (&rel_var, &chain.rel.property_map) {
            current = Plan::PropertyMapFilter {
                input: Box::new(current),
                variable: variable.clone(),
                map: map.clone(),
            };
        }
        if let Some(filter) = pattern_property_filter(&dst_var, &chain.node.properties) {
            current = Plan::Filter {
                input: Box::new(current),
                pred: filter,
            };
        }
        if let (Some(variable), Some(map)) = (&dst_var, &chain.node.property_map) {
            current = Plan::PropertyMapFilter {
                input: Box::new(current),
                variable: variable.clone(),
                map: map.clone(),
            };
        }
        head = dst_var;
    }
    current = match pattern.shortest {
        Some(mode) => Plan::ShortestPath {
            input: Box::new(current),
            all: matches!(mode, ShortestPathMode::All),
        },
        None => current,
    };
    match &pattern.path_variable {
        Some(variable) => Plan::NamedPath {
            input: Box::new(current),
            variable: variable.clone(),
        },
        None => current,
    }
}

/// Counter for synthesized binding names, scoped to one `lower_pattern` call.
#[derive(Default)]
struct Synth {
    next: usize,
}

impl Synth {
    fn fresh(&mut self, prefix: &str) -> String {
        let name = format!("__{prefix}_{}", self.next);
        self.next += 1;
        name
    }
}

/// Returns the variable name to use for a pattern element. If the user
/// supplied a name, use it. Otherwise, if the element has properties
/// that need a binding to attach a filter to, synthesize one
/// (`__node_0`, `__rel_1`, etc.). If neither, return `None` and let
/// the operator be unbound.
fn effective_var(
    user_var: &Option<String>,
    properties: &[(String, Expr)],
    has_property_map: bool,
    prefix: &str,
    synth: &mut Synth,
) -> Option<String> {
    if let Some(v) = user_var {
        return Some(v.clone());
    }
    if properties.is_empty() && !has_property_map {
        return None;
    }
    Some(synth.fresh(prefix))
}

/// Desugar a pattern's `{key: value}` block into a single AND-chain
/// filter predicate of the form `var.key = value AND ...`.
/// Returns `None` when the pattern is unbound (no var to attach to)
/// or has no properties.
fn pattern_property_filter(var: &Option<String>, props: &[(String, Expr)]) -> Option<Expr> {
    if props.is_empty() {
        return None;
    }
    let var_name = var.as_ref()?;
    let mut iter = props.iter();
    let first = iter.next()?;
    let mut acc = property_eq(var_name, &first.0, &first.1);
    for (k, v) in iter {
        acc = Expr::Binary {
            op: BinOp::And,
            lhs: Box::new(acc),
            rhs: Box::new(property_eq(var_name, k, v)),
        };
    }
    Some(acc)
}

fn property_eq(var: &str, key: &str, value: &Expr) -> Expr {
    Expr::Binary {
        op: BinOp::Eq,
        lhs: Box::new(Expr::Property {
            base: Box::new(Expr::Variable(var.to_string())),
            key: key.to_string(),
        }),
        rhs: Box::new(value.clone()),
    }
}

// --- pretty-printing -------------------------------------------------------

impl fmt::Display for Plan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_plan(self, f, 0, true)
    }
}

fn write_plan(plan: &Plan, f: &mut fmt::Formatter<'_>, depth: usize, root: bool) -> fmt::Result {
    let indent = "    ".repeat(depth.saturating_sub(1));
    let lead = if root { "" } else { "└── " };
    write!(f, "{indent}{lead}")?;
    match plan {
        Plan::Empty => writeln!(f, "Empty")?,
        Plan::SegmentInput { columns } => writeln!(f, "SegmentInput {{ columns: {columns:?} }}")?,
        Plan::NextUnion { input, union } => {
            writeln!(f, "NextUnion")?;
            write_plan(input, f, depth + 1, false)?;
            write_plan(union, f, depth + 1, false)?;
        }
        Plan::Scan { var, label } => writeln!(
            f,
            "Scan {{ var: {}, label: {} }}",
            opt_str(var.as_deref()),
            opt_str(label.as_deref()),
        )?,
        Plan::Expand {
            input,
            src,
            rel_var,
            rel_types,
            range,
            direction,
            dst,
            dst_label,
        } => {
            writeln!(
                f,
                "Expand {{ src: {}, rel: {}, types: [{}], range: {}, dir: {}, dst: {}, dst_label: {} }}",
                opt_str(src.as_deref()),
                opt_str(rel_var.as_deref()),
                rel_types.join(", "),
                range_str(*range),
                direction_str(*direction),
                opt_str(dst.as_deref()),
                opt_str(dst_label.as_deref()),
            )?;
            write_plan(input, f, depth + 1, false)?;
        }
        Plan::Filter { input, pred } => {
            writeln!(f, "Filter {{ pred: {pred:?} }}")?;
            write_plan(input, f, depth + 1, false)?;
        }
        Plan::PropertyMapFilter {
            input,
            variable,
            map,
        } => {
            writeln!(
                f,
                "PropertyMapFilter {{ variable: {variable}, map: {map:?} }}"
            )?;
            write_plan(input, f, depth + 1, false)?;
        }
        Plan::Project {
            input,
            include_existing,
            exprs,
        } => {
            let mut parts = Vec::new();
            if *include_existing {
                parts.push("*".to_string());
            }
            parts.extend(exprs.iter().map(|e| match &e.alias {
                Some(a) => format!("{:?} AS {a}", e.expr),
                None => format!("{:?}", e.expr),
            }));
            writeln!(f, "Project {{ exprs: [{}] }}", parts.join(", "))?;
            write_plan(input, f, depth + 1, false)?;
        }
        Plan::Sort { input, keys } => {
            let parts: Vec<String> = keys
                .iter()
                .map(|k| format!("{:?} {}", k.expr, if k.desc { "DESC" } else { "ASC" }))
                .collect();
            writeln!(f, "Sort {{ keys: [{}] }}", parts.join(", "))?;
            write_plan(input, f, depth + 1, false)?;
        }
        Plan::Skip { input, count } => {
            writeln!(f, "Skip {{ count: {count:?} }}")?;
            write_plan(input, f, depth + 1, false)?;
        }
        Plan::Limit { input, count } => {
            writeln!(f, "Limit {{ count: {count:?} }}")?;
            write_plan(input, f, depth + 1, false)?;
        }
        Plan::Cartesian { left, right } => {
            writeln!(f, "Cartesian")?;
            write_plan(left, f, depth + 1, false)?;
            write_plan(right, f, depth + 1, false)?;
        }
        Plan::Optional { input, optional } => {
            writeln!(f, "Optional")?;
            write_plan(input, f, depth + 1, false)?;
            write_plan(optional, f, depth + 1, false)?;
        }
        Plan::ShortestPath { input, all } => {
            writeln!(f, "ShortestPath {{ all: {all} }}")?;
            write_plan(input, f, depth + 1, false)?;
        }
        Plan::NamedPath { input, variable } => {
            writeln!(f, "NamedPath {{ variable: {variable} }}")?;
            write_plan(input, f, depth + 1, false)?;
        }
        Plan::PlannerHint { input, hint } => {
            writeln!(f, "PlannerHint {{ hint: {hint:?} }}")?;
            write_plan(input, f, depth + 1, false)?;
        }
        Plan::ProcedureCall {
            input,
            name,
            arguments,
            yields,
        } => {
            let yield_names = yields
                .iter()
                .map(|item| match &item.alias {
                    Some(alias) => format!("{} AS {alias}", item.field),
                    None => item.field.clone(),
                })
                .collect::<Vec<_>>()
                .join(", ");
            writeln!(
                f,
                "ProcedureCall {{ name: {name}, args: {arguments:?}, yield: [{yield_names}] }}"
            )?;
            write_plan(input, f, depth + 1, false)?;
        }
        Plan::LoadCsv {
            input,
            with_headers,
            url,
            variable,
            field_terminator,
        } => {
            writeln!(
                f,
                "LoadCsv {{ with_headers: {with_headers}, url: {url:?}, variable: {variable}, field_terminator: {} }}",
                field_terminator.as_deref().unwrap_or("_")
            )?;
            write_plan(input, f, depth + 1, false)?;
        }
        Plan::Create {
            input,
            unique,
            patterns,
        } => {
            writeln!(
                f,
                "Create {{ unique: {unique}, patterns: {} }}",
                patterns.len()
            )?;
            write_plan(input, f, depth + 1, false)?;
        }
        Plan::Merge {
            input,
            pattern: _,
            actions,
        } => {
            writeln!(f, "Merge {{ actions: {} }}", actions.len())?;
            write_plan(input, f, depth + 1, false)?;
        }
        Plan::Set { input, items } => {
            writeln!(f, "Set {{ items: {} }}", items.len())?;
            write_plan(input, f, depth + 1, false)?;
        }
        Plan::Remove { input, items } => {
            writeln!(f, "Remove {{ items: {} }}", items.len())?;
            write_plan(input, f, depth + 1, false)?;
        }
        Plan::Delete {
            input,
            detach,
            expressions,
        } => {
            writeln!(
                f,
                "Delete {{ detach: {detach}, expressions: {} }}",
                expressions.len()
            )?;
            write_plan(input, f, depth + 1, false)?;
        }
        Plan::Unwind {
            input,
            expression,
            alias,
        } => {
            writeln!(f, "Unwind {{ expression: {expression:?}, alias: {alias} }}")?;
            write_plan(input, f, depth + 1, false)?;
        }
        Plan::Foreach {
            input,
            variable,
            expression,
            updates,
        } => {
            writeln!(
                f,
                "Foreach {{ variable: {variable}, expression: {expression:?} }}"
            )?;
            write_plan(input, f, depth + 1, false)?;
            write_plan(updates, f, depth + 1, false)?;
        }
        Plan::Start {
            input,
            points,
            predicate,
        } => {
            writeln!(
                f,
                "Start {{ points: {}, predicate: {} }}",
                points.len(),
                predicate.is_some()
            )?;
            write_plan(input, f, depth + 1, false)?;
        }
        Plan::CreateIndex { label, properties } => {
            writeln!(
                f,
                "CreateIndex {{ label: {label}, properties: [{}] }}",
                properties.join(", ")
            )?;
        }
        Plan::DropIndex { label, properties } => {
            writeln!(
                f,
                "DropIndex {{ label: {label}, properties: [{}] }}",
                properties.join(", ")
            )?;
        }
        Plan::CreateNodeConstraint {
            variable,
            label,
            expression,
            unique,
        } => {
            writeln!(
                f,
                "CreateNodeConstraint {{ variable: {variable}, label: {label}, expression: {expression:?}, unique: {unique} }}"
            )?;
        }
        Plan::CreateRelationshipConstraint {
            variable,
            relationship_type,
            expression,
        } => {
            writeln!(
                f,
                "CreateRelationshipConstraint {{ variable: {variable}, relationship_type: {relationship_type}, expression: {expression:?} }}"
            )?;
        }
        Plan::DropNodeConstraint {
            variable,
            label,
            expression,
            unique,
        } => {
            writeln!(
                f,
                "DropNodeConstraint {{ variable: {variable}, label: {label}, expression: {expression:?}, unique: {unique} }}"
            )?;
        }
        Plan::DropRelationshipConstraint {
            variable,
            relationship_type,
            expression,
        } => {
            writeln!(
                f,
                "DropRelationshipConstraint {{ variable: {variable}, relationship_type: {relationship_type}, expression: {expression:?} }}"
            )?;
        }
        Plan::PeriodicCommit { input, limit } => {
            writeln!(
                f,
                "PeriodicCommit {{ limit: {} }}",
                limit.map_or_else(|| "_".into(), |value| value.to_string())
            )?;
            write_plan(input, f, depth + 1, false)?;
        }
        Plan::Explain { input } => {
            writeln!(f, "Explain")?;
            write_plan(input, f, depth + 1, false)?;
        }
        Plan::Profile { input } => {
            writeln!(f, "Profile")?;
            write_plan(input, f, depth + 1, false)?;
        }
        Plan::Distinct { input } => {
            writeln!(f, "Distinct")?;
            write_plan(input, f, depth + 1, false)?;
        }
        Plan::Union { left, right, all } => {
            writeln!(f, "Union {{ all: {all} }}")?;
            write_plan(left, f, depth + 1, false)?;
            write_plan(right, f, depth + 1, false)?;
        }
        Plan::Conditional {
            input,
            branches,
            else_branch,
        } => {
            writeln!(f, "Conditional")?;
            write_plan(input, f, depth + 1, false)?;
            for (predicate, branch) in branches {
                writeln!(
                    f,
                    "{}WHEN {{ pred: {predicate:?} }}",
                    "    ".repeat(depth + 1)
                )?;
                write_plan(branch, f, depth + 2, false)?;
            }
            if let Some(branch) = else_branch {
                writeln!(f, "{}ELSE", "    ".repeat(depth + 1))?;
                write_plan(branch, f, depth + 2, false)?;
            }
        }
        Plan::SubqueryScope { input, imports } => {
            writeln!(f, "SubqueryScope {{ imports: {imports:?} }}")?;
            write_plan(input, f, depth + 1, false)?;
        }
        Plan::Subquery { input, subquery } => {
            writeln!(f, "Subquery")?;
            write_plan(subquery, f, depth + 1, false)?;
            write_plan(input, f, depth + 1, false)?;
        }
        Plan::SubqueryInTransactions {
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
        } => {
            writeln!(
                f,
                "SubqueryInTransactions {{ returns_rows: {returns_rows}, concurrent: {concurrent}, batch_size: {batch_size:?}, batch_size_parameter: {batch_size_parameter:?}, concurrency: {concurrency:?}, concurrency_parameter: {concurrency_parameter:?}, on_error: {on_error:?}, status_variable: {status_variable:?}, disjoint: {disjoint:?} }}"
            )?;
            write_plan(subquery, f, depth + 1, false)?;
            write_plan(input, f, depth + 1, false)?;
        }
        Plan::Use { input, graph } => {
            writeln!(f, "Use {{ graph: {graph:?} }}")?;
            write_plan(input, f, depth + 1, false)?;
        }
        Plan::Next { input } => {
            writeln!(f, "Next")?;
            write_plan(input, f, depth + 1, false)?;
        }
        Plan::Finish { input } => {
            writeln!(f, "Finish")?;
            write_plan(input, f, depth + 1, false)?;
        }
        Plan::CreateNamedIndex {
            name,
            variable,
            label,
            properties,
            kind,
            if_not_exists,
            options,
        } => writeln!(
            f,
            "CreateNamedIndex {{ name: {name}, variable: {variable}, label: {label}, properties: {properties:?}, kind: {kind:?}, if_not_exists: {if_not_exists}, options: {options:?} }}"
        )?,
        Plan::Insert { input, patterns } => {
            writeln!(f, "Insert {{ patterns: {} }}", patterns.len())?;
            write_plan(input, f, depth + 1, false)?;
        }
        Plan::Replace { input, patterns } => {
            writeln!(f, "Replace {{ patterns: {} }}", patterns.len())?;
            write_plan(input, f, depth + 1, false)?;
        }
        Plan::CreateVectorIndex {
            name,
            variable,
            label,
            property,
            dimensions,
            similarity_function,
            if_not_exists,
            options,
        } => writeln!(
            f,
            "CreateVectorIndex {{ name: {name}, variable: {variable}, label: {label}, property: {property}, dimensions: {dimensions:?}, similarity_function: {similarity_function:?}, if_not_exists: {if_not_exists}, options: {options:?} }}"
        )?,
        Plan::CreateNamedNodeConstraint {
            name,
            variable,
            label,
            property,
            mode,
        } => writeln!(
            f,
            "CreateNamedNodeConstraint {{ name: {name}, variable: {variable}, label: {label}, property: {property}, mode: {mode:?} }}"
        )?,
        Plan::DropNamedConstraint { name, if_exists } => writeln!(
            f,
            "DropNamedConstraint {{ name: {name}, if_exists: {if_exists} }}"
        )?,
        Plan::DropNamedIndex {
            name,
            kind,
            if_exists,
        } => writeln!(
            f,
            "DropNamedIndex {{ name: {name}, kind: {kind:?}, if_exists: {if_exists} }}"
        )?,
    }
    Ok(())
}

fn opt_str(s: Option<&str>) -> String {
    match s {
        Some(v) => v.to_string(),
        None => "_".to_string(),
    }
}

fn range_str(range: Option<RelationshipRange>) -> String {
    let Some(range) = range else {
        return "_".into();
    };
    match (range.start, range.end) {
        (None, None) => "*".into(),
        (Some(start), Some(end)) if start == end => format!("*{start}"),
        (start, end) => format!(
            "*{}..{}",
            start.map_or_else(String::new, |value| value.to_string()),
            end.map_or_else(String::new, |value| value.to_string())
        ),
    }
}

fn direction_str(d: Direction) -> &'static str {
    match d {
        Direction::Outgoing => "->",
        Direction::Incoming => "<-",
        Direction::Undirected => "--",
    }
}
