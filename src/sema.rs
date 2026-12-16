//! Semantic analysis: variable binding and scope checking.
//!
//! v0.3 scope is intentionally narrow:
//!
//! 1. Walk every `MATCH` / `OPTIONAL MATCH` clause, collect every
//!    variable name introduced by node patterns and relationship
//!    detail brackets. The collected set is the binding scope of the
//!    query.
//! 2. Walk every expression in `WHERE` / `RETURN` / `ORDER BY` /
//!    `LIMIT` / `SKIP` and check that every `Expr::Variable` resolves
//!    to either a binding or a parameter (which is always external).
//! 3. Also flag references to labels and relationship types against
//!    an optional `Schema` - but only when the user provides one.
//!    Without a schema, the analyzer is silent on labels.
//!
//! Expression types are inferred conservatively: values whose type depends on
//! runtime parameters or schema metadata remain [`CypherType::Any`].

use std::collections::{HashMap, HashSet};

use crate::ast::*;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CypherType {
    Any,
    Null,
    Boolean,
    Integer,
    Float,
    String,
    List(Box<CypherType>),
    Map,
    Node,
    Relationship,
    Path,
    Point,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FunctionSignature {
    pub arguments: Vec<CypherType>,
    pub variadic: bool,
    pub result: CypherType,
}

struct ScopedSchema<'a, S: ?Sized> {
    base: &'a S,
    variables: &'a HashMap<String, CypherType>,
}

impl<S: Schema + ?Sized> Schema for ScopedSchema<'_, S> {
    fn has_label(&self, label: &str) -> bool {
        self.base.has_label(label)
    }

    fn has_rel_type(&self, rel_type: &str) -> bool {
        self.base.has_rel_type(rel_type)
    }

    fn variable_type(&self, variable: &str) -> Option<CypherType> {
        self.variables
            .get(variable)
            .cloned()
            .or_else(|| self.base.variable_type(variable))
    }

    fn property_type(&self, variable: Option<&str>, property: &str) -> Option<CypherType> {
        self.base.property_type(variable, property)
    }

    fn parameter_type(&self, parameter: &str) -> Option<CypherType> {
        self.base.parameter_type(parameter)
    }

    fn function_signature(&self, name: &str) -> Option<FunctionSignature> {
        self.base.function_signature(name)
    }

    fn function_signatures(&self, name: &str) -> Vec<FunctionSignature> {
        self.base.function_signatures(name)
    }
}

impl CypherType {
    fn is_numeric(&self) -> bool {
        matches!(self, Self::Any | Self::Integer | Self::Float)
    }

    fn accepts(&self, actual: &Self) -> bool {
        self == actual
            || matches!(self, Self::Any)
            || matches!(actual, Self::Any | Self::Null)
            || matches!((self, actual), (Self::List(expected), Self::List(actual)) if expected.accepts(actual))
    }
}

impl std::fmt::Display for CypherType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Any => f.write_str("ANY"),
            Self::Null => f.write_str("NULL"),
            Self::Boolean => f.write_str("BOOLEAN"),
            Self::Integer => f.write_str("INTEGER"),
            Self::Float => f.write_str("FLOAT"),
            Self::String => f.write_str("STRING"),
            Self::List(item) => write!(f, "LIST<{item}>"),
            Self::Map => f.write_str("MAP"),
            Self::Node => f.write_str("NODE"),
            Self::Relationship => f.write_str("RELATIONSHIP"),
            Self::Path => f.write_str("PATH"),
            Self::Point => f.write_str("POINT"),
        }
    }
}

/// User-supplied metadata about the data the query will run against.
/// All methods default to "permissive" (everything is valid) so callers
/// can opt in to validation field-by-field.
pub trait Schema {
    fn has_label(&self, _label: &str) -> bool {
        true
    }
    fn has_rel_type(&self, _rel_type: &str) -> bool {
        true
    }

    fn variable_type(&self, _variable: &str) -> Option<CypherType> {
        None
    }

    fn property_type(&self, _variable: Option<&str>, _property: &str) -> Option<CypherType> {
        None
    }

    fn parameter_type(&self, _parameter: &str) -> Option<CypherType> {
        None
    }

    fn function_signature(&self, _name: &str) -> Option<FunctionSignature> {
        None
    }

    fn function_signatures(&self, name: &str) -> Vec<FunctionSignature> {
        self.function_signature(name).into_iter().collect()
    }
}

/// Schema impl that approves every label and rel-type. Used as the
/// default so analysis never fails on label/rel-type checks unless a
/// caller opts in to a stricter `Schema`.
pub struct PermissiveSchema;
impl Schema for PermissiveSchema {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SemSeverity {
    Error,
    Warning,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemIssue {
    pub severity: SemSeverity,
    pub code: &'static str,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AnalysisReport {
    /// Variable names introduced by MATCH/OPTIONAL MATCH patterns.
    pub bindings: HashSet<String>,
    pub issues: Vec<SemIssue>,
}

impl AnalysisReport {
    pub fn errors(&self) -> impl Iterator<Item = &SemIssue> {
        self.issues
            .iter()
            .filter(|i| matches!(i.severity, SemSeverity::Error))
    }

