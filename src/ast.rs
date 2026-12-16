//! Abstract syntax tree for the openCypher subset supported in v0.

#[derive(Debug, Clone, PartialEq)]
pub struct Query {
    /// Options attached to the first statement.
    pub options: Vec<QueryOption>,
    /// Clauses in the first statement. Kept as the primary field for
    /// compatibility with callers that parse a single statement.
    pub clauses: Vec<Clause>,
    /// Clauses in each statement after the first.
    pub additional_statements: Vec<Vec<Clause>>,
    /// Options for each statement in `additional_statements`.
    pub additional_statement_options: Vec<Vec<QueryOption>>,
}

impl Query {
    pub fn new(clauses: Vec<Clause>) -> Self {
        Self {
            options: Vec::new(),
            clauses,
            additional_statements: Vec::new(),
            additional_statement_options: Vec::new(),
        }
    }

    pub fn statement_count(&self) -> usize {
        1 + self.additional_statements.len()
    }

    pub fn statements(&self) -> impl Iterator<Item = &[Clause]> {
        std::iter::once(self.clauses.as_slice())
            .chain(self.additional_statements.iter().map(Vec::as_slice))
    }

    pub fn clause_count(&self) -> usize {
        self.statements().map(<[_]>::len).sum()
    }

    pub fn option_count(&self) -> usize {
        self.statement_options().map(<[_]>::len).sum()
    }