    pub fn has_errors(&self) -> bool {
        self.errors().next().is_some()
    }
}

/// Analyze a parsed query. Uses [`PermissiveSchema`] which approves
/// every label and rel-type. For schema-aware validation, call
/// [`analyze_with`] and pass your own `Schema`.
pub fn analyze(query: &Query) -> AnalysisReport {
    analyze_with(query, &PermissiveSchema)
}

/// Analyze a parsed query against `schema`.
pub fn analyze_with<S: Schema + ?Sized>(query: &Query, schema: &S) -> AnalysisReport {
    let mut report = AnalysisReport::default();

    for clauses in query.statements() {
        analyze_statement(clauses, schema, &mut report);
    }

    report
}

fn analyze_statement<S: Schema + ?Sized>(
    clauses: &[Clause],
    schema: &S,
    report: &mut AnalysisReport,
) {
    report
        .bindings
        .extend(check_query_segments(clauses, HashSet::new(), false, schema, &mut report.issues).0);
}

fn check_query_segments<S: Schema + ?Sized>(
    clauses: &[Clause],
    mut incoming: HashSet<String>,
    preserve_outer_bindings: bool,
    schema: &S,
    issues: &mut Vec<SemIssue>,
) -> (HashSet<String>, HashMap<String, CypherType>) {
    let mut all_bindings = HashSet::new();
    let mut types: HashMap<_, _> = incoming
        .iter()
        .map(|name| {
            (
                name.clone(),
                schema.variable_type(name).unwrap_or(CypherType::Any),
            )
        })
        .collect();
    let outer_types = if preserve_outer_bindings {
        types.clone()
    } else {
        HashMap::new()
    };
    let mut segments = clauses
        .split(|clause| matches!(clause, Clause::Next))
        .peekable();
    while let Some(segment) = segments.next() {
        let has_next = segments.peek().is_some();
        let mut exported_types = None::<HashMap<String, CypherType>>;
        for branch in segment.split(|clause| matches!(clause, Clause::Union(_))) {
            let mut bindings = incoming.clone();
            let mut types = types.clone();
            collect_bindings(branch, &mut bindings);
            let mut projection = None;
            for clause in branch {
                let scoped = ScopedSchema {
                    base: schema,
                    variables: &types,
                };
                let insert_bindings;
                let clause_bindings = if matches!(clause, Clause::Insert(_)) {
                    insert_bindings = types.keys().cloned().collect();
                    &insert_bindings
                } else {
                    &bindings
                };
                let transaction_outputs =
                    check_clause(clause, clause_bindings, &scoped as &dyn Schema, issues);
                if let Some(outputs) = transaction_outputs {
                    bindings.extend(outputs.keys().cloned());
                    if matches!(clause, Clause::QueryBlock(_)) {
                        types = outputs;
                    } else {
                        types.extend(outputs);
                    }
                }
                if let Clause::Return(return_clause) = clause {
                    projection = Some(return_clause);
                    if has_next {
                        bindings.extend(return_clause.items.iter().filter_map(return_item_name));
                    }
                }
                let snapshot = types.clone();
                let update_schema = ScopedSchema {
                    base: schema,
                    variables: &snapshot,
                };
                update_type_bindings(clause, &update_schema, &mut types);
            }
            if let Some(projection) = projection {
                let snapshot = types.clone();
                let scoped = ScopedSchema {
                    base: schema,
                    variables: &snapshot,
                };
                project_types(projection, &scoped, &mut types);
                let projected_names: HashSet<_> = projection
                    .items
                    .iter()
                    .filter_map(return_item_name)
                    .collect();
                types.retain(|name, _| bindings.contains(name) || projected_names.contains(name));
            } else if let Some(Clause::When(when)) = branch.last() {
                types.clear();
                let names = when
                    .branches
                    .iter()
                    .map(|branch| branch.clauses.as_slice())
                    .chain(when.else_branch.as_deref())
                    .find_map(subquery_output_names);
                for name in names.into_iter().flatten().flatten() {
                    types.insert(name.clone(), CypherType::Any);
                    if has_next {
                        bindings.insert(name);
                    }
                }
            } else if !matches!(branch, [Clause::QueryBlock(_)]) {
                types.clear();
            }
            if has_next {
                for (name, ty) in &outer_types {
                    types.entry(name.clone()).or_insert_with(|| ty.clone());
                }
            }
            all_bindings.extend(bindings);
            if let Some(exported) = &mut exported_types {
                exported.retain(|name, ty| match types.get(name) {
                    Some(other) => {
                        if ty != other {
                            *ty = CypherType::Any;
                        }
                        true
                    }
                    None => false,
                });
            } else {
                exported_types = Some(types);
            }
        }
        if let Some(exported) = exported_types {
            incoming = exported.keys().cloned().collect();
            types = exported;
        }
    }
    (all_bindings, types)
}

fn update_type_bindings<S: Schema + ?Sized>(
    clause: &Clause,
    schema: &S,
    types: &mut HashMap<String, CypherType>,
) {
    match clause {
        Clause::Match(m) => {
            for pattern in &m.patterns {
                add_pattern_types(pattern, types);
            }
        }
        Clause::Create(c) => {
            for pattern in &c.patterns {
                add_pattern_types(pattern, types);
            }
        }
        Clause::Insert(c) => {
            for pattern in &c.patterns {
                add_pattern_types(pattern, types);
            }
        }
        Clause::Replace(c) => {
            for pattern in &c.patterns {
                add_pattern_types(pattern, types);
            }
        }
        Clause::Subquery(clauses) => {
            for nested in clauses {
                update_type_bindings(nested, schema, types);
            }
        }
        Clause::OptionalSubquery(clauses) => {
            for nested in clauses {
                update_type_bindings(nested, schema, types);
            }
        }
        Clause::Merge(m) => add_pattern_types(&m.pattern, types),
        Clause::Start(start) => {
            for point in &start.points {
                types.insert(
                    point.variable.clone(),
                    match point.entity {
                        StartEntity::Node => CypherType::Node,
                        StartEntity::Relationship => CypherType::Relationship,
                    },
                );
            }
        }
        Clause::Unwind(unwind) => {
            let item = list_item_type(&infer_expression_type_with(&unwind.expr, schema));
            types.insert(unwind.alias.clone(), item);
        }
        Clause::LoadCsv(load_csv) => {
            types.insert(load_csv.variable.clone(), CypherType::Map);
        }
        Clause::Call(call) => {
            for item in &call.yields {
                types.insert(item.binding().to_string(), CypherType::Any);
            }
        }
        Clause::With(with) => {
            project_types(with, schema, types);
        }
        Clause::Let(items) => {
            for item in items {
                if let Some(name) = return_item_name(item) {
                    types.insert(name, infer_expression_type_with(&item.expr, schema));
                }
            }
        }
        _ => {}
    }
}

fn project_types<S: Schema + ?Sized>(
    projection: &ReturnClause,
    schema: &S,
    types: &mut HashMap<String, CypherType>,
) {
    if !projection.include_existing {
        types.clear();
    }
    for item in &projection.items {
        if let Some(name) = return_item_name(item) {
            types.insert(name, infer_expression_type_with(&item.expr, schema));
        }
    }
}

fn add_pattern_types(pattern: &Pattern, types: &mut HashMap<String, CypherType>) {
    if let Some(path) = &pattern.path_variable {
        types.insert(path.clone(), CypherType::Path);
    }
    if let Some(variable) = &pattern.anchor.var {
        types.insert(variable.clone(), CypherType::Node);
    }
    for chain in &pattern.chain {
        if let Some(variable) = &chain.rel.var {
            types.insert(variable.clone(), CypherType::Relationship);
        }
        if let Some(variable) = &chain.node.var {
            types.insert(variable.clone(), CypherType::Node);
        }
    }
}

fn return_item_name(item: &ReturnItem) -> Option<String> {
    item.alias.clone().or_else(|| match &item.expr {
        Expr::Variable(variable) => Some(variable.clone()),
        _ => None,
    })
}

fn list_item_type(ty: &CypherType) -> CypherType {
    match ty {
        CypherType::List(item) => item.as_ref().clone(),
        _ => CypherType::Any,
    }
}

fn infer_builtin_overload_result<S: Schema + ?Sized>(
    name: &str,
    arguments: &FunctionArguments,
    schema: &S,
) -> CypherType {
    let signatures = builtin_function_signatures(name);
    let FunctionArguments::Expressions(arguments) = arguments else {
        return unify_types(signatures.into_iter().map(|signature| signature.result));
    };
    let actual = arguments
        .iter()
        .map(|argument| infer_expression_type_with(argument, schema))
        .collect::<Vec<_>>();
    let result = unify_types(
        signatures
            .iter()
            .filter(|signature| {
                signature_accepts_arity(signature, actual.len())
                    && actual.iter().enumerate().all(|(index, actual)| {
                        signature_argument(signature, index)
                            .is_some_and(|expected| expected.accepts(actual))
                    })
            })
            .map(|signature| signature.result.clone()),
    );
    if result == CypherType::Null {
        CypherType::Any
    } else {
        result
    }
}

fn collect_bindings(clauses: &[Clause], out: &mut HashSet<String>) {
    for clause in clauses {
        match clause {
            Clause::SchemaCommand(_) => {}
            Clause::Match(m) => {
                for p in &m.patterns {
                    add_pattern_bindings(p, out);
                }
            }
            Clause::Create(c) => {
                for p in &c.patterns {
                    add_pattern_bindings(p, out);
                }
            }
            Clause::Insert(c) => {
                for p in &c.patterns {
                    add_pattern_bindings(p, out);
                }
            }
            Clause::Replace(c) => {
                for p in &c.patterns {
                    add_pattern_bindings(p, out);
                }
            }
            Clause::Subquery(_)
            | Clause::OptionalSubquery(_)
            | Clause::SubqueryInTransactions { .. } => {}
            Clause::Merge(m) => add_pattern_bindings(&m.pattern, out),
            Clause::Unwind(u) => {
                out.insert(u.alias.clone());
            }
            Clause::LoadCsv(load_csv) => {
                out.insert(load_csv.variable.clone());
            }
            Clause::Start(start) => {
                out.extend(start.points.iter().map(|point| point.variable.clone()));
            }
            Clause::Call(call) => {
                out.extend(call.yields.iter().map(|item| item.binding().to_string()));
            }
            Clause::With(w) => {
                for item in &w.items {
                    if let Some(alias) = &item.alias {
                        out.insert(alias.clone());
                    }
                }
            }
            Clause::Let(items) => {
                for item in items {
                    if let Some(alias) = &item.alias {
                        out.insert(alias.clone());
                    }
                }
            }
            Clause::Union(_) => {}
            _ => {}
        }
    }
}

/// Validate the columns exposed by a subquery.  A subquery's final
/// projection forms its public interface, so duplicate names are ambiguous
/// for callers even when the expressions themselves are valid.
fn check_subquery_outputs(clauses: &[Clause], issues: &mut Vec<SemIssue>) {
    for branch in final_query_branches(clauses) {
        let Some(projection) = projection_names(branch) else {
            continue;
        };
        let mut names = HashSet::new();
        for name in projection.into_iter().flatten() {
            if !names.insert(name.clone()) {
                issues.push(SemIssue {
                    severity: SemSeverity::Error,
                    code: "DUPLICATE_SUBQUERY_OUTPUT",
                    message: format!("subquery exposes duplicate output column `{name}`"),
                });
            }
        }
    }
}

fn subquery_output_names(clauses: &[Clause]) -> Option<Vec<Option<String>>> {
    projection_names(final_query_branches(clauses).next()?)
}

fn check_transaction_output_names(clauses: &[Clause], issues: &mut Vec<SemIssue>) {
    for branch in final_query_branches(clauses) {
        match terminal_clause(branch) {
            Some(Clause::Return(projection)) => {
                if projection
                    .items
                    .iter()
                    .any(|item| return_item_name(item).is_none())
                {
                    issues.push(SemIssue {
                        severity: SemSeverity::Error,
                        code: "UNNAMED_TRANSACTION_OUTPUT",
                        message: "RETURN expressions in a transaction subquery must use AS to name the output".into(),
                    });
                }
            }
            Some(Clause::QueryBlock(body)) => check_transaction_output_names(body, issues),
            Some(Clause::When(when)) => {
                for branch in &when.branches {
                    check_transaction_output_names(&branch.clauses, issues);
                }
                if let Some(body) = &when.else_branch {
                    check_transaction_output_names(body, issues);
                }
            }
            _ => {}
        }
    }
}

fn projection_names(branch: &[Clause]) -> Option<Vec<Option<String>>> {
    let projection = match terminal_clause(branch)? {
        Clause::Return(projection) | Clause::With(projection) => projection,
        Clause::QueryBlock(clauses) => return subquery_output_names(clauses),
        _ => return None,
    };
    Some(projection.items.iter().map(return_item_name).collect())
}

fn check_conditional_output_names(
    branches: &[&[Clause]],
    else_branch: Option<&[Clause]>,
    issues: &mut Vec<SemIssue>,
) {
    let mut projections = branches
        .iter()
        .filter_map(|clauses| subquery_output_names(clauses));
    let Some(expected) = projections.next() else {
        return;
    };
    for actual in projections.chain(else_branch.into_iter().filter_map(subquery_output_names)) {
        if expected.len() == actual.len()
            && expected
                .iter()
                .zip(actual.iter())
                .any(|(left, right)| left.is_some() && right.is_some() && left != right)
        {
            issues.push(SemIssue {
                severity: SemSeverity::Error,
                code: "CONDITIONAL_OUTPUT_NAME_MISMATCH",
                message: "WHEN branches expose different output column names".into(),
            });
            return;
        }
    }
}

fn add_pattern_bindings(pattern: &Pattern, out: &mut HashSet<String>) {
    if let Some(variable) = &pattern.path_variable {
        out.insert(variable.clone());
    }
    add_node_binding(&pattern.anchor, out);
    for chain in &pattern.chain {
        add_rel_binding(&chain.rel, out);
        add_node_binding(&chain.node, out);
    }
}

fn add_node_binding(n: &NodePattern, out: &mut HashSet<String>) {
    if let Some(v) = &n.var {
        out.insert(v.clone());
    }
}

fn add_rel_binding(r: &RelPattern, out: &mut HashSet<String>) {
    if let Some(v) = &r.var {
        out.insert(v.clone());
    }
}

fn subquery_bindings(
    scope: Option<&SubqueryImports>,
    outer: &HashSet<String>,
    issues: &mut Vec<SemIssue>,
) -> HashSet<String> {
    match scope {
        Some(SubqueryImports::Named(names)) => names
            .iter()
            .filter(|name| {
                if outer.contains(*name) {
                    true
                } else {
                    issues.push(SemIssue {
                        severity: SemSeverity::Error,
                        code: "unbound-variable",
                        message: format!("CALL imports undefined variable `{name}`"),
                    });
                    false
                }
            })
            .cloned()
            .collect(),
        _ => outer.clone(),
    }
}

fn check_subquery<S: Schema + ?Sized>(
    clauses: &[Clause],
    bindings: &HashSet<String>,
    schema: &S,
    issues: &mut Vec<SemIssue>,
) -> Option<HashMap<String, CypherType>> {
    let (scope, clauses) = subquery_body(clauses);
    let bindings = subquery_bindings(scope, bindings, issues);
    check_subquery_outputs(clauses, issues);
    if scope.is_some() {
        return Some(check_query_segments(clauses, bindings, true, schema, issues).1);
    }
    if clauses.iter().any(|clause| {
        matches!(
            clause,
            Clause::Next
                | Clause::Union(_)
                | Clause::SubqueryInTransactions { .. }
                | Clause::Insert(_)
        )
    }) {
        check_query_segments(clauses, bindings, false, schema, issues);
    } else {
        let mut nested_bindings = bindings;
        collect_bindings(clauses, &mut nested_bindings);
        for clause in clauses {
            check_clause(clause, &nested_bindings, schema, issues);
        }
    }
    None
}

pub(crate) fn check_show_yields(
    kind: AdminCommandKind,
    database_target: Option<&ShowDatabaseTarget>,
    role_options: Option<ShowRoleOptions>,
    privilege_options: Option<&ShowPrivilegeOptions>,
    yield_all: bool,
    yields: &[YieldItem],
) -> Result<(), SemIssue> {
    let issue = |code, message: &str| SemIssue {
        severity: SemSeverity::Error,
        code,
        message: message.into(),
    };
    if yield_all && !yields.is_empty() {
        return Err(issue(
            "INVALID_SHOW_YIELD",
            "SHOW YIELD * cannot be combined with explicit columns",
        ));
    }
    if yields.iter().any(|item| {
        !show_columns(kind, database_target, role_options, privilege_options, true)
            .any(|column| column == item.field)
    }) {
        return Err(issue(
            "UNKNOWN_SHOW_YIELD_COLUMN",
            "SHOW YIELD: unknown result column",
        ));
    }
    let mut bindings = HashSet::new();
    if yields.iter().any(|item| !bindings.insert(item.binding())) {
        return Err(issue(
            "DUPLICATE_SHOW_YIELD_BINDING",
            "SHOW YIELD: duplicate result column binding",
        ));
    }
    Ok(())
}

fn is_aggregate_call(expr: &Expr) -> bool {
    let Expr::FunctionCall { name, .. } = expr else {
        return false;
    };
    matches!(
        name.to_ascii_lowercase().as_str(),
        "avg"
            | "collect"
            | "collect_list"
            | "count"
            | "max"
            | "min"
            | "sum"
            | "percentilecont"
            | "percentiledisc"
            | "percentile_cont"
            | "percentile_disc"
            | "stdev"
            | "stdevp"
            | "stdev_samp"
            | "stdev_pop"
    )
}

fn show_columns(
    kind: AdminCommandKind,
    database_target: Option<&ShowDatabaseTarget>,
    role_options: Option<ShowRoleOptions>,
    privilege_options: Option<&ShowPrivilegeOptions>,
    extended: bool,
) -> impl Iterator<Item = &'static str> {
    let omit_database_flags = matches!(
        database_target,
        Some(ShowDatabaseTarget::Default | ShowDatabaseTarget::Home)
    );
    let privilege_commands = privilege_options.is_some_and(|options| options.as_commands);
    let user_privileges = matches!(
        privilege_options.and_then(|options| options.subject.as_ref()),
        Some(ShowPrivilegeSubject::User(_))
    );
    kind.result_columns().iter().copied().filter(move |column| {
        if matches!(
            kind,
            AdminCommandKind::Users
                | AdminCommandKind::UsersWithAuth
                | AdminCommandKind::CurrentUser
        ) {
            return extended || *column != "tags";
        }
        if kind == AdminCommandKind::Roles {
            let options = role_options.unwrap_or_default();
            return match *column {
                "role" => extended || !options.as_commands,
                "member" => options.details == Some(ShowRoleDetails::Users),
                "authRule" => options.details == Some(ShowRoleDetails::AuthRules),
                "command" => options.as_commands,
                _ => false,
            };
        }
        if kind == AdminCommandKind::Aliases {
            return extended || !matches!(*column, "driver" | "properties" | "defaultLanguage");
        }
        if kind == AdminCommandKind::Settings {
            return extended
                || matches!(
                    *column,
                    "name" | "value" | "isDynamic" | "defaultValue" | "description"
                );
        }
        if kind == AdminCommandKind::Functions {
            return extended || matches!(*column, "name" | "category" | "description");
        }
        if kind == AdminCommandKind::Indexes {
            return extended
                || !matches!(
                    *column,
                    "trackedSince" | "options" | "failureMessage" | "createStatement"
                );
        }
        if kind == AdminCommandKind::Constraints {
            return extended
                || !matches!(*column, "classification" | "options" | "createStatement");
        }
        if kind == AdminCommandKind::Procedures {
            return extended
                || matches!(*column, "name" | "description" | "mode" | "worksOnSystem");
        }
        if kind == AdminCommandKind::Privileges {
            return if privilege_commands {
                *column == "command"
                    || (*column == "immutable" && extended)
                    || (*column == "users" && user_privileges)
            } else {
                match *column {
                    "command" | "users" => false,
                    "user" => user_privileges,
                    _ => true,
                }
            };
        }
        if kind != AdminCommandKind::Databases {
            return true;
        }
        if omit_database_flags && matches!(*column, "default" | "home") {
            return false;
        }
        extended
            || matches!(
                *column,
                "name"
                    | "type"
                    | "aliases"
                    | "access"
                    | "address"
                    | "role"
                    | "writer"
                    | "requestedStatus"
                    | "currentStatus"
                    | "statusMessage"
                    | "default"
                    | "home"
                    | "constituents"
            )
    })
}

pub(crate) fn show_result_columns(
    kind: AdminCommandKind,
    database_target: Option<&ShowDatabaseTarget>,
    role_options: Option<ShowRoleOptions>,
    privilege_options: Option<&ShowPrivilegeOptions>,
    yield_all: bool,
    yields: &[YieldItem],
) -> HashSet<String> {
    if yields.is_empty() {
        show_columns(
            kind,
            database_target,
            role_options,
            privilege_options,
            yield_all,
        )
        .map(str::to_owned)
        .collect()
    } else {
        yields.iter().map(|item| item.binding().into()).collect()
    }
}

fn check_database_parameter(
    name: &str,
    schema: &(impl Schema + ?Sized),
    issues: &mut Vec<SemIssue>,
) {
    if let Some(ty) = schema.parameter_type(name) {
        if !matches!(ty, CypherType::String | CypherType::Any) {
            push_type_error("database name", "STRING", &ty.to_string(), issues);
        }
    }
}

// Normalize a copy used for structural comparison. Keep the original spelling for
// schema function lookup and for the AST delivered to the backend.
fn normalize_expression_functions(expr: &mut Expr) {
    let normalize = normalize_expression_functions;
    match expr {
        Expr::FunctionCall {
            name, arguments, ..
        } => {
            if !name.contains('.') {
                name.make_ascii_lowercase();
            }
            if let FunctionArguments::Expressions(arguments) = arguments {
                arguments.iter_mut().for_each(normalize);
            }
        }
        Expr::List(items)
        | Expr::ComparisonChain {
            arguments: items, ..
        } => {
            items.iter_mut().for_each(normalize);
        }
        Expr::Map(entries) => entries.iter_mut().for_each(|(_, value)| normalize(value)),
        Expr::Property { base, .. }
        | Expr::LabelPredicate {
            expression: base, ..
        }
        | Expr::Unary { operand: base, .. } => normalize(base),
        Expr::Subscript { base, index }
        | Expr::Binary {
            lhs: base,
            rhs: index,
            ..
        } => {
            normalize(base);
            normalize(index);
        }
        Expr::Slice { base, start, end } => {
            normalize(base);
            start.iter_mut().chain(end).for_each(|expr| normalize(expr));
        }
        Expr::MapProjection { base, items } => {
            normalize(base);
            for item in items {
                if let MapProjectionItem::Literal { value, .. } = item {
                    normalize(value);
                }
            }
        }
        Expr::ListComprehension {
            source,
            predicate,
            projection,
            ..
        } => {
            normalize(source);
            predicate
                .iter_mut()
                .chain(projection)
                .for_each(|expr| normalize(expr));
        }
        Expr::CollectionPredicate {
            source, predicate, ..
        }
        | Expr::Filter {
            source, predicate, ..
        }
        | Expr::Extract {
            source,
            projection: predicate,
            ..
        } => {
            normalize(source);
            predicate.iter_mut().for_each(|expr| normalize(expr));
        }
        Expr::Reduce {
            initial,
            source,
            expression,
            ..
        } => {
            normalize(initial);
            normalize(source);
            expression.iter_mut().for_each(|expr| normalize(expr));
        }
        Expr::Case {
            operand,
            alternatives,
            else_expr,
        } => {
            operand
                .iter_mut()
                .chain(else_expr)
                .for_each(|expr| normalize(expr));
            for alternative in alternatives {
                normalize(&mut alternative.when);
                normalize(&mut alternative.then);
            }
        }
        Expr::PatternComprehension {
            pattern,
            predicate,
            projection,
            ..
        } => {
            normalize_pattern_functions(pattern);
            predicate.iter_mut().for_each(|expr| normalize(expr));
            normalize(projection);
        }
        Expr::PatternExpression { pattern } => normalize_pattern_functions(pattern),
        // A subquery owns a separate clause tree. Keep its structural equality.
        Expr::Subquery { .. } | Expr::Literal(_) | Expr::Variable(_) | Expr::Param(_) => {}
    }
}

fn normalize_pattern_functions(pattern: &mut Pattern) {
    let normalize = |properties: &mut [(String, Expr)], property_map: &mut Option<Expr>| {
        for (_, value) in properties {
            normalize_expression_functions(value);
        }
        property_map
            .iter_mut()
            .for_each(normalize_expression_functions);
    };
    normalize(
        &mut pattern.anchor.properties,
        &mut pattern.anchor.property_map,
    );
    for chain in &mut pattern.chain {
        normalize(&mut chain.rel.properties, &mut chain.rel.property_map);
        normalize(&mut chain.node.properties, &mut chain.node.property_map);
    }
}

pub(crate) fn check_show_projection<S: Schema + ?Sized>(
    projection: Option<&ReturnClause>,
    input: &HashSet<String>,
    schema: &S,
    issues: &mut Vec<SemIssue>,
) -> bool {
    let mut aggregates = false;
    if let Some(projection) = projection {
        for item in &projection.items {
            check_expr_with(&item.expr, input, schema, issues, &mut |expr, _| {
                aggregates |= is_aggregate_call(expr);
                false
            });
        }
    }
    aggregates
}

pub(crate) fn check_show_order_by<S: Schema + ?Sized>(
    projection: Option<&ReturnClause>,
    aggregates: bool,
    order_by: &[OrderItem],
    input: &HashSet<String>,
    schema: &S,
    issues: &mut Vec<SemIssue>,
) {
    if order_by.is_empty() {
        return;
    }
    let Some(projection) = projection else {
        for item in order_by {
            check_expr_with(&item.expr, input, schema, issues, &mut |expr, issues| {
                if !is_aggregate_call(expr) {
                    return false;
                }
                issues.push(SemIssue {
                    severity: SemSeverity::Error,
                    code: "INVALID_SHOW_ORDER_AGGREGATION",
                    message: "SHOW ORDER BY cannot aggregate in the YIELD scope".into(),
                });
                true
            });
        }
        return;
    };
    let mut projected_types = HashMap::new();
    project_types(projection, schema, &mut projected_types);
    let restricted = projection.distinct || aggregates;
    let mut bindings = if restricted && !projection.include_existing {
        HashSet::new()
    } else {
        input.clone()
    };
    bindings.extend(projected_types.keys().cloned());
    let sort_schema = ScopedSchema {
        base: schema,
        variables: &projected_types,
    };
    let projected_expressions = if restricted {
        projection
            .items
            .iter()
            .map(|item| {
                let mut expr = item.expr.clone();
                normalize_expression_functions(&mut expr);
                expr
            })
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    for item in order_by {
        check_expr_with(
            &item.expr,
            &bindings,
            &sort_schema as &dyn Schema,
            issues,
            &mut |expr, issues| {
                if projected_expressions.iter().any(|projected| {
                    std::mem::discriminant(projected) == std::mem::discriminant(expr)
                }) {
                    let mut normalized = expr.clone();
                    normalize_expression_functions(&mut normalized);
                    if projected_expressions.contains(&normalized) {
                        // The projection has checked this expression in its input scope.
                        return true;
                    }
                }
                if is_aggregate_call(expr) {
                    issues.push(SemIssue {
                        severity: SemSeverity::Error,
                        code: "INVALID_SHOW_ORDER_AGGREGATION",
                        message: if aggregates {
                            "SHOW ORDER BY must reuse a projected aggregation".into()
                        } else {
                            "SHOW ORDER BY cannot aggregate without an aggregating RETURN".into()
                        },
                    });
                    return true;
                }
                false
            },
        );
    }
}

fn check_show_paging<S: Schema + ?Sized>(
    skip: Option<&Expr>,
    limit: Option<&Expr>,
    schema: &S,
    issues: &mut Vec<SemIssue>,
) {
    let no_variables = HashSet::new();
    for (value, context) in [(skip, "SHOW SKIP"), (limit, "SHOW LIMIT")] {
        if let Some(value) = value {
            check_expr(value, &no_variables, schema, issues);
            expect_type_with(value, &CypherType::Integer, context, schema, issues);
            if numeric_literal(value).is_some_and(|value| value < 0.0) {
                issues.push(SemIssue {
                    severity: SemSeverity::Error,
                    code: "INVALID_SHOW_PAGE_SIZE",
                    message: format!("{context} requires a non-negative integer"),
                });
            }
        }
    }
}

fn check_string_targets<S: Schema + ?Sized>(
    targets: &[Expr],
    (item_context, list_context): (&str, &str),
    bindings: &HashSet<String>,
    schema: &S,
    issues: &mut Vec<SemIssue>,
) {
    for target in targets {
        check_expr(target, bindings, schema, issues);
        if let Expr::List(items) = target {
            for item in items {
                let ty = infer_expression_type_with(item, schema);
                if !matches!(ty, CypherType::String | CypherType::Any) {
                    push_type_error(item_context, "STRING", &ty.to_string(), issues);
                }
            }
        } else {
            let ty = infer_expression_type_with(target, schema);
            let valid = match &ty {
                CypherType::String | CypherType::Any => true,
                CypherType::List(item) => {
                    matches!(item.as_ref(), CypherType::String | CypherType::Any)
                }
                _ => false,
            };
            if !valid {
                push_type_error(
                    list_context,
                    "STRING or LIST<STRING>",
                    &ty.to_string(),
                    issues,
                );
            }
        }
    }
}

fn check_clause<S: Schema + ?Sized>(
    clause: &Clause,
    bindings: &HashSet<String>,
    schema: &S,
    issues: &mut Vec<SemIssue>,
) -> Option<HashMap<String, CypherType>> {
    match clause {
        Clause::SchemaCommand(command) => check_schema_command(command, schema, issues),
        Clause::AdminCommand(AdminCommand::ShowWithYield {
            kind,
            database_target,
            alias_target,
            transaction_targets,
            setting_targets,
            function_category,
            index_type,
            constraint_filter,
            role_options,
            privilege_options,
            executable_by,
            yield_all,
            yields,
            yield_page,
            predicate,
            projection,
            order_by,
            skip,
            limit,
        }) => {
            if let Err(issue) = check_show_yields(
                *kind,
                database_target.as_ref(),
                *role_options,
                privilege_options.as_ref(),
                *yield_all,
                yields,
            ) {
                issues.push(issue);
            }
            if let Some(target) = database_target {
                if *kind != AdminCommandKind::Databases {
                    issues.push(SemIssue {
                        severity: SemSeverity::Error,
                        code: "INVALID_SHOW_DATABASE_TARGET",
                        message: "a database selector requires SHOW DATABASE".into(),
                    });
                }
                match target {
                    ShowDatabaseTarget::Parameter(name) => {
                        check_database_parameter(name, schema, issues)
                    }
                    ShowDatabaseTarget::Name(parts) if parts.is_empty() => issues.push(SemIssue {
                        severity: SemSeverity::Error,
                        code: "INVALID_SHOW_DATABASE_TARGET",
                        message: "missing SHOW DATABASE name".into(),
                    }),
                    _ => {}
                }
            }
            if let Some(target) = alias_target {
                if *kind != AdminCommandKind::Aliases {
                    issues.push(SemIssue {
                        severity: SemSeverity::Error,
                        code: "INVALID_SHOW_ALIAS_TARGET",
                        message: "an alias selector requires SHOW ALIAS".into(),
                    });
                }
                match target {
                    DatabaseTarget::Parameter(name) => {
                        check_database_parameter(name, schema, issues)
                    }
                    DatabaseTarget::Qualified(parts) if parts.len() < 2 => issues.push(SemIssue {
                        severity: SemSeverity::Error,
                        code: "INVALID_SHOW_ALIAS_TARGET",
                        message: "a qualified alias name requires at least two components".into(),
                    }),
                    _ => {}
                }
            }
            check_string_targets(
                transaction_targets,
                ("transaction ID", "transaction IDs"),
                bindings,
                schema,
                issues,
            );
            if !setting_targets.is_empty() && *kind != AdminCommandKind::Settings {
                issues.push(SemIssue {
                    severity: SemSeverity::Error,
                    code: "INVALID_SHOW_SETTING_TARGET",
                    message: "setting names require SHOW SETTINGS".into(),
                });
            }
            if (function_category.is_some() && *kind != AdminCommandKind::Functions)
                || (executable_by.is_some()
                    && !matches!(
                        kind,
                        AdminCommandKind::Functions | AdminCommandKind::Procedures
                    ))
            {
                issues.push(SemIssue {
                    severity: SemSeverity::Error,
                    code: "INVALID_SHOW_ROUTINE_FILTER",
                    message: "routine filter does not apply to this SHOW command".into(),
                });
            }
            if index_type.is_some() && *kind != AdminCommandKind::Indexes {
                issues.push(SemIssue {
                    severity: SemSeverity::Error,
                    code: "INVALID_SHOW_INDEX_TYPE",
                    message: "an index type filter requires SHOW INDEXES".into(),
                });
            }
            if constraint_filter.is_some() && *kind != AdminCommandKind::Constraints {
                issues.push(SemIssue {
                    severity: SemSeverity::Error,
                    code: "INVALID_SHOW_CONSTRAINT_FILTER",
                    message: "a constraint filter requires SHOW CONSTRAINTS".into(),
                });
            }
            if role_options.is_some() && *kind != AdminCommandKind::Roles {
                issues.push(SemIssue {
                    severity: SemSeverity::Error,
                    code: "INVALID_SHOW_ROLE_OPTIONS",
                    message: "role options require SHOW ROLES".into(),
                });
            }
            if let Some(options) = privilege_options {
                if *kind != AdminCommandKind::Privileges
                    || (options.all && options.subject.is_some())
                    || (options.as_revoke_commands && !options.as_commands)
                    || matches!(&options.subject, Some(ShowPrivilegeSubject::Role(names)) if names.is_empty())
                {
                    issues.push(SemIssue {
                        severity: SemSeverity::Error,
                        code: "INVALID_SHOW_PRIVILEGE_OPTIONS",
                        message: "invalid scope or output options for SHOW PRIVILEGES".into(),
                    });
                }
                if let Some(ShowPrivilegeSubject::Role(names) | ShowPrivilegeSubject::User(names)) =
                    &options.subject
                {
                    for name in names {
                        if let DatabaseTarget::Parameter(parameter) = name {
                            check_database_parameter(parameter, schema, issues);
                        }
                    }
                }
            }
            check_string_targets(
                setting_targets,
                ("setting name", "setting names"),
                bindings,
                schema,
                issues,
            );
            let mut result_bindings = bindings.clone();
            result_bindings.extend(show_result_columns(
                *kind,
                database_target.as_ref(),
                *role_options,
                privilege_options.as_ref(),
                *yield_all,
                yields,
            ));
            let mut yield_bindings = result_bindings.clone();
            yield_bindings.extend(yields.iter().map(|item| item.field.clone()));
            if let Some(page) = yield_page {
                if !*yield_all && yields.is_empty() {
                    issues.push(SemIssue {
                        severity: SemSeverity::Error,
                        code: "MISSING_SHOW_YIELD",
                        message: "SHOW YIELD pagination requires YIELD columns".into(),
                    });
                }
                check_show_order_by(None, false, &page.order_by, &yield_bindings, schema, issues);
                check_show_paging(page.skip.as_ref(), page.limit.as_ref(), schema, issues);
            }
            if let Some(predicate) = predicate {
                check_expr(predicate, &yield_bindings, schema, issues);
                expect_type_with(
                    predicate,
                    &CypherType::Boolean,
                    "SHOW WHERE",
                    schema,
                    issues,
                );
            }
            let aggregates =
                check_show_projection(projection.as_ref(), &result_bindings, schema, issues);
            check_show_order_by(
                projection.as_ref(),
                aggregates,
                order_by,
                if projection.is_some() {
                    &result_bindings
                } else {
                    &yield_bindings
                },
                schema,
                issues,
            );
            check_show_paging(skip.as_ref(), limit.as_ref(), schema, issues);
        }
        Clause::AdminCommand(AdminCommand::TerminateTransactions) => {
            issues.push(SemIssue {
                severity: SemSeverity::Error,
                code: "MISSING_TRANSACTION_TARGET",
                message: "TERMINATE TRANSACTIONS requires a transaction ID".into(),
            });
        }
        Clause::AdminCommand(AdminCommand::TerminateTransactionsById { targets }) => {
            if targets.is_empty() {
                issues.push(SemIssue {
                    severity: SemSeverity::Error,
                    code: "MISSING_TRANSACTION_TARGET",
                    message: "TERMINATE TRANSACTIONS requires a transaction ID".into(),
                });
            }
            check_string_targets(
                targets,
                ("transaction ID", "transaction IDs"),
                bindings,
                schema,
                issues,
            );
        }
        Clause::AdminCommand(AdminCommand::DatabaseLifecycle {
            operation,
            target,
            wait,
        }) => {
            if let DatabaseTarget::Parameter(name) = target {
                check_database_parameter(name, schema, issues);
            }
            if matches!(wait, Some(DatabaseWait::Wait { seconds: Some(seconds) }) if *seconds < 0) {
                issues.push(SemIssue {
                    severity: SemSeverity::Error,
                    code: "INVALID_DATABASE_WAIT",
                    message: "database WAIT requires a non-negative number of seconds".into(),
                });
            }
            match operation {
                DatabaseOperation::CreateWithOptions(options) => {
                    check_database_create_options(options, schema, issues);
                }
                DatabaseOperation::Alter { changes, .. } => {
                    check_database_alter_changes(changes, schema, issues);
                }
                _ => {}
            }
        }
        Clause::AdminCommand(AdminCommand::LocalAlias { name, operation }) => {
            if let DatabaseTarget::Parameter(name) = name {
                check_database_parameter(name, schema, issues);
            }
            let (target, properties, invalid) = match operation.as_ref() {
                LocalAliasOperation::Create {
                    target,
                    properties,
                    if_not_exists,
                    or_replace,
                } => (
                    Some(target),
                    properties.as_ref(),
                    *if_not_exists && *or_replace,
                ),
                LocalAliasOperation::Alter {
                    target, properties, ..
                } => (
                    target.as_ref(),
                    properties.as_ref(),
                    target.is_none() && properties.is_none(),
                ),
                LocalAliasOperation::Drop { .. } => (None, None, false),
            };
            if invalid {
                issues.push(SemIssue {
                    severity: SemSeverity::Error,
                    code: "INVALID_LOCAL_ALIAS_OPERATION",
                    message: "local alias operation has conflicting modifiers or lacks changes"
                        .into(),
                });
            }
            if let Some(DatabaseTarget::Parameter(name)) = target {
                check_database_parameter(name, schema, issues);
            }
            if let Some(properties) = properties {
                if !matches!(properties, Expr::Map(_) | Expr::Param(_)) {
                    issues.push(SemIssue {
                        severity: SemSeverity::Error,
                        code: "INVALID_ALIAS_PROPERTIES",
                        message: "alias PROPERTIES requires a map literal or parameter".into(),
                    });
                }
                check_expr(properties, &HashSet::new(), schema, issues);
                expect_type_with(
                    properties,
                    &CypherType::Map,
                    "alias PROPERTIES",
                    schema,
                    issues,
                );
            }
        }
        Clause::AdminCommand(_) => {}
        Clause::Match(m) => {
            for p in &m.patterns {
                check_pattern(p, bindings, schema, issues);
            }
            for hint in &m.hints {
                check_match_hint(hint, bindings, schema, issues);
            }
        }
        Clause::Create(c) => {
            for p in &c.patterns {
                check_pattern(p, bindings, schema, issues);
            }
        }
        Clause::Insert(c) => {
            check_insert_patterns(&c.patterns, bindings, schema, issues);
        }
        Clause::Replace(c) => {
            for pattern in &c.patterns {
                check_pattern(pattern, bindings, schema, issues);
            }
        }
        Clause::QueryBlock(clauses) => {
            return Some(check_query_segments(clauses, bindings.clone(), false, schema, issues).1);
        }
        Clause::Subquery(clauses) | Clause::OptionalSubquery(clauses) => {
            return check_subquery(clauses, bindings, schema, issues);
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
            for (parameter, context) in [
                (batch_size_parameter, "transaction batch size"),
                (concurrency_parameter, "transaction concurrency"),
            ] {
                if let Some(actual) = parameter
                    .as_deref()
                    .and_then(|name| schema.parameter_type(name))
                {
                    if !matches!(actual, CypherType::Integer | CypherType::Any) {
                        push_type_error(context, "INTEGER", &actual.to_string(), issues);
                    }
                }
            }
            if matches!(batch_size, Some(0)) {
                issues.push(SemIssue {
                    severity: SemSeverity::Error,
                    code: "INVALID_TRANSACTION_BATCH_SIZE",
                    message: "transaction batch size must be greater than zero".into(),
                });
            }
            if matches!(concurrency, Some(0)) {
                issues.push(SemIssue {
                    severity: SemSeverity::Error,
                    code: "INVALID_TRANSACTION_CONCURRENCY",
                    message: "transaction concurrency must be greater than zero".into(),
                });
            }
            let (scope, clauses) = subquery_body(clauses);
            let mut subquery_bindings = subquery_bindings(scope, bindings, issues);
            if let Some(variable) = status_variable {
                if !matches!(
                    on_error,
                    Some(TransactionErrorMode::Continue | TransactionErrorMode::Break)
                        | Some(TransactionErrorMode::Retry {
                            fallback: TransactionRetryFallback::Continue
                                | TransactionRetryFallback::Break,
                            ..
                        })
                ) {
                    issues.push(SemIssue {
                        severity: SemSeverity::Error,
                        code: "INVALID_TRANSACTION_STATUS_MODE",
                        message: "REPORT STATUS requires CONTINUE or BREAK as the error action or retry fallback".into(),
                    });
                }
                subquery_bindings.remove(variable);
            }
            if let Some(TransactionErrorMode::Retry {
                seconds: Some(seconds),
                ..
            }) = on_error
            {
                check_expr(seconds, &HashSet::new(), schema, issues);
                expect_numeric(
                    &infer_expression_type_with(seconds, schema),
                    "ON ERROR RETRY duration",
                    issues,
                );
                if numeric_literal(seconds).is_some_and(|value| value < 0.0) {
                    issues.push(SemIssue {
                        severity: SemSeverity::Error,
                        code: "INVALID_TRANSACTION_RETRY_DURATION",
                        message: "transaction retry duration must be non-negative".into(),
                    });
                }
            }
            if disjoint.is_some() && !concurrent {
                issues.push(SemIssue {
                    severity: SemSeverity::Error,
                    code: "INVALID_TRANSACTION_DISJOINT_MODE",
                    message: "DISJOINT BY requires CONCURRENT TRANSACTIONS".into(),
                });
            }
            if let Some(TransactionDisjoint::Expressions(expressions)) = disjoint {
                for expression in expressions {
                    check_expr(expression, &subquery_bindings, schema, issues);
                }
            }
            check_subquery_outputs(clauses, issues);
            check_transaction_output_names(clauses, issues);
            let (_, mut outputs) =
                check_query_segments(clauses, subquery_bindings, scope.is_some(), schema, issues);
            if let Some(variable) = status_variable {
                if outputs.contains_key(variable) || bindings.contains(variable) {
                    issues.push(SemIssue {
                        severity: SemSeverity::Error,
                        code: "DUPLICATE_SUBQUERY_OUTPUT",
                        message: format!("transaction status column `{variable}` conflicts with an existing binding"),
                    });
                }
                outputs.insert(variable.clone(), CypherType::Map);
            }
            return Some(outputs);
        }
        Clause::Merge(m) => {
            check_pattern(&m.pattern, bindings, schema, issues);
            for action in &m.actions {
                check_set_items(&action.items, bindings, schema, issues);
            }
        }
        Clause::Set(s) => check_set_items(&s.items, bindings, schema, issues),
        Clause::Remove(r) => check_remove_items(&r.items, bindings, schema, issues),
        Clause::Delete(d) => {
            for expr in &d.expressions {
                check_expr(expr, bindings, schema, issues);
            }
        }
        Clause::Unwind(u) => {
            check_expr(&u.expr, bindings, schema, issues);
            expect_type_with(
                &u.expr,
                &CypherType::List(Box::new(CypherType::Any)),
                "UNWIND",
                schema,
                issues,
            );
        }
        Clause::Foreach(foreach) => {
            check_expr(&foreach.expression, bindings, schema, issues);
            expect_type_with(
                &foreach.expression,
                &CypherType::List(Box::new(CypherType::Any)),
                "FOREACH source",
                schema,
                issues,
            );
            let mut local_bindings = bindings.clone();
            local_bindings.insert(foreach.variable.clone());
            collect_bindings(&foreach.clauses, &mut local_bindings);
            let mut local_types: HashMap<_, _> = bindings
                .iter()
                .filter_map(|name| schema.variable_type(name).map(|ty| (name.clone(), ty)))
                .collect();
            local_types.insert(
                foreach.variable.clone(),
                list_item_type(&infer_expression_type_with(&foreach.expression, schema)),
            );
            for clause in &foreach.clauses {
                {
                    let scoped = ScopedSchema {
                        base: schema,
                        variables: &local_types,
                    };
                    let insert_bindings;
                    let clause_bindings = if matches!(clause, Clause::Insert(_)) {
                        insert_bindings = local_types.keys().cloned().collect();
                        &insert_bindings
                    } else {
                        &local_bindings
                    };
                    if let Some(outputs) =
                        check_clause(clause, clause_bindings, &scoped as &dyn Schema, issues)
                    {
                        local_bindings.extend(outputs.keys().cloned());
                        local_types.extend(outputs);
                    }
                }
                let snapshot = local_types.clone();
                let update_schema = ScopedSchema {
                    base: schema,
                    variables: &snapshot,
                };
                update_type_bindings(clause, &update_schema, &mut local_types);
            }
        }
        Clause::LoadCsv(load_csv) => {
            let mut source_bindings = bindings.clone();
            source_bindings.remove(&load_csv.variable);
            check_expr(&load_csv.url, &source_bindings, schema, issues);
            expect_type_with(
                &load_csv.url,
                &CypherType::String,
                "LOAD CSV URL",
                schema,
                issues,
            );
        }
        Clause::Start(start) => {
            for point in &start.points {
                if let StartLookup::Index { value, .. } = &point.lookup {
                    check_expr(value, bindings, schema, issues);
                }
            }
            if let Some(predicate) = &start.predicate {
                check_expr(predicate, bindings, schema, issues);
                expect_type_with(
                    predicate,
                    &CypherType::Boolean,
                    "START WHERE",
                    schema,
                    issues,
                );
            }
        }
        Clause::Call(call) => {
            let mut yielded = HashSet::new();
            for item in &call.yields {
                let binding = item.binding();
                if !yielded.insert(binding.to_owned()) {
                    issues.push(SemIssue {
                        severity: SemSeverity::Error,
                        code: "DUPLICATE_YIELD_BINDING",
                        message: format!("CALL YIELD defines duplicate binding `{binding}`"),
                    });
                }
            }
            for argument in &call.arguments {
                check_expr(argument, bindings, schema, issues);
            }
            if let Some(predicate) = &call.predicate {
                check_expr(predicate, bindings, schema, issues);
                expect_type_with(
                    predicate,
                    &CypherType::Boolean,
                    "CALL WHERE",
                    schema,
                    issues,
                );
            }
        }
        Clause::Where(e) => {
            check_expr(e, bindings, schema, issues);
            expect_type_with(e, &CypherType::Boolean, "WHERE", schema, issues);
        }
        Clause::Return(r) | Clause::With(r) => {
            for item in &r.items {
                check_expr(&item.expr, bindings, schema, issues);
            }
        }
        Clause::Let(items) => {
            let mut local_types = HashMap::new();
            let mut aliases = HashSet::new();
            for item in items {
                let scoped = ScopedSchema {
                    base: schema,
                    variables: &local_types,
                };
                check_expr(&item.expr, bindings, &scoped as &dyn Schema, issues);
                if let Some(alias) = &item.alias {
                    if !aliases.insert(alias.clone()) {
                        issues.push(SemIssue {
                            severity: SemSeverity::Error,
                            code: "DUPLICATE_LET_BINDING",
                            message: format!("LET defines duplicate binding `{alias}`"),
                        });
                    }
                    local_types.insert(
                        alias.clone(),
                        infer_expression_type_with(&item.expr, &scoped as &dyn Schema),
                    );
                }
            }
        }
        Clause::Use(expr) => {
            // Graph selection is resolved by the storage adapter. A bare
            // graph name is intentionally not treated as a variable.
            let _ = expr;
        }
        Clause::When(when) => {
            let branch_slices = when
                .branches
                .iter()
                .map(|branch| branch.clauses.as_slice())
                .collect::<Vec<_>>();
            check_conditional_output_names(&branch_slices, when.else_branch.as_deref(), issues);
            for branch in &when.branches {
                check_expr(&branch.predicate, bindings, schema, issues);
                expect_type_with(
                    &branch.predicate,
                    &CypherType::Boolean,
                    "WHEN",
                    schema,
                    issues,
                );
                check_subquery_outputs(&branch.clauses, issues);
                check_query_segments(&branch.clauses, bindings.clone(), true, schema, issues);
            }
            if let Some(branch) = &when.else_branch {
                check_subquery_outputs(branch, issues);
                check_query_segments(branch, bindings.clone(), true, schema, issues);
            }
        }
        Clause::Finish => {}
        Clause::Next | Clause::SubqueryScope(_) => {}
        Clause::OrderBy(items) => {
            for item in items {
                check_expr(&item.expr, bindings, schema, issues);
            }
        }
        Clause::Limit(e) | Clause::Skip(e) => {
            check_expr(e, bindings, schema, issues);
            expect_type_with(e, &CypherType::Integer, "LIMIT/SKIP", schema, issues);
        }
        Clause::Union(_) => {}
    }
    None
}

fn check_schema_command<S: Schema + ?Sized>(
    command: &SchemaCommand,
    schema: &S,
    issues: &mut Vec<SemIssue>,
) {
    let properties = match command {
        SchemaCommand::CreateIndex { properties, .. }
        | SchemaCommand::CreateNamedIndex { properties, .. }
        | SchemaCommand::CreateRangeIndex { properties, .. }
        | SchemaCommand::CreateFulltextIndex { properties, .. } => Some(properties),
        _ => None,
    };
    if let Some(properties) = properties {
        let mut seen = HashSet::new();
        for property in properties {
            if !seen.insert(property) {
                issues.push(SemIssue {
                    severity: SemSeverity::Error,
                    code: "DUPLICATE_INDEX_PROPERTY",
                    message: format!("index contains duplicate property `{property}`"),
                });
            }
        }
    }
    if let SchemaCommand::CreateVectorIndex {
        dimensions,
        similarity_function,
        ..
    } = command
    {
        if *dimensions == Some(0) {
            issues.push(SemIssue {
                severity: SemSeverity::Error,
                code: "INVALID_VECTOR_DIMENSIONS",
                message: "vector index dimensions must be greater than zero".into(),
            });
        }
        if let Some(function) = similarity_function {
            let valid = ["cosine", "euclidean"];
            if !valid.iter().any(|name| name.eq_ignore_ascii_case(function)) {
                issues.push(SemIssue {
                    severity: SemSeverity::Error,
                    code: "INVALID_VECTOR_SIMILARITY",
                    message: format!("unsupported vector similarity function `{function}`"),
                });
            }
        }
    }
    let options = match command {
        SchemaCommand::CreateNamedIndex { options, .. }
        | SchemaCommand::CreateRangeIndex { options, .. }
        | SchemaCommand::CreateTextIndex { options, .. }
        | SchemaCommand::CreatePointIndex { options, .. }
        | SchemaCommand::CreateFulltextIndex { options, .. }
        | SchemaCommand::CreateVectorIndex { options, .. } => options.as_ref(),
        _ => None,
    };
    if let Some(options) = options {
        check_index_options(
            options,
            matches!(command, SchemaCommand::CreateVectorIndex { .. }),
            schema,
            issues,
        );
    }
    let (variable, expression) = match command {
        SchemaCommand::CreateNodeConstraint {
            variable,
            expression,
            ..
        }
        | SchemaCommand::CreateRelationshipConstraint {
            variable,
            expression,
            ..
        }
        | SchemaCommand::DropNodeConstraint {
            variable,
            expression,
            ..
        }
        | SchemaCommand::DropRelationshipConstraint {
            variable,
            expression,
            ..
        } => (variable, expression),
        SchemaCommand::CreateIndex { .. }
        | SchemaCommand::DropIndex { .. }
        | SchemaCommand::CreateNamedIndex { .. }
        | SchemaCommand::DropNamedIndex { .. }
        | SchemaCommand::CreateNamedNodeConstraint { .. } => return,
        SchemaCommand::CreateNamedRelationshipConstraint { .. }
        | SchemaCommand::DropNamedConstraint { .. }
        | SchemaCommand::CreateVectorIndex { .. } => return,
        SchemaCommand::CreateTextIndex { .. }
        | SchemaCommand::CreatePointIndex { .. }
        | SchemaCommand::CreateRangeIndex { .. } => return,
        SchemaCommand::CreateFulltextIndex { .. } => return,
    };
    let bindings = [variable.clone()].into_iter().collect();
    check_expr(expression, &bindings, schema, issues);
}

fn check_database_create_options<S: Schema + ?Sized>(
    options: &DatabaseCreateOptions,
    schema: &S,
    issues: &mut Vec<SemIssue>,
) {
    let structural_error = |message: &str| SemIssue {
        severity: SemSeverity::Error,
        code: "INVALID_DATABASE_CREATE_OPTION",
        message: message.into(),
    };
    if options.or_replace && options.if_not_exists {
        issues.push(structural_error(
            "CREATE DATABASE cannot combine OR REPLACE and IF NOT EXISTS",
        ));
    }
    if let Some(value) = &options.options {
        if !matches!(value, Expr::Map(_) | Expr::Param(_)) {
            issues.push(structural_error(
                "database OPTIONS requires a map literal or parameter",
            ));
        }
        check_expr(value, &HashSet::new(), schema, issues);
        expect_type_with(value, &CypherType::Map, "database OPTIONS", schema, issues);
    }
    if let Some(topology) = &options.topology {
        if options.composite {
            issues.push(structural_error("TOPOLOGY requires a standard database"));
        }
        check_database_topology(topology, schema, issues);
    }
}

fn check_database_alter_changes<S: Schema + ?Sized>(
    changes: &DatabaseAlterChanges,
    schema: &S,
    issues: &mut Vec<SemIssue>,
) {
    let empty = match changes {
        DatabaseAlterChanges::Set(settings) => {
            settings.access.is_none()
                && settings.topology.is_none()
                && settings.default_language.is_none()
                && settings.options.is_empty()
        }
        DatabaseAlterChanges::RemoveOptions(names) => names.is_empty(),
    };
    if empty {
        issues.push(SemIssue {
            severity: SemSeverity::Error,
            code: "MISSING_DATABASE_ALTER_ACTION",
            message: "ALTER DATABASE requires at least one action".into(),
        });
        return;
    }
    let names = match changes {
        DatabaseAlterChanges::Set(settings) => {
            if let Some(topology) = &settings.topology {
                check_database_topology(topology, schema, issues);
            }
            let no_bindings = HashSet::new();
            for (_, value) in &settings.options {
                check_expr(value, &no_bindings, schema, issues);
            }
            settings
                .options
                .iter()
                .map(|(name, _)| name)
                .collect::<Vec<_>>()
        }
        DatabaseAlterChanges::RemoveOptions(names) => names.iter().collect(),
    };
    let mut seen = HashSet::new();
    for name in names {
        if !seen.insert(name) {
            issues.push(SemIssue {
                severity: SemSeverity::Error,
                code: "DUPLICATE_DATABASE_OPTION",
                message: format!("duplicate ALTER DATABASE option `{name}`"),
            });
        }
    }
}

fn check_database_topology<S: Schema + ?Sized>(
    topology: &DatabaseTopology,
    schema: &S,
    issues: &mut Vec<SemIssue>,
) {
    if topology.primaries.is_none() && topology.secondaries.is_none() {
        issues.push(SemIssue {
            severity: SemSeverity::Error,
            code: "INVALID_DATABASE_TOPOLOGY",
            message: "TOPOLOGY requires at least one replica count".into(),
        });
    }
    for (count, minimum, role) in [
        (&topology.primaries, 1, "PRIMARY"),
        (&topology.secondaries, 0, "SECONDARY"),
    ] {
        match count {
            Some(DatabaseReplicaCount::Parameter(name)) => {
                if let Some(ty) = schema.parameter_type(name) {
                    if !matches!(ty, CypherType::Integer | CypherType::Any) {
                        push_type_error(role, "INTEGER", &ty.to_string(), issues);
                    }
                }
            }
            Some(DatabaseReplicaCount::Literal(value))
                if !(minimum..=i32::MAX as u32).contains(value) =>
            {
                issues.push(SemIssue {
                    severity: SemSeverity::Error,
                    code: "INVALID_DATABASE_TOPOLOGY",
                    message: format!("TOPOLOGY {role} count is out of range"),
                });
            }
            _ => {}
        }
    }
}

fn check_index_options<S: Schema + ?Sized>(
    options: &Expr,
    vector: bool,
    schema: &S,
    issues: &mut Vec<SemIssue>,
) {
    check_expr(options, &HashSet::new(), schema, issues);
    expect_type_with(options, &CypherType::Map, "index OPTIONS", schema, issues);
    let Expr::Map(entries) = options else {
        return;
    };
    let mut keys = HashSet::new();
    for (key, value) in entries {
        let canonical_key = key.to_ascii_lowercase();
        if !keys.insert(canonical_key.clone()) {
            index_option_error(
                "DUPLICATE_INDEX_OPTION",
                format!("duplicate index option `{key}`"),
                issues,
            );
            continue;
        }
        match canonical_key.as_str() {
            "indexprovider" => {
                expect_type_with(value, &CypherType::String, key, schema, issues);
            }
            "indexconfig" => {
                expect_type_with(value, &CypherType::Map, key, schema, issues);
                if let Expr::Map(settings) = value {
                    let mut config_keys = HashSet::new();
                    for (setting, value) in settings {
                        if !config_keys.insert(setting) {
                            index_option_error(
                                "DUPLICATE_INDEX_OPTION",
                                format!("duplicate index setting `{setting}`"),
                                issues,
                            );
                        } else if vector {
                            check_vector_setting(setting, value, schema, issues);
                        }
                    }
                }
            }
            _ => index_option_error(
                "UNKNOWN_INDEX_OPTION",
                format!("unknown index option `{key}`"),
                issues,
            ),
        }
    }
}

fn check_vector_setting<S: Schema + ?Sized>(
    key: &str,
    value: &Expr,
    schema: &S,
    issues: &mut Vec<SemIssue>,
) {
    match key {
        "vector.dimensions" => {
            expect_type_with(value, &CypherType::Integer, key, schema, issues);
            if matches!(value, Expr::Literal(Literal::Int(n)) if *n <= 0)
                || matches!(value, Expr::Unary { op: UnOp::Neg, operand } if matches!(operand.as_ref(), Expr::Literal(Literal::Int(n)) if *n >= 0))
            {
                index_option_error(
                    "INVALID_VECTOR_DIMENSIONS",
                    format!("`{key}` must be greater than zero"),
                    issues,
                );
            }
        }
        "vector.similarity_function" => {
            expect_type_with(value, &CypherType::String, key, schema, issues);
            if let Expr::Literal(Literal::String(function)) = value {
                if !["cosine", "euclidean"]
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case(function))
                {
                    index_option_error(
                        "INVALID_VECTOR_SIMILARITY",
                        format!("unsupported vector similarity function `{function}`"),
                        issues,
                    );
                }
            }
        }
        "vector.quantization.enabled" => {
            expect_type_with(value, &CypherType::Boolean, key, schema, issues);
        }
        "vector.hnsw.m" | "vector.hnsw.ef_construction" => {
            expect_type_with(value, &CypherType::Integer, key, schema, issues);
        }
        _ => {}
    }
}

fn index_option_error(code: &'static str, message: String, issues: &mut Vec<SemIssue>) {
    issues.push(SemIssue {
        severity: SemSeverity::Error,
        code,
        message,
    });
}

fn check_match_hint<S: Schema + ?Sized>(
    hint: &MatchHint,
    bindings: &HashSet<String>,
    schema: &S,
    issues: &mut Vec<SemIssue>,
) {
    match hint {
        MatchHint::Index {
            variable, label, ..
        }
        | MatchHint::Scan { variable, label } => {
            check_expr(&Expr::Variable(variable.clone()), bindings, schema, issues);
            if !schema.has_label(label) {
                issues.push(SemIssue {
                    severity: SemSeverity::Error,
                    code: "unknown-label",
                    message: format!("unknown node label `{label}` in planner hint"),
                });
            }
        }
        MatchHint::Join { variables } => {
            for variable in variables {
                check_expr(&Expr::Variable(variable.clone()), bindings, schema, issues);
            }
        }
    }
}

fn check_remove_items<S: Schema + ?Sized>(
    items: &[RemoveItem],
    bindings: &HashSet<String>,
    schema: &S,
    issues: &mut Vec<SemIssue>,
) {
    for item in items {
        match item {
            RemoveItem::Property(property) => check_expr(property, bindings, schema, issues),
            RemoveItem::Labels { variable, labels } => {
                check_expr(&Expr::Variable(variable.clone()), bindings, schema, issues);
                for label in labels {
                    if !schema.has_label(label) {
                        issues.push(SemIssue {
                            severity: SemSeverity::Error,
                            code: "unknown-label",
                            message: format!("unknown label `{label}`"),
                        });
                    }
                }
            }
        }
    }
}

fn check_pattern<S: Schema + ?Sized>(
    pattern: &Pattern,
    bindings: &HashSet<String>,
    schema: &S,
    issues: &mut Vec<SemIssue>,
) {
    check_node_pattern(&pattern.anchor, bindings, schema, issues);
    for chain in &pattern.chain {
        check_rel_pattern(&chain.rel, bindings, schema, issues);
        check_node_pattern(&chain.node, bindings, schema, issues);
    }
}

fn check_insert_patterns<S: Schema + ?Sized>(
    patterns: &[Pattern],
    bindings: &HashSet<String>,
    schema: &S,
    issues: &mut Vec<SemIssue>,
) {
    let mut created = HashSet::new();
    for pattern in patterns {
        add_pattern_bindings(pattern, &mut created);
    }
    created.retain(|name| !bindings.contains(name));
    for pattern in patterns {
        check_pattern(pattern, bindings, schema, issues);
        for properties in std::iter::once(&pattern.anchor.properties).chain(
            pattern
                .chain
                .iter()
                .flat_map(|chain| [&chain.rel.properties, &chain.node.properties]),
        ) {
            for (_, value) in properties {
                let references = crate::prune::insert_property_references(value, &created);
                for name in created.intersection(&references) {
                    issues.push(SemIssue {
                        severity: SemSeverity::Error,
                        code: "invalid-entity-reference",
                        message: format!(
                            "entity `{name}` cannot be referenced in INSERT properties"
                        ),
                    });
                }
            }
        }
    }
}

fn check_set_items<S: Schema + ?Sized>(
    items: &[SetItem],
    bindings: &HashSet<String>,
    schema: &S,
    issues: &mut Vec<SemIssue>,
) {
    for item in items {
        match item {
            SetItem::Property { property, value } => {
                check_expr(property, bindings, schema, issues);
                check_expr(value, bindings, schema, issues);
            }
            SetItem::AllProperties { variable, value }
            | SetItem::MergeProperties { variable, value } => {
                check_expr(&Expr::Variable(variable.clone()), bindings, schema, issues);
                check_expr(value, bindings, schema, issues);
            }
            SetItem::Labels { variable, labels } => {
                check_expr(&Expr::Variable(variable.clone()), bindings, schema, issues);
                for label in labels {
                    if !schema.has_label(label) {
                        issues.push(SemIssue {
                            severity: SemSeverity::Error,
                            code: "unknown-label",
                            message: format!("unknown label `{label}`"),
                        });
                    }
                }
            }
        }
    }
}

fn check_node_pattern<S: Schema + ?Sized>(
    n: &NodePattern,
    bindings: &HashSet<String>,
    schema: &S,
    issues: &mut Vec<SemIssue>,
) {
    for label in &n.labels {
        if !schema.has_label(label) {
            issues.push(SemIssue {
                severity: SemSeverity::Error,
                code: "unknown-label",
                message: format!("unknown label `{label}`"),
            });
        }
    }
    for (_, value) in &n.properties {
        check_expr(value, bindings, schema, issues);
    }
    if let Some(property_map) = &n.property_map {
        check_expr(property_map, bindings, schema, issues);
    }
}

fn check_rel_pattern<S: Schema + ?Sized>(
    r: &RelPattern,
    bindings: &HashSet<String>,
    schema: &S,
    issues: &mut Vec<SemIssue>,
) {
    if let Some(RelationshipRange {
        start: Some(start),
        end: Some(end),
    }) = r.range
    {
        if start > end {
            issues.push(SemIssue {
                severity: SemSeverity::Error,
                code: "invalid-relationship-range",
                message: format!(
                    "relationship length lower bound {start} exceeds upper bound {end}"
                ),
            });
        }
    }
    for ty in &r.types {
        if !schema.has_rel_type(ty) {
            issues.push(SemIssue {
                severity: SemSeverity::Error,
                code: "unknown-rel-type",
                message: format!("unknown relationship type `{ty}`"),
            });
        }
    }
    for (_, value) in &r.properties {
        check_expr(value, bindings, schema, issues);
    }
    if let Some(property_map) = &r.property_map {
        check_expr(property_map, bindings, schema, issues);
    }
}

fn check_expr<S: Schema + ?Sized>(
    expr: &Expr,
    bindings: &HashSet<String>,
    schema: &S,
    issues: &mut Vec<SemIssue>,
) {
    check_expr_with(expr, bindings, schema, issues, &mut |_, _| false);
}

fn check_expr_with<S: Schema + ?Sized>(
    expr: &Expr,
    bindings: &HashSet<String>,
    schema: &S,
    issues: &mut Vec<SemIssue>,
    visit: &mut dyn FnMut(&Expr, &mut Vec<SemIssue>) -> bool,
) {
    if visit(expr, issues) {
        return;
    }
    macro_rules! check_child {
        ($expr:expr, $bindings:expr, $schema:expr, $issues:expr) => {
            check_expr_with($expr, $bindings, $schema, $issues, visit)
        };
    }
    match expr {
        Expr::Variable(name) => {
            if !bindings.contains(name) {
                issues.push(SemIssue {
                    severity: SemSeverity::Error,
                    code: "unbound-variable",
                    message: format!(
                        "unbound variable `{name}` (introduce it in a MATCH pattern, or use $name for a parameter)"
                    ),
                });
            }
        }
        Expr::Property { base, .. } => check_child!(base, bindings, schema, issues),
        Expr::LabelPredicate { expression, labels } => {
            check_child!(expression, bindings, schema, issues);
            for label in labels {
                if !schema.has_label(label) {
                    issues.push(SemIssue {
                        severity: SemSeverity::Error,
                        code: "unknown-label",
                        message: format!("unknown node label `{label}`"),
                    });
                }
            }
        }
        Expr::Subscript { base, index } => {
            check_child!(base, bindings, schema, issues);
            check_child!(index, bindings, schema, issues);
        }
        Expr::Slice { base, start, end } => {
            check_child!(base, bindings, schema, issues);
            if let Some(start) = start {
                check_child!(start, bindings, schema, issues);
            }
            if let Some(end) = end {
                check_child!(end, bindings, schema, issues);
            }
        }
        Expr::MapProjection { base, items } => {
            check_child!(base, bindings, schema, issues);
            for item in items {
                match item {
                    MapProjectionItem::Literal { value, .. } => {
                        check_child!(value, bindings, schema, issues);
                    }
                    MapProjectionItem::Variable(variable) => {
                        check_child!(&Expr::Variable(variable.clone()), bindings, schema, issues);
                    }
                    MapProjectionItem::Property(_) | MapProjectionItem::AllProperties => {}
                }
            }
        }
        Expr::FunctionCall {
            name, arguments, ..
        } => {
            if let FunctionArguments::Expressions(arguments) = arguments {
                for argument in arguments {
                    check_child!(argument, bindings, schema, issues);
                }
            }
            check_function_signature(name, arguments, schema, issues);
        }
        Expr::ListComprehension {
            variable,
            source,
            predicate,
            projection,
        } => {
            check_child!(source, bindings, schema, issues);
            let mut local_bindings = bindings.clone();
            local_bindings.insert(variable.clone());
            let mut local_types = HashMap::new();
            local_types.insert(
                variable.clone(),
                list_item_type(&infer_expression_type_with(source, schema)),
            );
            let scoped = ScopedSchema {
                base: schema,
                variables: &local_types,
            };
            if let Some(predicate) = predicate {
                check_child!(predicate, &local_bindings, &scoped as &dyn Schema, issues);
                expect_type_with(
                    predicate,
                    &CypherType::Boolean,
                    "collection predicate",
                    &scoped,
                    issues,
                );
            }
            if let Some(projection) = projection {
                check_child!(projection, &local_bindings, &scoped as &dyn Schema, issues);
            }
        }
        Expr::CollectionPredicate {
            variable,
            source,
            predicate,
            ..
        } => {
            check_child!(source, bindings, schema, issues);
            let mut local_bindings = bindings.clone();
            local_bindings.insert(variable.clone());
            let mut local_types = HashMap::new();
            local_types.insert(
                variable.clone(),
                list_item_type(&infer_expression_type_with(source, schema)),
            );
            let scoped = ScopedSchema {
                base: schema,
                variables: &local_types,
            };
            if let Some(predicate) = predicate {
                check_child!(predicate, &local_bindings, &scoped as &dyn Schema, issues);
                expect_type_with(
                    predicate,
                    &CypherType::Boolean,
                    "collection predicate",
                    &scoped,
                    issues,
                );
            }
        }
        Expr::PatternComprehension {
            path_variable,
            pattern,
            predicate,
            projection,
        } => {
            let mut local_bindings = bindings.clone();
            add_pattern_bindings(pattern, &mut local_bindings);
            if let Some(path_variable) = path_variable {
                local_bindings.insert(path_variable.clone());
            }
            check_pattern(pattern, &local_bindings, schema, issues);
            let mut local_types = HashMap::new();
            add_pattern_types(pattern, &mut local_types);
            if let Some(path_variable) = path_variable {
                local_types.insert(path_variable.clone(), CypherType::Path);
            }
            let scoped = ScopedSchema {
                base: schema,
                variables: &local_types,
            };
            if let Some(predicate) = predicate {
                check_child!(predicate, &local_bindings, &scoped as &dyn Schema, issues);
                expect_type_with(
                    predicate,
                    &CypherType::Boolean,
                    "pattern predicate",
                    &scoped,
                    issues,
                );
            }
            check_child!(projection, &local_bindings, &scoped as &dyn Schema, issues);
        }
        Expr::PatternExpression { pattern } => {
            check_pattern(pattern, bindings, schema, issues);
            check_pattern_expression_bindings(pattern, bindings, schema, issues);
        }
        Expr::Filter {
            variable,
            source,
            predicate,
        } => {
            check_child!(source, bindings, schema, issues);
            let mut local_bindings = bindings.clone();
            local_bindings.insert(variable.clone());
            let mut local_types = HashMap::new();
            local_types.insert(
                variable.clone(),
                list_item_type(&infer_expression_type_with(source, schema)),
            );
            let scoped = ScopedSchema {
                base: schema,
                variables: &local_types,
            };
            if let Some(predicate) = predicate {
                check_child!(predicate, &local_bindings, &scoped as &dyn Schema, issues);
                expect_type_with(
                    predicate,
                    &CypherType::Boolean,
                    "collection predicate",
                    &scoped,
                    issues,
                );
            }
        }
        Expr::Extract {
            variable,
            source,
            projection,
        } => {
            check_child!(source, bindings, schema, issues);
            let mut local_bindings = bindings.clone();
            local_bindings.insert(variable.clone());
            let mut local_types = HashMap::new();
            local_types.insert(
                variable.clone(),
                list_item_type(&infer_expression_type_with(source, schema)),
            );
            let scoped = ScopedSchema {
                base: schema,
                variables: &local_types,
            };
            if let Some(projection) = projection {
                check_child!(projection, &local_bindings, &scoped as &dyn Schema, issues);
            }
        }
        Expr::Reduce {
            accumulator,
            initial,
            variable,
            source,
            expression,
        } => {
            check_child!(initial, bindings, schema, issues);
            check_child!(source, bindings, schema, issues);
            let mut local_bindings = bindings.clone();
            local_bindings.insert(accumulator.clone());
            local_bindings.insert(variable.clone());
            if let Some(expression) = expression {
                let mut local_types = HashMap::new();
                local_types.insert(
                    accumulator.clone(),
                    infer_expression_type_with(initial, schema),
                );
                local_types.insert(
                    variable.clone(),
                    list_item_type(&infer_expression_type_with(source, schema)),
                );
                let scoped = ScopedSchema {
                    base: schema,
                    variables: &local_types,
                };
                check_child!(expression, &local_bindings, &scoped as &dyn Schema, issues);
            }
        }
        Expr::Case {
            operand,
            alternatives,
            else_expr,
        } => {
            if let Some(operand) = operand {
                check_child!(operand, bindings, schema, issues);
            }
            for alternative in alternatives {
                check_child!(&alternative.when, bindings, schema, issues);
                check_child!(&alternative.then, bindings, schema, issues);
            }
            if let Some(else_expr) = else_expr {
                check_child!(else_expr, bindings, schema, issues);
            }
        }
        Expr::ComparisonChain { arguments, .. } => {
            for argument in arguments {
                check_child!(argument, bindings, schema, issues);
            }
        }
        Expr::Binary { lhs, rhs, .. } => {
            check_child!(lhs, bindings, schema, issues);
            check_child!(rhs, bindings, schema, issues);
        }
        Expr::Unary { operand, .. } => check_child!(operand, bindings, schema, issues),
        Expr::List(items) => {
            for item in items {
                check_child!(item, bindings, schema, issues);
            }
        }
        Expr::Map(entries) => {
            for (_k, v) in entries {
                check_child!(v, bindings, schema, issues);
            }
        }
        Expr::Subquery { clauses, .. } => {
            check_subquery(clauses, bindings, schema, issues);
        }
        Expr::Literal(_) | Expr::Param(_) => {}
    }
    check_expr_type_node(expr, schema, issues);
}

fn check_expr_type_node<S: Schema + ?Sized>(expr: &Expr, schema: &S, issues: &mut Vec<SemIssue>) {
    match expr {
        Expr::Binary { op, lhs, rhs } => {
            let left = infer_expression_type_with(lhs, schema);
            let right = infer_expression_type_with(rhs, schema);
            match op {
                BinOp::And | BinOp::Xor | BinOp::Or => {
                    expect_known_type(&left, &CypherType::Boolean, "boolean operator", issues);
                    expect_known_type(&right, &CypherType::Boolean, "boolean operator", issues);
                }
                BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod | BinOp::Pow => {
                    expect_numeric(&left, "arithmetic operator", issues);
                    expect_numeric(&right, "arithmetic operator", issues);
                }
                BinOp::Add => {
                    let valid = (left.is_numeric() && right.is_numeric())
                        || matches!((&left, &right), (CypherType::String, CypherType::String))
                        || matches!(
                            left,
                            CypherType::List(_) | CypherType::Any | CypherType::Null
                        )
                        || matches!(
                            right,
                            CypherType::List(_) | CypherType::Any | CypherType::Null
                        );
                    if !valid {
                        push_type_error(
                            "addition",
                            "compatible numeric, string, or list operands",
                            &format!("{left} and {right}"),
                            issues,
                        );
                    }
                }
                BinOp::RegexMatch | BinOp::StartsWith | BinOp::EndsWith | BinOp::Contains => {
                    expect_known_type(&left, &CypherType::String, "string operator", issues);
                    expect_known_type(&right, &CypherType::String, "string operator", issues);
                }
                BinOp::In => {
                    expect_known_type(
                        &right,
                        &CypherType::List(Box::new(CypherType::Any)),
                        "IN right operand",
                        issues,
                    );
                }
                BinOp::Lt | BinOp::Lte | BinOp::Gt | BinOp::Gte => {
                    let valid = (left.is_numeric() && right.is_numeric())
                        || matches!((&left, &right), (CypherType::String, CypherType::String))
                        || matches!(left, CypherType::Any | CypherType::Null)
                        || matches!(right, CypherType::Any | CypherType::Null);
                    if !valid {
                        push_type_error(
                            "ordered comparison",
                            "comparable operands",
                            &format!("{left} and {right}"),
                            issues,
                        );
                    }
                }
                BinOp::Eq | BinOp::Neq => {}
            }
        }
        Expr::Unary { op, operand } => match op {
            UnOp::Not => expect_type_with(operand, &CypherType::Boolean, "NOT", schema, issues),
            UnOp::Pos | UnOp::Neg => expect_numeric(
                &infer_expression_type_with(operand, schema),
                "unary sign",
                issues,
            ),
            UnOp::IsNull | UnOp::IsNotNull => {}
        },
        Expr::Subscript { base, index } => {
            expect_type_with(
                index,
                &CypherType::Integer,
                "subscript index",
                schema,
                issues,
            );
            let base_type = infer_expression_type_with(base, schema);
            if !matches!(
                base_type,
                CypherType::Any
                    | CypherType::Null
                    | CypherType::List(_)
                    | CypherType::Map
                    | CypherType::String
            ) {
                push_type_error(
                    "subscript",
                    "LIST, MAP, or STRING",
                    &base_type.to_string(),
                    issues,
                );
            }
        }
        Expr::Slice { base, start, end } => {
            if let Some(start) = start {
                expect_type_with(start, &CypherType::Integer, "slice start", schema, issues);
            }
            if let Some(end) = end {
                expect_type_with(end, &CypherType::Integer, "slice end", schema, issues);
            }
            let base_type = infer_expression_type_with(base, schema);
            if !matches!(
                base_type,
                CypherType::Any | CypherType::Null | CypherType::List(_) | CypherType::String
            ) {
                push_type_error("slice", "LIST or STRING", &base_type.to_string(), issues);
            }
        }
        Expr::ListComprehension {
            source, predicate, ..
        }
        | Expr::Filter {
            source, predicate, ..
        } => {
            expect_type_with(
                source,
                &CypherType::List(Box::new(CypherType::Any)),
                "collection source",
                schema,
                issues,
            );
            if let Some(predicate) = predicate {
                expect_type_with(
                    predicate,
                    &CypherType::Boolean,
                    "collection predicate",
                    schema,
                    issues,
                );
            }
        }
        Expr::CollectionPredicate {
            source, predicate, ..
        } => {
            expect_type_with(
                source,
                &CypherType::List(Box::new(CypherType::Any)),
                "collection source",
                schema,
                issues,
            );
            if let Some(predicate) = predicate {
                expect_type_with(
                    predicate,
                    &CypherType::Boolean,
                    "collection predicate",
                    schema,
                    issues,
                );
            }
        }
        Expr::Extract { source, .. } | Expr::Reduce { source, .. } => {
            expect_type_with(
                source,
                &CypherType::List(Box::new(CypherType::Any)),
                "collection source",
                schema,
                issues,
            );
        }
        Expr::PatternComprehension {
            predicate: Some(predicate),
            ..
        } => expect_type_with(
            predicate,
            &CypherType::Boolean,
            "pattern predicate",
            schema,
            issues,
        ),
        Expr::Case {
            operand: None,
            alternatives,
            ..
        } => {
            for alternative in alternatives {
                expect_type_with(
                    &alternative.when,
                    &CypherType::Boolean,
                    "CASE WHEN",
                    schema,
                    issues,
                );
            }
        }
        _ => {}
    }
}

fn check_function_signature<S: Schema + ?Sized>(
    name: &str,
    arguments: &FunctionArguments,
    schema: &S,
    issues: &mut Vec<SemIssue>,
) {
    let mut signatures = schema.function_signatures(name);
    if signatures.is_empty() {
        signatures = builtin_function_signatures(name);
    }
    if signatures.is_empty() {
        return;
    }
    let FunctionArguments::Expressions(arguments) = arguments else {
        if name
            .rsplit('.')
            .next()
            .is_some_and(|part| part.eq_ignore_ascii_case("count"))
        {
            return;
        }
        issues.push(SemIssue {
            severity: SemSeverity::Error,
            code: "function-arity",
            message: format!("function `{name}` does not accept a wildcard argument"),
        });
        return;
    };
    let arity_matches = signatures
        .iter()
        .filter(|signature| signature_accepts_arity(signature, arguments.len()))
        .collect::<Vec<_>>();
    if arity_matches.is_empty() {
        let expected = signatures
            .iter()
            .map(signature_arity_description)
            .collect::<Vec<_>>()
            .join(" or ");
        issues.push(SemIssue {
            severity: SemSeverity::Error,
            code: "function-arity",
            message: format!(
                "function `{name}` expects {expected} arguments, found {}",
                arguments.len()
            ),
        });
        return;
    }
    let actual = arguments
        .iter()
        .map(|argument| infer_expression_type_with(argument, schema))
        .collect::<Vec<_>>();
    if arity_matches.iter().any(|signature| {
        actual.iter().enumerate().all(|(index, actual)| {
            signature_argument(signature, index).is_some_and(|expected| expected.accepts(actual))
        })
    }) {
        return;
    }
    push_type_error(
        &format!("arguments of function `{name}`"),
        "one of its overload signatures",
        &actual
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", "),
        issues,
    );
}

fn signature_minimum(signature: &FunctionSignature) -> usize {
    if signature.variadic && signature.arguments.len() > 1 {
        signature.arguments.len() - 1
    } else {
        signature.arguments.len()
    }
}

fn signature_accepts_arity(signature: &FunctionSignature, count: usize) -> bool {
    count >= signature_minimum(signature)
        && (signature.variadic || count == signature.arguments.len())
}

fn signature_arity_description(signature: &FunctionSignature) -> String {
    let minimum = signature_minimum(signature);
    if signature.variadic {
        format!("{minimum} or more")
    } else {
        minimum.to_string()
    }
}

fn signature_argument(signature: &FunctionSignature, index: usize) -> Option<&CypherType> {
    signature.arguments.get(index).or_else(|| {
        signature
            .variadic
            .then(|| signature.arguments.last())
            .flatten()
    })
}

fn expect_type_with<S: Schema + ?Sized>(
    expr: &Expr,
    expected: &CypherType,
    context: &str,
    schema: &S,
    issues: &mut Vec<SemIssue>,
) {
    expect_known_type(
        &infer_expression_type_with(expr, schema),
        expected,
        context,
        issues,
    );
}

fn expect_known_type(
    actual: &CypherType,
    expected: &CypherType,
    context: &str,
    issues: &mut Vec<SemIssue>,
) {
    if !expected.accepts(actual) {
        push_type_error(context, &expected.to_string(), &actual.to_string(), issues);
    }
}