    pub fn statement_options(&self) -> impl Iterator<Item = &[QueryOption]> {
        std::iter::once(self.options.as_slice())
            .chain(self.additional_statement_options.iter().map(Vec::as_slice))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueryOption {
    Explain,
    Profile,
    Cypher {
        version: Option<String>,
        settings: Vec<(String, String)>,
    },
    UsingPeriodicCommit {
        limit: Option<u64>,
    },
}

/// Action to take after a failed inner transaction.
#[derive(Debug, Clone, PartialEq)]
pub enum TransactionErrorMode {
    Continue,
    Break,
    Fail,
    Retry {
        seconds: Option<Expr>,
        fallback: TransactionRetryFallback,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransactionRetryFallback {
    Continue,
    Break,
    Fail,
}

/// Batch scheduling policy for concurrent transactions.
#[derive(Debug, Clone, PartialEq)]
pub enum TransactionDisjoint {
    None,
    Auto,
    Expressions(Vec<Expr>),
}

#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub enum Clause {
    SchemaCommand(SchemaCommand),
    AdminCommand(AdminCommand),
    Match(MatchClause),
    Create(CreateClause),
    /// Insert graph patterns (Cypher 25).
    Insert(CreateClause),
    /// Replace graph patterns (Cypher 25).
    Replace(CreateClause),
    /// A nested query block introduced by `CALL { ... }`.
    Subquery(Vec<Clause>),
    OptionalSubquery(Vec<Clause>),
    /// The variable scope declared at the start of a CALL subquery body.
    SubqueryScope(SubqueryImports),
    SubqueryInTransactions {
        clauses: Vec<Clause>,
        concurrent: bool,
        batch_size: Option<u64>,
        /// Parameter name when the batch size is supplied at runtime.
        batch_size_parameter: Option<String>,
        concurrency: Option<u64>,
        /// Parameter name when the concurrency is supplied at runtime.
        concurrency_parameter: Option<String>,
        on_error: Option<TransactionErrorMode>,
        status_variable: Option<String>,
        disjoint: Option<TransactionDisjoint>,
    },
    Merge(MergeClause),
    Set(SetClause),
    Remove(RemoveClause),
    Delete(DeleteClause),
    Unwind(UnwindClause),
    Foreach(ForeachClause),
    Start(StartClause),
    LoadCsv(LoadCsvClause),
    Call(CallClause),
    Where(Expr),
    Return(ReturnClause),
    /// Pipeline break: project the current row set and pass it to the
    /// next clause. Semantics mirror RETURN but the query continues.
    With(ReturnClause),
    /// Bind expressions while preserving the current scope (Cypher 25).
    Let(Vec<ReturnItem>),
    /// Select the graph namespace for subsequent clauses (Cypher 25).
    Use(Expr),
    /// Conditional query branches (Cypher 25).
    When(WhenClause),
    /// Terminate the current query branch without a projection (Cypher 25).
    Finish,
    /// Group a composed query as one branch (Cypher 25).
    QueryBlock(Vec<Clause>),
    /// Continue with the next query segment (Cypher 25).
    Next,
    OrderBy(Vec<OrderItem>),
    Limit(Expr),
    Skip(Expr),
    Union(UnionClause),
}

#[derive(Debug, Clone, PartialEq)]
pub enum SchemaCommand {
    CreateIndex {
        label: String,
        properties: Vec<String>,
    },
    DropIndex {
        label: String,
        properties: Vec<String>,
    },
    CreateNamedIndex {
        name: String,
        variable: String,
        label: String,
        properties: Vec<String>,
        if_not_exists: bool,
        options: Option<Expr>,
    },
    CreateVectorIndex {
        name: String,
        variable: String,
        label: String,
        property: String,
        /// Dimension from the legacy flat OPTIONS syntax.
        dimensions: Option<u64>,
        similarity_function: Option<String>,
        if_not_exists: bool,
        /// Modern OPTIONS map or parameter.
        options: Option<Expr>,
    },
    CreateTextIndex {
        name: String,
        variable: String,
        label: String,
        property: String,
        if_not_exists: bool,
        options: Option<Expr>,
    },
    CreatePointIndex {
        name: String,
        variable: String,
        label: String,
        property: String,
        if_not_exists: bool,
        options: Option<Expr>,
    },
    CreateRangeIndex {
        name: String,
        variable: String,
        label: String,
        properties: Vec<String>,
        if_not_exists: bool,
        options: Option<Expr>,
    },
    CreateFulltextIndex {
        name: String,
        variable: String,
        relationship_type: String,
        properties: Vec<String>,
        if_not_exists: bool,
        options: Option<Expr>,
    },
    DropNamedIndex {
        name: String,
        if_exists: bool,
        kind: NamedIndexKind,
    },
    CreateNamedNodeConstraint {
        name: String,
        variable: String,
        label: String,
        property: String,
        mode: NamedConstraintMode,
    },
    CreateNamedRelationshipConstraint {
        name: String,
        variable: String,
        relationship_type: String,
        property: String,
    },
    DropNamedConstraint {
        name: String,
        if_exists: bool,
    },
    CreateNodeConstraint {
        variable: String,
        label: String,
        expression: Expr,
        unique: bool,
    },
    CreateRelationshipConstraint {
        variable: String,
        relationship_type: String,
        expression: Expr,
    },
    DropNodeConstraint {
        variable: String,
        label: String,
        expression: Expr,
        unique: bool,
    },
    DropRelationshipConstraint {
        variable: String,
        relationship_type: String,
        expression: Expr,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NamedIndexKind {
    /// A DROP INDEX command that identifies the index by name alone.
    Unspecified,
    Range,
    Vector,
    Text,
    Point,
    Fulltext,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NamedConstraintMode {
    Unique,
    NodeKey,
    NotNull,
}

#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub enum AdminCommand {
    ShowDatabases,
    ShowTransactions,
    ShowIndexes,
    ShowConstraints,
    ShowUsers,
    ShowUsersWithAuth,
    ShowCurrentUser,
    ShowSupportedPrivileges,
    ShowRoles,
    ShowAliases,
    ShowSettings,
    ShowPrivileges,
    ShowProcedures,
    ShowFunctions,
    ShowServers,
    CreateAlias(String),
    DropAlias(String),
    AlterAlias(String),
    LocalAlias {
        name: DatabaseTarget,
        operation: Box<LocalAliasOperation>,
    },
    CreateDatabase {
        name: String,
        if_not_exists: bool,
    },
    DropDatabase {
        name: String,
        if_exists: bool,
    },
    AlterDatabase(String),
    StartDatabase(String),
    StopDatabase(String),
    /// A lifecycle command with a parameterized target or additional options.
    DatabaseLifecycle {
        operation: DatabaseOperation,
        target: DatabaseTarget,
        wait: Option<DatabaseWait>,
    },
    CreateUser(String),
    DropUser(String),
    CreateRole(String),
    DropRole(String),
    Permission {
        action: PermissionAction,
        privilege: String,
        role: String,
    },
    ShowWithYield {
        kind: AdminCommandKind,
        /// An optional selector for SHOW DATABASE or SHOW DATABASES.
        database_target: Option<ShowDatabaseTarget>,
        /// An optional alias name for SHOW ALIAS or SHOW ALIASES FOR DATABASE.
        alias_target: Option<DatabaseTarget>,
        /// Optional ID filter for SHOW TRANSACTIONS.
        transaction_targets: Vec<Expr>,
        /// Optional name filter for SHOW SETTINGS. A single expression can return
        /// a string or a list, while comma-separated names are string literals.
        setting_targets: Vec<Expr>,
        /// An explicit category in SHOW FUNCTIONS.
        function_category: Option<ShowFunctionCategory>,
        /// An explicit index type filter in SHOW INDEXES.
        index_type: Option<ShowIndexType>,
        /// An explicit filter in SHOW CONSTRAINTS.
        constraint_filter: Option<ShowConstraintFilter>,
        /// An explicit modifier in SHOW ROLES.
        role_options: Option<ShowRoleOptions>,
        /// Scope and rendering options in SHOW PRIVILEGES.
        privilege_options: Option<ShowPrivilegeOptions>,
        /// Filter functions or procedures by the specified user's privileges.
        executable_by: Option<RoutineExecutableBy>,
        /// An explicit `YIELD *` requests all columns exposed by the backend.
        yield_all: bool,
        yields: Vec<YieldItem>,
        /// Sorting and pagination between YIELD and a following WHERE or RETURN.
        /// YIELD sort expressions can use source column names or their aliases.
        yield_page: Option<Box<ShowYieldPage>>,
        predicate: Option<Expr>,
        projection: Option<ReturnClause>,
        /// Trailing sort keys for the final result stream.
        order_by: Vec<OrderItem>,
        skip: Option<Expr>,
        limit: Option<Expr>,
    },
    TerminateTransactions,
    /// Terminate the transactions identified by these expressions.
    TerminateTransactionsById {
        targets: Vec<Expr>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShowDatabaseTarget {
    /// Each component preserves its identifier boundaries, including quoted dots.
    Name(Vec<String>),
    Parameter(String),
    Default,
    Home,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShowFunctionCategory {
    All,
    BuiltIn,
    UserDefined,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShowIndexType {
    All,
    Range,
    Lookup,
    Fulltext,
    Text,
    Point,
    Vector,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ShowRoleOptions {
    pub selection: Option<ShowRoleSelection>,
    pub details: Option<ShowRoleDetails>,
    pub as_commands: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ShowPrivilegeOptions {
    pub all: bool,
    pub subject: Option<ShowPrivilegeSubject>,
    pub as_commands: bool,
    pub as_revoke_commands: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShowPrivilegeSubject {
    Role(Vec<DatabaseTarget>),
    User(Vec<DatabaseTarget>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShowRoleSelection {
    All,
    Populated,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShowRoleDetails {
    Users,
    AuthRules,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShowConstraintFilter {
    All,
    ByType {
        constraint_type: ShowConstraintType,
        entity: Option<ConstraintEntity>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShowConstraintType {
    Uniqueness,
    Key,
    PropertyExistence,
    PropertyType,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConstraintEntity {
    Node,
    Relationship,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RoutineExecutableBy {
    CurrentUser,
    User(String),
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ShowYieldPage {
    pub order_by: Vec<OrderItem>,
    pub skip: Option<Expr>,
    pub limit: Option<Expr>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum DatabaseOperation {
    Create {
        if_not_exists: bool,
    },
    CreateWithOptions(Box<DatabaseCreateOptions>),
    Drop {
        if_exists: bool,
    },
    DropWithOptions {
        if_exists: bool,
        composite: bool,
        /// An omitted clause delegates alias handling to the backend default.
        aliases: Option<DatabaseDropAliases>,
        /// An omitted clause delegates data handling to the backend default.
        data: Option<DatabaseDropData>,
    },
    Alter {
        if_exists: bool,
        changes: DatabaseAlterChanges,
    },
    Start,
    Stop,
}

#[derive(Debug, Clone, PartialEq)]
pub enum DatabaseAlterChanges {
    Set(Box<DatabaseAlterSettings>),
    RemoveOptions(Vec<String>),
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct DatabaseAlterSettings {
    pub access: Option<DatabaseAccess>,
    pub topology: Option<DatabaseTopology>,
    pub default_language: Option<DatabaseCypherVersion>,
    pub options: Vec<(String, Expr)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DatabaseAccess {
    ReadOnly,
    ReadWrite,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct DatabaseCreateOptions {
    pub composite: bool,
    pub or_replace: bool,
    pub if_not_exists: bool,
    pub default_language: Option<DatabaseCypherVersion>,
    pub topology: Option<DatabaseTopology>,
    pub options: Option<Expr>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DatabaseCypherVersion {
    V5,
    V25,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DatabaseTopology {
    pub primaries: Option<DatabaseReplicaCount>,
    pub secondaries: Option<DatabaseReplicaCount>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DatabaseReplicaCount {
    Literal(u32),
    Parameter(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DatabaseDropAliases {
    Restrict,
    Cascade,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DatabaseDropData {
    Dump,
    Destroy,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DatabaseTarget {
    Name(String),
    /// Components of an explicitly qualified name, in source order.
    Qualified(Vec<String>),
    Parameter(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum LocalAliasOperation {
    Create {
        target: DatabaseTarget,
        if_not_exists: bool,
        or_replace: bool,
        properties: Option<Expr>,
    },
    Alter {
        if_exists: bool,
        target: Option<DatabaseTarget>,
        properties: Option<Expr>,
    },
    Drop {
        if_exists: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DatabaseWait {
    NoWait,
    /// Without a timeout, use the database backend's default.
    Wait {
        seconds: Option<i64>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionAction {
    Grant,
    Deny,
    Revoke,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdminCommandKind {
    Databases,
    Transactions,
    Indexes,
    Constraints,
    Users,
    UsersWithAuth,
    CurrentUser,
    Roles,
    Aliases,
    Settings,
    Privileges,
    SupportedPrivileges,
    Procedures,
    Functions,
    Servers,
}

impl AdminCommandKind {
    pub fn result_columns(self) -> &'static [&'static str] {
        match self {
            Self::Databases => &[
                "name",
                "type",
                "aliases",
                "access",
                "databaseID",
                "serverID",
                "address",
                "role",
                "writer",
                "requestedStatus",
                "currentStatus",
                "statusMessage",
                "default",
                "home",
                "currentPrimariesCount",
                "currentSecondariesCount",
                "currentPropertyShardReplicas",
                "requestedPrimariesCount",
                "requestedSecondariesCount",
                "requestedPropertyShardReplicas",
                "creationTime",
                "lastStartTime",
                "lastStopTime",
                "store",
                "lastCommittedTxn",
                "replicationLag",
                "shardTxnLag",
                "constituents",
                "graphShards",
                "propertyShards",
                "defaultLanguage",
                "options",
            ],
            Self::Transactions => &["transactionId", "username", "status"],
            Self::Indexes => &[
                "id",
                "name",
                "state",
                "populationPercent",
                "type",
                "entityType",
                "labelsOrTypes",
                "properties",
                "indexProvider",
                "owningConstraint",
                "lastRead",
                "readCount",
                "trackedSince",
                "options",
                "failureMessage",
                "createStatement",
            ],
            Self::Constraints => &[
                "id",
                "name",
                "type",
                "entityType",
                "labelsOrTypes",
                "properties",
                "enforcedLabel",
                "classification",
                "ownedIndex",
                "propertyType",
                "options",
                "createStatement",
            ],
            Self::Users | Self::CurrentUser => &[
                "user",
                "roles",
                "passwordChangeRequired",
                "suspended",
                "home",
                "tags",
            ],
            Self::UsersWithAuth => &[
                "user",
                "roles",
                "passwordChangeRequired",
                "suspended",
                "home",
                "provider",
                "auth",
                "tags",
            ],
            Self::Roles => &["role", "member", "authRule", "command"],
            Self::Aliases => &[
                "name",
                "composite",
                "database",
                "location",
                "url",
                "credentials",
                "user",
                "driver",
                "properties",
                "defaultLanguage",
            ],
            Self::Settings => &[
                "name",
                "value",
                "isDynamic",
                "defaultValue",
                "description",
                "startupValue",
                "isExplicitlySet",
                "validValues",
                "isDeprecated",
            ],
            Self::Privileges => &[
                "access",
                "action",
                "resource",
                "graph",
                "segment",
                "role",
                "immutable",
                "user",
                "command",
                "users",
            ],
            Self::SupportedPrivileges => &["action", "qualifier", "target", "scope", "description"],
            Self::Procedures => &[
                "name",
                "description",
                "mode",
                "worksOnSystem",
                "signature",
                "argumentDescription",
                "returnDescription",
                "admin",
                "rolesExecution",
                "rolesBoostedExecution",
                "isDeprecated",
                "deprecatedBy",
                "option",
            ],
            Self::Functions => &[
                "name",
                "category",
                "description",
                "signature",
                "isBuiltIn",
                "argumentDescription",
                "returnDescription",
                "aggregating",
                "rolesExecution",
                "rolesBoostedExecution",
                "isDeprecated",
                "deprecatedBy",
            ],
            Self::Servers => &["name", "address", "state"],
        }
    }
}

impl SchemaCommand {
    pub fn name(&self) -> &'static str {
        match self {
            Self::CreateIndex { .. } => "CREATE INDEX",
            Self::DropIndex { .. } => "DROP INDEX",
            Self::CreateNamedIndex { .. } => "CREATE INDEX",
            Self::CreateVectorIndex { .. } => "CREATE VECTOR INDEX",
            Self::CreateTextIndex { .. } => "CREATE TEXT INDEX",
            Self::CreatePointIndex { .. } => "CREATE POINT INDEX",
            Self::CreateRangeIndex { .. } => "CREATE RANGE INDEX",
            Self::CreateFulltextIndex { .. } => "CREATE FULLTEXT INDEX",
            Self::DropNamedIndex { .. } => "DROP INDEX",
            Self::CreateNamedNodeConstraint { .. } => "CREATE CONSTRAINT",
            Self::CreateNamedRelationshipConstraint { .. } => "CREATE CONSTRAINT",
            Self::DropNamedConstraint { .. } => "DROP CONSTRAINT",
            Self::CreateNodeConstraint { .. } | Self::CreateRelationshipConstraint { .. } => {
                "CREATE CONSTRAINT"
            }
            Self::DropNodeConstraint { .. } | Self::DropRelationshipConstraint { .. } => {
                "DROP CONSTRAINT"
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnionClause {
    pub all: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CreateClause {
    pub unique: bool,
    pub patterns: Vec<Pattern>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MergeClause {
    pub pattern: Pattern,
    pub actions: Vec<MergeAction>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MergeAction {
    pub kind: MergeActionKind,
    pub items: Vec<SetItem>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeActionKind {
    OnMatch,
    OnCreate,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SetClause {
    pub items: Vec<SetItem>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SetItem {
    Property {
        property: Expr,
        value: Expr,
    },
    AllProperties {
        variable: String,
        value: Expr,
    },
    MergeProperties {
        variable: String,
        value: Expr,
    },
    Labels {
        variable: String,
        labels: Vec<String>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct RemoveClause {
    pub items: Vec<RemoveItem>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum RemoveItem {
    Property(Expr),
    Labels {
        variable: String,
        labels: Vec<String>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct DeleteClause {
    pub detach: bool,
    pub expressions: Vec<Expr>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct UnwindClause {
    pub expr: Expr,
    pub alias: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ForeachClause {
    pub variable: String,
    pub expression: Expr,
    pub clauses: Vec<Clause>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LoadCsvClause {
    pub with_headers: bool,
    pub url: Expr,
    pub variable: String,
    pub field_terminator: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StartClause {
    pub points: Vec<StartPoint>,
    pub predicate: Option<Expr>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StartPoint {
    pub variable: String,
    pub entity: StartEntity,
    pub lookup: StartLookup,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartEntity {
    Node,
    Relationship,
}

#[derive(Debug, Clone, PartialEq)]
pub enum StartLookup {
    All,
    Ids(Vec<i64>),
    Index {
        name: String,
        property: Option<String>,
        value: Expr,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct CallClause {
    pub name: String,
    pub arguments: Vec<Expr>,
    pub yields: Vec<YieldItem>,
    pub predicate: Option<Expr>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct YieldItem {
    pub field: String,
    pub alias: Option<String>,
}

impl YieldItem {
    pub fn binding(&self) -> &str {
        self.alias.as_deref().unwrap_or(&self.field)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct OrderItem {
    pub expr: Expr,
    pub desc: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MatchClause {
    pub optional: bool,
    pub patterns: Vec<Pattern>,
    pub hints: Vec<MatchHint>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MatchHint {
    Index {
        variable: String,
        label: String,
        property: String,
    },
    Scan {
        variable: String,
        label: String,
    },
    Join {
        variables: Vec<String>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Pattern {
    pub path_variable: Option<String>,
    pub anchor: NodePattern,
    pub chain: Vec<RelChain>,
    pub shortest: Option<ShortestPathMode>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShortestPathMode {
    Single,
    All,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RelChain {
    pub rel: RelPattern,
    pub node: NodePattern,
}

#[derive(Debug, Clone, PartialEq)]
pub struct NodePattern {
    pub var: Option<String>,
    pub labels: Vec<String>,
    /// Property equalities encoded by a `{key: value, ...}` literal
    /// inside the node pattern. The lowerer turns each entry into a
    /// `Filter` predicate of the form `var.key = value`.
    pub properties: Vec<(String, Expr)>,
    /// A parameter supplying the complete property map at runtime.
    pub property_map: Option<Expr>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RelPattern {
    pub var: Option<String>,
    pub direction: Direction,
    pub types: Vec<String>,
    /// Same shape as `NodePattern.properties` for relationship
    /// property equalities.
    pub properties: Vec<(String, Expr)>,
    /// A parameter supplying the complete property map at runtime.
    pub property_map: Option<Expr>,
    pub range: Option<RelationshipRange>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RelationshipRange {
    pub start: Option<u64>,
    pub end: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Outgoing,
    Incoming,
    Undirected,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ReturnClause {
    pub distinct: bool,
    /// Preserve every variable currently in scope before adding explicit items.
    pub include_existing: bool,
    pub items: Vec<ReturnItem>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ReturnItem {
    pub expr: Expr,
    pub alias: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WhenClause {
    pub branches: Vec<WhenBranch>,
    pub else_branch: Option<Vec<Clause>>,
}

/// The UNION arms that supply a query body's final result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubqueryImports {
    All,
    Named(Vec<String>),
}

pub(crate) fn subquery_body(clauses: &[Clause]) -> (Option<&SubqueryImports>, &[Clause]) {
    match clauses.split_first() {
        Some((Clause::SubqueryScope(imports), body)) => (Some(imports), body),
        _ => (None, clauses),
    }
}

pub(crate) fn terminal_clause(clauses: &[Clause]) -> Option<&Clause> {
    clauses.iter().rev().find(|clause| {
        !matches!(
            clause,
            Clause::OrderBy(_) | Clause::Skip(_) | Clause::Limit(_)
        )
    })
}

pub(crate) fn is_unit_clause(clause: &Clause) -> bool {
    match clause {
        Clause::Finish
        | Clause::Create(_)
        | Clause::Insert(_)
        | Clause::Replace(_)
        | Clause::Merge(_)
        | Clause::Set(_)
        | Clause::Remove(_)
        | Clause::Delete(_)
        | Clause::Foreach(_)
        | Clause::When(_) => true,
        Clause::QueryBlock(clauses) => final_query_branches(clauses)
            .all(|branch| terminal_clause(branch).is_some_and(is_unit_clause)),
        Clause::Subquery(clauses)
        | Clause::OptionalSubquery(clauses)
        | Clause::SubqueryInTransactions { clauses, .. } => {
            let (_, body) = subquery_body(clauses);
            final_query_branches(body)
                .all(|branch| terminal_clause(branch).is_some_and(is_unit_clause))
        }
        Clause::Call(call) => call.yields.is_empty(),
        _ => false,
    }
}

pub(crate) fn can_end_query(clause: &Clause) -> bool {
    match clause {
        Clause::Return(_) => true,
        Clause::QueryBlock(clauses) => final_query_branches(clauses)
            .all(|branch| terminal_clause(branch).is_some_and(can_end_query)),
        _ => is_unit_clause(clause),
    }
}

pub(crate) fn final_query_branches(clauses: &[Clause]) -> impl Iterator<Item = &[Clause]> {
    clauses
        .rsplit(|clause| matches!(clause, Clause::Next))
        .next()
        .unwrap_or_default()
        .split(|clause| matches!(clause, Clause::Union(_)))
}

#[derive(Debug, Clone, PartialEq)]
pub struct WhenBranch {
    pub predicate: Expr,
    pub clauses: Vec<Clause>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Expr {
    Literal(Literal),
    List(Vec<Expr>),
    Map(Vec<(String, Expr)>),
    Variable(String),
    Param(String),
    FunctionCall {
        name: String,
        distinct: bool,
        arguments: FunctionArguments,
    },
    Subquery {
        kind: SubqueryExprKind,
        clauses: Vec<Clause>,
    },
    ListComprehension {
        variable: String,
        source: Box<Expr>,
        predicate: Option<Box<Expr>>,
        projection: Option<Box<Expr>>,
    },
    CollectionPredicate {
        kind: CollectionPredicateKind,
        variable: String,
        source: Box<Expr>,
        predicate: Option<Box<Expr>>,
    },
    PatternComprehension {
        path_variable: Option<String>,
        pattern: Box<Pattern>,
        predicate: Option<Box<Expr>>,
        projection: Box<Expr>,
    },
    PatternExpression {
        pattern: Box<Pattern>,
    },
    Filter {
        variable: String,
        source: Box<Expr>,
        predicate: Option<Box<Expr>>,
    },
    Extract {
        variable: String,
        source: Box<Expr>,
        projection: Option<Box<Expr>>,
    },
    Reduce {
        accumulator: String,
        initial: Box<Expr>,
        variable: String,
        source: Box<Expr>,
        expression: Option<Box<Expr>>,
    },
    Case {
        operand: Option<Box<Expr>>,
        alternatives: Vec<CaseAlternative>,
        else_expr: Option<Box<Expr>>,
    },
    Property {
        base: Box<Expr>,
        key: String,
    },
    LabelPredicate {
        expression: Box<Expr>,
        labels: Vec<String>,
    },
    Subscript {
        base: Box<Expr>,
        index: Box<Expr>,
    },
    Slice {
        base: Box<Expr>,
        start: Option<Box<Expr>>,
        end: Option<Box<Expr>>,
    },
    MapProjection {
        base: Box<Expr>,
        items: Vec<MapProjectionItem>,
    },
    ComparisonChain {
        operators: Vec<BinOp>,
        arguments: Vec<Expr>,
    },
    Binary {
        op: BinOp,
        lhs: Box<Expr>,
        rhs: Box<Expr>,
    },
    Unary {
        op: UnOp,
        operand: Box<Expr>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubqueryExprKind {
    Exists,
    Count,
}

#[derive(Debug, Clone, PartialEq)]
pub enum FunctionArguments {
    Expressions(Vec<Expr>),
    Wildcard,
}

#[derive(Debug, Clone, PartialEq)]
pub enum MapProjectionItem {
    Literal { key: String, value: Expr },
    Property(String),
    Variable(String),
    AllProperties,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CollectionPredicateKind {
    All,
    Any,
    None,
    Single,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CaseAlternative {
    pub when: Expr,
    pub then: Expr,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Literal {
    Int(i64),
    Float(f64),
    String(String),
    Bool(bool),
    Null,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinOp {
    Eq,
    Neq,
    Lt,
    Lte,
    Gt,
    Gte,
    And,
    Xor,
    Or,
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Pow,
    RegexMatch,
    In,
    StartsWith,
    EndsWith,
    Contains,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnOp {
    Not,
    Pos,
    Neg,
    IsNull,
    IsNotNull,
}