fn numeric_literal(expr: &Expr) -> Option<f64> {
    match expr {
        Expr::Literal(Literal::Int(value)) => Some(*value as f64),
        Expr::Literal(Literal::Float(value)) => Some(*value),
        Expr::Unary {
            op: UnOp::Pos,
            operand,
        } => numeric_literal(operand),
        Expr::Unary {
            op: UnOp::Neg,
            operand,
        } => numeric_literal(operand).map(|value| -value),
        _ => None,
    }
}

fn expect_numeric(actual: &CypherType, context: &str, issues: &mut Vec<SemIssue>) {
    if !actual.is_numeric() && !matches!(actual, CypherType::Null) {
        push_type_error(context, "INTEGER or FLOAT", &actual.to_string(), issues);
    }
}

fn push_type_error(context: &str, expected: &str, actual: &str, issues: &mut Vec<SemIssue>) {
    issues.push(SemIssue {
        severity: SemSeverity::Error,
        code: "type-mismatch",
        message: format!("{context} requires {expected}, found {actual}"),
    });
}

fn check_pattern_expression_bindings<S: Schema + ?Sized>(
    pattern: &Pattern,
    bindings: &HashSet<String>,
    schema: &S,
    issues: &mut Vec<SemIssue>,
) {
    if let Some(variable) = &pattern.anchor.var {
        check_expr(&Expr::Variable(variable.clone()), bindings, schema, issues);
    }
    for chain in &pattern.chain {
        if let Some(variable) = &chain.rel.var {
            check_expr(&Expr::Variable(variable.clone()), bindings, schema, issues);
        }
        if let Some(variable) = &chain.node.var {
            check_expr(&Expr::Variable(variable.clone()), bindings, schema, issues);
        }
    }
}

/// Infer an expression type without external schema metadata.
pub fn infer_expression_type(expr: &Expr) -> CypherType {
    infer_expression_type_with(expr, &PermissiveSchema)
}

/// Infer an expression type using variable, property, parameter, and function
/// metadata supplied by `schema`.
pub fn infer_expression_type_with<S: Schema + ?Sized>(expr: &Expr, schema: &S) -> CypherType {
    match expr {
        Expr::Literal(Literal::Int(_)) => CypherType::Integer,
        Expr::Literal(Literal::Float(_)) => CypherType::Float,
        Expr::Literal(Literal::String(_)) => CypherType::String,
        Expr::Literal(Literal::Bool(_)) => CypherType::Boolean,
        Expr::Literal(Literal::Null) => CypherType::Null,
        Expr::List(items) => CypherType::List(Box::new(unify_types(
            items
                .iter()
                .map(|item| infer_expression_type_with(item, schema)),
        ))),
        Expr::Map(_) | Expr::MapProjection { .. } => CypherType::Map,
        Expr::Variable(name) => schema.variable_type(name).unwrap_or(CypherType::Any),
        Expr::Param(name) => schema.parameter_type(name).unwrap_or(CypherType::Any),
        Expr::Property { base, key } => schema
            .property_type(root_variable(base), key)
            .or_else(|| intrinsic_property_type(base, key, schema))
            .unwrap_or(CypherType::Any),
        Expr::LabelPredicate { .. }
        | Expr::CollectionPredicate { .. }
        | Expr::PatternExpression { .. }
        | Expr::ComparisonChain { .. } => CypherType::Boolean,
        Expr::Subscript { base, .. } => match infer_expression_type_with(base, schema) {
            CypherType::List(item) => *item,
            CypherType::String => CypherType::String,
            _ => CypherType::Any,
        },
        Expr::Slice { base, .. } => match infer_expression_type_with(base, schema) {
            list @ CypherType::List(_) => list,
            CypherType::String => CypherType::String,
            _ => CypherType::Any,
        },
        Expr::ListComprehension { projection, .. } => CypherType::List(Box::new(
            projection
                .as_deref()
                .map(|expr| infer_expression_type_with(expr, schema))
                .unwrap_or(CypherType::Any),
        )),
        Expr::PatternComprehension { projection, .. } => {
            CypherType::List(Box::new(infer_expression_type_with(projection, schema)))
        }
        Expr::Filter { source, .. } => match infer_expression_type_with(source, schema) {
            list @ CypherType::List(_) => list,
            _ => CypherType::List(Box::new(CypherType::Any)),
        },
        Expr::Extract { projection, .. } => CypherType::List(Box::new(
            projection
                .as_deref()
                .map(|expr| infer_expression_type_with(expr, schema))
                .unwrap_or(CypherType::Any),
        )),
        Expr::Reduce {
            initial,
            expression,
            ..
        } => expression
            .as_deref()
            .map(|expr| infer_expression_type_with(expr, schema))
            .unwrap_or_else(|| infer_expression_type_with(initial, schema)),
        Expr::Case {
            alternatives,
            else_expr,
            ..
        } => unify_types(
            alternatives
                .iter()
                .map(|alternative| infer_expression_type_with(&alternative.then, schema))
                .chain(
                    else_expr
                        .iter()
                        .map(|expr| infer_expression_type_with(expr, schema)),
                ),
        ),
        Expr::FunctionCall {
            name, arguments, ..
        } => infer_function_type(name, arguments, schema),
        Expr::Subquery { kind, .. } => match kind {
            SubqueryExprKind::Exists => CypherType::Boolean,
            SubqueryExprKind::Count => CypherType::Integer,
        },
        Expr::Binary { op, lhs, rhs } => infer_binary_type(*op, lhs, rhs, schema),
        Expr::Unary { op, operand } => match op {
            UnOp::Not | UnOp::IsNull | UnOp::IsNotNull => CypherType::Boolean,
            UnOp::Pos | UnOp::Neg => infer_expression_type_with(operand, schema),
        },
    }
}

fn root_variable(expr: &Expr) -> Option<&str> {
    match expr {
        Expr::Variable(name) => Some(name),
        Expr::Property { base, .. } => root_variable(base),
        _ => None,
    }
}

fn intrinsic_property_type<S: Schema + ?Sized>(
    base: &Expr,
    key: &str,
    schema: &S,
) -> Option<CypherType> {
    if infer_expression_type_with(base, schema) != CypherType::Point {
        return None;
    }
    match key.to_ascii_lowercase().as_str() {
        "x" | "y" | "z" | "longitude" | "latitude" | "height" => Some(CypherType::Float),
        "srid" => Some(CypherType::Integer),
        "crs" => Some(CypherType::String),
        _ => None,
    }
}

fn unify_types(types: impl IntoIterator<Item = CypherType>) -> CypherType {
    let mut result = CypherType::Null;
    for ty in types {
        result = match (&result, &ty) {
            (CypherType::Null, _) => ty,
            (_, CypherType::Null) => result,
            (CypherType::Integer, CypherType::Float) | (CypherType::Float, CypherType::Integer) => {
                CypherType::Float
            }
            (left, right) if left == right => result,
            _ => CypherType::Any,
        };
    }
    result
}

fn infer_binary_type<S: Schema + ?Sized>(
    op: BinOp,
    lhs: &Expr,
    rhs: &Expr,
    schema: &S,
) -> CypherType {
    match op {
        BinOp::Eq
        | BinOp::Neq
        | BinOp::Lt
        | BinOp::Lte
        | BinOp::Gt
        | BinOp::Gte
        | BinOp::And
        | BinOp::Xor
        | BinOp::Or
        | BinOp::RegexMatch
        | BinOp::In
        | BinOp::StartsWith
        | BinOp::EndsWith
        | BinOp::Contains => CypherType::Boolean,
        BinOp::Div | BinOp::Pow => CypherType::Float,
        BinOp::Add => unify_types([
            infer_expression_type_with(lhs, schema),
            infer_expression_type_with(rhs, schema),
        ]),
        BinOp::Sub | BinOp::Mul | BinOp::Mod => unify_types([
            infer_expression_type_with(lhs, schema),
            infer_expression_type_with(rhs, schema),
        ]),
    }
}

fn infer_function_type<S: Schema + ?Sized>(
    name: &str,
    arguments: &FunctionArguments,
    schema: &S,
) -> CypherType {
    let signatures = schema.function_signatures(name);
    if !signatures.is_empty() {
        if let FunctionArguments::Expressions(arguments) = arguments {
            let actual = arguments
                .iter()
                .map(|argument| infer_expression_type_with(argument, schema))
                .collect::<Vec<_>>();
            let matching = signatures.iter().filter(|signature| {
                signature_accepts_arity(signature, actual.len())
                    && actual.iter().enumerate().all(|(index, actual)| {
                        signature_argument(signature, index)
                            .is_some_and(|expected| expected.accepts(actual))
                    })
            });
            let result = unify_types(matching.map(|signature| signature.result.clone()));
            if result != CypherType::Null {
                return result;
            }
        }
        return unify_types(signatures.into_iter().map(|signature| signature.result));
    }
    let name = name.rsplit('.').next().unwrap_or(name).to_ascii_lowercase();
    match name.as_str() {
        "count" | "size" | "length" | "id" | "tointeger" => CypherType::Integer,
        "avg" | "tofloat" => CypherType::Float,
        "tostring" | "type" => CypherType::String,
        "exists" => CypherType::Boolean,
        "labels" | "keys" => CypherType::List(Box::new(CypherType::String)),
        "range" => CypherType::List(Box::new(CypherType::Integer)),
        "collect" => CypherType::List(Box::new(match arguments {
            FunctionArguments::Expressions(arguments) => arguments
                .first()
                .map(|argument| infer_expression_type_with(argument, schema))
                .unwrap_or(CypherType::Any),
            FunctionArguments::Wildcard => CypherType::Any,
        })),
        "sum" | "min" | "max" | "head" | "last" | "coalesce" => match arguments {
            FunctionArguments::Expressions(arguments) => unify_types(
                arguments
                    .iter()
                    .map(|argument| infer_expression_type_with(argument, schema)),
            ),
            FunctionArguments::Wildcard => CypherType::Any,
        },
        _ => infer_builtin_overload_result(&name, arguments, schema),
    }
}

fn builtin_function_signatures(name: &str) -> Vec<FunctionSignature> {
    let Some(name) = name.rsplit('.').next() else {
        return Vec::new();
    };
    let name = name.to_ascii_lowercase();
    let one_any = |result| FunctionSignature {
        arguments: vec![CypherType::Any],
        variadic: false,
        result,
    };
    let exact = |arguments, result| FunctionSignature {
        arguments,
        variadic: false,
        result,
    };
    let numeric_to_float = || {
        vec![
            exact(vec![CypherType::Integer], CypherType::Float),
            exact(vec![CypherType::Float], CypherType::Float),
        ]
    };
    let signatures = match name.as_str() {
        "count" => vec![one_any(CypherType::Integer)],
        "collect" => vec![one_any(CypherType::List(Box::new(CypherType::Any)))],
        "size" => vec![
            exact(vec![CypherType::String], CypherType::Integer),
            exact(
                vec![CypherType::List(Box::new(CypherType::Any))],
                CypherType::Integer,
            ),
            exact(vec![CypherType::Map], CypherType::Integer),
        ],
        "length" => vec![
            exact(vec![CypherType::Path], CypherType::Integer),
            exact(vec![CypherType::String], CypherType::Integer),
            exact(
                vec![CypherType::List(Box::new(CypherType::Any))],
                CypherType::Integer,
            ),
        ],
        "id" => vec![
            exact(vec![CypherType::Node], CypherType::Integer),
            exact(vec![CypherType::Relationship], CypherType::Integer),
        ],
        "tointeger" => vec![one_any(CypherType::Integer)],
        "avg" => vec![
            exact(vec![CypherType::Integer], CypherType::Float),
            exact(vec![CypherType::Float], CypherType::Float),
        ],
        "tofloat" => vec![one_any(CypherType::Float)],
        "tostring" => vec![one_any(CypherType::String)],
        "toboolean" => vec![one_any(CypherType::Boolean)],
        "type" => vec![exact(vec![CypherType::Relationship], CypherType::String)],
        "exists" => vec![one_any(CypherType::Boolean)],
        "labels" => vec![exact(
            vec![CypherType::Node],
            CypherType::List(Box::new(CypherType::String)),
        )],
        "keys" => vec![
            exact(
                vec![CypherType::Map],
                CypherType::List(Box::new(CypherType::String)),
            ),
            exact(
                vec![CypherType::Node],
                CypherType::List(Box::new(CypherType::String)),
            ),
            exact(
                vec![CypherType::Relationship],
                CypherType::List(Box::new(CypherType::String)),
            ),
        ],
        "properties" => vec![
            exact(vec![CypherType::Map], CypherType::Map),
            exact(vec![CypherType::Node], CypherType::Map),
            exact(vec![CypherType::Relationship], CypherType::Map),
        ],
        "point" => vec![exact(vec![CypherType::Map], CypherType::Point)],
        "distance" => vec![exact(
            vec![CypherType::Point, CypherType::Point],
            CypherType::Float,
        )],
        "startnode" | "endnode" => vec![exact(vec![CypherType::Relationship], CypherType::Node)],
        "nodes" => vec![exact(
            vec![CypherType::Path],
            CypherType::List(Box::new(CypherType::Node)),
        )],
        "relationships" => vec![exact(
            vec![CypherType::Path],
            CypherType::List(Box::new(CypherType::Relationship)),
        )],
        "tail" => vec![exact(
            vec![CypherType::List(Box::new(CypherType::Any))],
            CypherType::List(Box::new(CypherType::Any)),
        )],
        "reverse" => vec![
            exact(vec![CypherType::String], CypherType::String),
            exact(
                vec![CypherType::List(Box::new(CypherType::Any))],
                CypherType::List(Box::new(CypherType::Any)),
            ),
        ],
        "sum" => vec![
            exact(vec![CypherType::Integer], CypherType::Integer),
            exact(vec![CypherType::Float], CypherType::Float),
        ],
        "min" | "max" => vec![one_any(CypherType::Any)],
        "stdev" | "stdevp" => numeric_to_float(),
        "percentilecont" | "percentiledisc" => vec![
            exact(
                vec![CypherType::Integer, CypherType::Integer],
                CypherType::Float,
            ),
            exact(
                vec![CypherType::Integer, CypherType::Float],
                CypherType::Float,
            ),
            exact(
                vec![CypherType::Float, CypherType::Integer],
                CypherType::Float,
            ),
            exact(
                vec![CypherType::Float, CypherType::Float],
                CypherType::Float,
            ),
        ],
        "head" | "last" => vec![FunctionSignature {
            arguments: vec![CypherType::List(Box::new(CypherType::Any))],
            variadic: false,
            result: CypherType::Any,
        }],
        "coalesce" => vec![FunctionSignature {
            arguments: vec![CypherType::Any],
            variadic: true,
            result: CypherType::Any,
        }],
        "range" => vec![
            FunctionSignature {
                arguments: vec![CypherType::Integer, CypherType::Integer],
                variadic: false,
                result: CypherType::List(Box::new(CypherType::Integer)),
            },
            FunctionSignature {
                arguments: vec![
                    CypherType::Integer,
                    CypherType::Integer,
                    CypherType::Integer,
                ],
                variadic: false,
                result: CypherType::List(Box::new(CypherType::Integer)),
            },
        ],
        "timestamp" => vec![exact(Vec::new(), CypherType::Integer)],
        "abs" => vec![
            exact(vec![CypherType::Integer], CypherType::Integer),
            exact(vec![CypherType::Float], CypherType::Float),
        ],
        "ceil" | "floor" | "round" => numeric_to_float(),
        "sign" => vec![
            exact(vec![CypherType::Integer], CypherType::Integer),
            exact(vec![CypherType::Float], CypherType::Integer),
        ],
        "rand" | "e" | "pi" => vec![exact(Vec::new(), CypherType::Float)],
        "exp" | "log" | "log10" | "sqrt" | "acos" | "asin" | "atan" | "cos" | "cot" | "degrees"
        | "haversin" | "radians" | "sin" | "tan" => numeric_to_float(),
        "atan2" => vec![
            exact(
                vec![CypherType::Integer, CypherType::Integer],
                CypherType::Float,
            ),
            exact(
                vec![CypherType::Integer, CypherType::Float],
                CypherType::Float,
            ),
            exact(
                vec![CypherType::Float, CypherType::Integer],
                CypherType::Float,
            ),
            exact(
                vec![CypherType::Float, CypherType::Float],
                CypherType::Float,
            ),
        ],
        "left" | "right" => vec![exact(
            vec![CypherType::String, CypherType::Integer],
            CypherType::String,
        )],
        "ltrim" | "rtrim" | "trim" | "tolower" | "toupper" => {
            vec![exact(vec![CypherType::String], CypherType::String)]
        }
        "replace" => vec![exact(
            vec![CypherType::String, CypherType::String, CypherType::String],
            CypherType::String,
        )],
        "split" => vec![exact(
            vec![CypherType::String, CypherType::String],
            CypherType::List(Box::new(CypherType::String)),
        )],
        "substring" => vec![
            exact(
                vec![CypherType::String, CypherType::Integer],
                CypherType::String,
            ),
            exact(
                vec![CypherType::String, CypherType::Integer, CypherType::Integer],
                CypherType::String,
            ),
        ],
        _ => Vec::new(),
    };
    signatures
}
