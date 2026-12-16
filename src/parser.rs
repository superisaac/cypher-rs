use pest::iterators::Pair;
use pest::Parser as _;
use pest_derive::Parser;

use crate::ast::*;
use crate::error::ParseError;

#[derive(Parser)]
#[grammar = "cypher.pest"]
pub(crate) struct CypherParser;

/// Parse an openCypher query string into a [`Query`] AST.
///
/// See the crate root for supported features and limitations.
pub fn parse(input: &str) -> Result<Query, ParseError> {
    let mut pairs = CypherParser::parse(Rule::query, input)?;
    let query_pair = pairs
        .next()
        .ok_or_else(|| ParseError::Unexpected("empty parse".into()))?;

    let mut statements = Vec::new();
    for inner in query_pair.into_inner() {
        match inner.as_rule() {
            Rule::EOI => continue,
            Rule::statement => statements.push(walk_statement(inner)?),
            r => return Err(unexpected("clause", r)),
        }
    }
    let mut statements = statements.into_iter();
    let first = statements
        .next()
        .ok_or_else(|| ParseError::Unexpected("query: missing statement".into()))?;
    let (additional_statement_options, additional_statements) = statements
        .map(|statement| (statement.options, statement.clauses))
        .unzip();
    Ok(Query {
        options: first.options,
        clauses: first.clauses,
        additional_statements,
        additional_statement_options,
    })
}

struct ParsedStatement {
    options: Vec<QueryOption>,
    clauses: Vec<Clause>,
}

fn walk_statement(pair: Pair<Rule>) -> Result<ParsedStatement, ParseError> {
    let statement = pair.clone();
    let mut options = Vec::new();
    let mut clauses = Vec::new();
    for inner in pair.into_inner() {
        match inner.as_rule() {
            Rule::explain_option => options.push(QueryOption::Explain),
            Rule::profile_option => options.push(QueryOption::Profile),
            Rule::cypher_option => options.push(walk_cypher_option(inner)?),
            Rule::query_option => options.push(walk_query_option(inner)?),
            Rule::create_vector_index_command
            | Rule::create_text_index_command
            | Rule::create_point_index_command
            | Rule::create_range_index_command
            | Rule::create_fulltext_index_command
            | Rule::create_named_index_command
            | Rule::drop_named_index_command
            | Rule::create_named_constraint_command
            | Rule::create_named_rel_constraint_command
            | Rule::drop_named_constraint_command => {
                clauses.push(Clause::SchemaCommand(walk_named_index_command(inner)?));
            }
            Rule::create_index_command | Rule::drop_index_command => {
                clauses.push(Clause::SchemaCommand(walk_index_command(inner)?));
            }
            Rule::create_constraint_command | Rule::drop_constraint_command => {
                clauses.push(Clause::SchemaCommand(walk_constraint_command(inner)?));
            }
            Rule::admin_command => clauses.push(Clause::AdminCommand(walk_admin_command(inner)?)),
            _ => clauses.push(walk_clause(inner)?),
        }
    }
    let version_count = options
        .iter()
        .filter(|option| {
            matches!(
                option,
                QueryOption::Cypher {
                    version: Some(_),
                    ..
                }
            )
        })
        .count();
    if version_count > 1 {
        return Err(ParseError::Unexpected(
            "a statement may contain only one CYPHER version declaration".into(),
        ));
    }
    let explain_count = options
        .iter()
        .filter(|option| matches!(option, QueryOption::Explain))
        .count();
    let profile_count = options
        .iter()
        .filter(|option| matches!(option, QueryOption::Profile))
        .count();
    let periodic_commit_count = options
        .iter()
        .filter(|option| matches!(option, QueryOption::UsingPeriodicCommit { .. }))
        .count();
    if explain_count > 1 || profile_count > 1 || periodic_commit_count > 1 {
        return Err(ParseError::Unexpected(
            "a statement may contain only one EXPLAIN, PROFILE, and USING PERIODIC COMMIT option"
                .into(),
        ));
    }
    if let Some(version) = options.iter().find_map(|option| match option {
        QueryOption::Cypher {
            version: Some(version),
            ..
        } => Some(version.as_str()),
        _ => None,
    }) {
        if cypher_major_version(version) != Some(25) {
            if let Some(span) = cypher25_syntax_span(statement.clone()) {
                return Err(pest::error::Error::new_from_span(
                    pest::error::ErrorVariant::CustomError {
                        message: format!("Cypher 25 syntax requires CYPHER 25, found `{version}`"),
                    },
                    span,
                )
                .into());
            }
        } else if let Some(span) = unscoped_call_with_next(statement) {
            return Err(pest::error::Error::new_from_span(
                pest::error::ErrorVariant::CustomError {
                    message:
                        "CALL containing NEXT requires a variable scope clause, such as CALL ()"
                            .into(),
                },
                span,
            )
            .into());
        }
    }
    if matches!(clauses.as_slice(), [Clause::SchemaCommand(_)]) {
        return Ok(ParsedStatement { options, clauses });
    }
    validate_clause_placement(&clauses)?;
    Ok(ParsedStatement { options, clauses })
}

fn unscoped_call_with_next(pair: Pair<'_, Rule>) -> Option<pest::Span<'_>> {
    fn contains_next(pair: Pair<'_, Rule>) -> bool {
        match pair.as_rule() {
            Rule::next_clause => true,
            Rule::call_clause | Rule::subquery_expression => false,
            _ => pair.into_inner().any(contains_next),
        }
    }

    if matches!(
        pair.as_rule(),
        Rule::call_subquery | Rule::optional_call_subquery
    ) && !pair
        .clone()
        .into_inner()
        .any(|part| part.as_rule() == Rule::call_scope)
        && pair.clone().into_inner().any(contains_next)
    {
        return Some(pair.as_span());
    }
    pair.into_inner().find_map(unscoped_call_with_next)
}

fn cypher25_syntax_span(pair: Pair<'_, Rule>) -> Option<pest::Span<'_>> {
    match pair.as_rule() {
        Rule::query_block => Some(pair.as_span()),
        Rule::let_clause
        | Rule::use_clause
        | Rule::when_branch
        | Rule::next_clause
        | Rule::finish_clause
        | Rule::insert_clause
        | Rule::replace_clause
        | Rule::show_role_commands
        | Rule::show_privilege_commands
        | Rule::call_subquery
        | Rule::optional_call_subquery
        | Rule::subquery_expression => pair.into_inner().next().map(|keyword| keyword.as_span()),
        _ => pair.into_inner().find_map(cypher25_syntax_span),
    }
}

fn walk_admin_command(pair: Pair<Rule>) -> Result<AdminCommand, ParseError> {
    let mut kind = None;
    let mut database_target = None;
    let mut alias_target = None;
    let mut yield_all = false;
    let mut yields = Vec::new();
    let mut yield_page = None;
    let mut predicate = None;
    let mut projection = None;
    let mut order_by = Vec::new();
    let mut skip = None;
    let mut limit = None;
    let mut terminate = false;
    let mut transaction_targets = Vec::new();
    let mut setting_targets = Vec::new();
    let mut function_category = None;
    let mut index_type = None;
    let mut constraint_filter = None;
    let mut role_options = None;
    let mut privilege_options = None;
    let mut executable_by = None;
    let mut create = false;
    let mut drop = false;
    let mut create_user = false;
    let mut drop_user = false;
    let mut create_role = false;
    let mut drop_role = false;
    let mut command_name = None;
    let mut permission_action = None;
    let mut permission_names = Vec::new();
    for part in pair.into_inner() {
        match part.as_rule() {
            Rule::database_lifecycle_command => return walk_database_lifecycle(part),
            Rule::alter_database_command => return walk_alter_database(part),
            Rule::alias_command => return walk_alias_command(first_inner(part, "alias command")?),
            Rule::kw_terminate => terminate = true,
            Rule::transaction_targets => {
                transaction_targets = first_inner(part, "transaction IDs")?
                    .into_inner()
                    .map(walk_expr)
                    .collect::<Result<_, _>>()?;
            }
            Rule::kw_create => create = true,
            Rule::kw_drop => drop = true,
            Rule::kw_grant => permission_action = Some(PermissionAction::Grant),
            Rule::kw_deny => permission_action = Some(PermissionAction::Deny),
            Rule::kw_revoke => permission_action = Some(PermissionAction::Revoke),
            Rule::kw_to => {}
            Rule::kw_user if create => create_user = true,
            Rule::kw_user if drop => drop_user = true,
            Rule::kw_role if create => create_role = true,
            Rule::kw_role if drop => drop_role = true,
            Rule::ident => {
                let name = ident_name(part);
                permission_names.push(name.clone());
                command_name = Some(name);
            }
            Rule::show_database_target => {
                kind = Some(AdminCommandKind::Databases);
                database_target = walk_show_database_target(part)?;
            }
            Rule::kw_transactions | Rule::kw_transaction => {
                kind = Some(AdminCommandKind::Transactions)
            }
            Rule::kw_indexes | Rule::kw_index => kind = Some(AdminCommandKind::Indexes),
            Rule::show_index_type => {
                index_type = Some(match first_inner(part, "index type")?.as_rule() {
                    Rule::kw_all => ShowIndexType::All,
                    Rule::kw_range => ShowIndexType::Range,
                    Rule::kw_lookup => ShowIndexType::Lookup,
                    Rule::kw_fulltext => ShowIndexType::Fulltext,
                    Rule::kw_text => ShowIndexType::Text,
                    Rule::kw_point => ShowIndexType::Point,
                    Rule::kw_vector => ShowIndexType::Vector,
                    rule => return Err(unexpected("index type", rule)),
                });
            }
            Rule::kw_constraints | Rule::kw_constraint => {
                kind = Some(AdminCommandKind::Constraints)
            }
            Rule::show_constraint_filter => {
                constraint_filter = Some(walk_show_constraint_filter(part)?)
            }
            Rule::show_users_target => {
                let mut parts = part.into_inner();
                kind = Some(match parts.next().map(|part| part.as_rule()) {
                    Some(Rule::kw_current) => AdminCommandKind::CurrentUser,
                    Some(Rule::kw_user | Rule::kw_users)
                        if parts.any(|part| part.as_rule() == Rule::kw_auth) =>
                    {
                        AdminCommandKind::UsersWithAuth
                    }
                    Some(Rule::kw_user | Rule::kw_users) => AdminCommandKind::Users,
                    _ => return Err(ParseError::Unexpected("missing SHOW USER target".into())),
                });
            }
            Rule::show_roles_target => {
                kind = Some(AdminCommandKind::Roles);
                let mut options = ShowRoleOptions::default();
                for modifier in part.into_inner() {
                    match modifier.as_rule() {
                        Rule::kw_all => options.selection = Some(ShowRoleSelection::All),
                        Rule::kw_populated => {
                            options.selection = Some(ShowRoleSelection::Populated)
                        }
                        Rule::show_role_details => {
                            options.details = Some(
                                match modifier.into_inner().nth(1).map(|part| part.as_rule()) {
                                    Some(Rule::kw_user | Rule::kw_users) => ShowRoleDetails::Users,
                                    Some(Rule::kw_auth) => ShowRoleDetails::AuthRules,
                                    _ => {
                                        return Err(ParseError::Unexpected(
                                            "missing SHOW ROLES details".into(),
                                        ))
                                    }
                                },
                            );
                        }
                        Rule::show_role_commands => options.as_commands = true,
                        Rule::kw_role | Rule::kw_roles => {}
                        rule => return Err(unexpected("SHOW ROLES modifier", rule)),
                    }
                }
                if options != ShowRoleOptions::default() {
                    role_options = Some(options);
                }
            }
            Rule::show_privileges_target => {
                let mut options = ShowPrivilegeOptions::default();
                kind = Some(AdminCommandKind::Privileges);
                for modifier in part.into_inner() {
                    match modifier.as_rule() {
                        Rule::kw_supported => kind = Some(AdminCommandKind::SupportedPrivileges),
                        Rule::kw_all => options.all = true,
                        Rule::show_privilege_subject => {
                            let mut values = modifier.into_inner();
                            let subject = values.next().ok_or_else(|| {
                                ParseError::Unexpected("missing privilege subject".into())
                            })?;
                            let names =
                                values.map(walk_database_target).collect::<Result<_, _>>()?;
                            options.subject = Some(match subject.as_rule() {
                                Rule::kw_role | Rule::kw_roles => ShowPrivilegeSubject::Role(names),
                                Rule::kw_user | Rule::kw_users => ShowPrivilegeSubject::User(names),
                                rule => return Err(unexpected("privilege subject", rule)),
                            });
                        }
                        Rule::show_privilege_commands => {
                            options.as_revoke_commands = modifier
                                .into_inner()
                                .any(|part| part.as_rule() == Rule::kw_revoke);
                            options.as_commands = true;
                        }
                        Rule::kw_privilege | Rule::kw_privileges => {}
                        rule => return Err(unexpected("SHOW PRIVILEGES modifier", rule)),
                    }
                }
                if options != ShowPrivilegeOptions::default() {
                    privilege_options = Some(options);
                }
            }
            Rule::show_alias_target => {
                kind = Some(AdminCommandKind::Aliases);
                alias_target = part
                    .into_inner()
                    .find(|target| target.as_rule() == Rule::alias_database_name)
                    .map(walk_database_target)
                    .transpose()?;
            }
            Rule::kw_settings | Rule::kw_setting => kind = Some(AdminCommandKind::Settings),
            Rule::setting_targets => {
                setting_targets = part.into_inner().map(walk_expr).collect::<Result<_, _>>()?;
            }
            Rule::kw_privileges => kind = Some(AdminCommandKind::Privileges),
            Rule::kw_procedures | Rule::kw_procedure => kind = Some(AdminCommandKind::Procedures),
            Rule::kw_functions | Rule::kw_function => kind = Some(AdminCommandKind::Functions),
            Rule::routine_function_category => {
                function_category = Some(match first_inner(part, "function category")?.as_rule() {
                    Rule::kw_all => ShowFunctionCategory::All,
                    Rule::kw_built => ShowFunctionCategory::BuiltIn,
                    Rule::kw_user => ShowFunctionCategory::UserDefined,
                    rule => return Err(unexpected("function category", rule)),
                });
            }
            Rule::routine_executable => {
                executable_by = Some(match part.into_inner().nth(2) {
                    None => RoutineExecutableBy::CurrentUser,
                    Some(user) if user.as_rule() == Rule::routine_current_user => {
                        RoutineExecutableBy::CurrentUser
                    }
                    Some(user) => RoutineExecutableBy::User(ident_name(user)),
                });
            }
            Rule::kw_servers => kind = Some(AdminCommandKind::Servers),
            Rule::show_yield_body => {
                let body = first_inner(part, "SHOW YIELD")?;
                if body.as_rule() == Rule::wildcard_argument {
                    yield_all = true;
                } else {
                    let items = first_inner(body, "SHOW YIELD")?;
                    if items.as_rule() == Rule::yield_items {
                        yields = items
                            .into_inner()
                            .map(walk_yield_item)
                            .collect::<Result<_, _>>()?;
                    }
                }
            }
            Rule::show_yield_page => {
                let mut page = ShowYieldPage::default();
                for modifier in part.into_inner() {
                    match modifier.as_rule() {
                        Rule::order_by_clause => page.order_by = walk_order_by(modifier)?,
                        Rule::show_skip_clause => page.skip = Some(walk_clause_expr(modifier)?),
                        Rule::limit_clause => page.limit = Some(walk_clause_expr(modifier)?),
                        rule => return Err(unexpected("SHOW YIELD pagination", rule)),
                    }
                }
                yield_page = Some(Box::new(page));
            }
            Rule::expr => predicate = Some(walk_expr(part)?),
            Rule::return_items => projection = Some(walk_return_items(part)?),
            Rule::order_by_clause => order_by = walk_order_by(part)?,
            Rule::show_skip_clause => skip = Some(walk_clause_expr(part)?),
            Rule::limit_clause => limit = Some(walk_clause_expr(part)?),
            _ => {}
        }
    }
    if terminate {
        return Ok(if transaction_targets.is_empty() {
            AdminCommand::TerminateTransactions
        } else {
            AdminCommand::TerminateTransactionsById {
                targets: transaction_targets,
            }
        });
    }
    if let Some(action) = permission_action {
        if permission_names.len() != 2 {
            return Err(ParseError::Unexpected(
                "permission command: expected privilege and role".into(),
            ));
        }
        return Ok(AdminCommand::Permission {
            action,
            privilege: permission_names[0].clone(),
            role: permission_names[1].clone(),
        });
    }
    if create_user {
        return Ok(AdminCommand::CreateUser(command_name.ok_or_else(|| {
            ParseError::Unexpected("CREATE USER: missing name".into())
        })?));
    }
    if drop_user {
        return Ok(AdminCommand::DropUser(command_name.ok_or_else(|| {
            ParseError::Unexpected("DROP USER: missing name".into())
        })?));
    }
    if create_role {
        return Ok(AdminCommand::CreateRole(command_name.ok_or_else(|| {
            ParseError::Unexpected("CREATE ROLE: missing name".into())
        })?));
    }
    if drop_role {
        return Ok(AdminCommand::DropRole(command_name.ok_or_else(|| {
            ParseError::Unexpected("DROP ROLE: missing name".into())
        })?));
    }
    let kind = kind.ok_or_else(|| ParseError::Unexpected("SHOW: missing target".into()))?;
    if database_target.is_some()
        || alias_target.is_some()
        || yield_all
        || !transaction_targets.is_empty()
        || !setting_targets.is_empty()
        || function_category.is_some()
        || index_type.is_some()
        || constraint_filter.is_some()
        || role_options.is_some()
        || privilege_options.is_some()
        || executable_by.is_some()
        || !yields.is_empty()
        || yield_page.is_some()
        || predicate.is_some()
        || projection.is_some()
        || !order_by.is_empty()
        || skip.is_some()
        || limit.is_some()
    {
        crate::sema::check_show_yields(
            kind,
            database_target.as_ref(),
            role_options,
            privilege_options.as_ref(),
            yield_all,
            &yields,
        )
        .map_err(|issue| ParseError::Unexpected(issue.message))?;
        let visible_columns = crate::sema::show_result_columns(
            kind,
            database_target.as_ref(),
            role_options,
            privilege_options.as_ref(),
            yield_all,
            &yields,
        );
        let mut yield_columns = visible_columns.clone();
        yield_columns.extend(yields.iter().map(|item| item.field.clone()));
        if let Some(projection) = &projection {
            if projection.items.iter().any(|item| {
                let mut names = Vec::new();
                collect_expr_variables(&item.expr, &mut names);
                names.iter().any(|name| !visible_columns.contains(name))
            }) {
                return Err(ParseError::Unexpected(
                    "SHOW RETURN: unknown result column".into(),
                ));
            }
        }
        if let Some(predicate) = &predicate {
            let mut names = Vec::new();
            collect_expr_variables(predicate, &mut names);
            if names.iter().any(|name| !yield_columns.contains(name)) {
                return Err(ParseError::Unexpected(
                    "SHOW WHERE: unknown result column".into(),
                ));
            }
        }
        let schema = crate::sema::PermissiveSchema;
        let mut issues = Vec::new();
        if let Some(page) = &yield_page {
            crate::sema::check_show_order_by(
                None,
                false,
                &page.order_by,
                &yield_columns,
                &schema,
                &mut issues,
            );
        }
        if !order_by.is_empty() {
            let aggregates = crate::sema::check_show_projection(
                projection.as_ref(),
                &visible_columns,
                &schema,
                &mut Vec::new(),
            );
            crate::sema::check_show_order_by(
                projection.as_ref(),
                aggregates,
                &order_by,
                if projection.is_some() {
                    &visible_columns
                } else {
                    &yield_columns
                },
                &schema,
                &mut issues,
            );
        }
        for issue in issues {
            match issue.code {
                "unbound-variable" => {
                    return Err(ParseError::Unexpected(
                        "SHOW ORDER BY: unknown result column".into(),
                    ))
                }
                "INVALID_SHOW_ORDER_AGGREGATION" => {
                    return Err(ParseError::Unexpected(issue.message));
                }
                _ => {}
            }
        }
        return Ok(AdminCommand::ShowWithYield {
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
        });
    }
    Ok(match kind {
        AdminCommandKind::Databases => AdminCommand::ShowDatabases,
        AdminCommandKind::Transactions => AdminCommand::ShowTransactions,
        AdminCommandKind::Indexes => AdminCommand::ShowIndexes,
        AdminCommandKind::Constraints => AdminCommand::ShowConstraints,
        AdminCommandKind::Users => AdminCommand::ShowUsers,
        AdminCommandKind::UsersWithAuth => AdminCommand::ShowUsersWithAuth,
        AdminCommandKind::CurrentUser => AdminCommand::ShowCurrentUser,
        AdminCommandKind::Roles => AdminCommand::ShowRoles,
        AdminCommandKind::Aliases => AdminCommand::ShowAliases,
        AdminCommandKind::Settings => AdminCommand::ShowSettings,
        AdminCommandKind::Privileges => AdminCommand::ShowPrivileges,
        AdminCommandKind::SupportedPrivileges => AdminCommand::ShowSupportedPrivileges,
        AdminCommandKind::Procedures => AdminCommand::ShowProcedures,
        AdminCommandKind::Functions => AdminCommand::ShowFunctions,
        AdminCommandKind::Servers => AdminCommand::ShowServers,
    })
}

fn walk_show_constraint_filter(pair: Pair<Rule>) -> Result<ShowConstraintFilter, ParseError> {
    let mut parts = pair.into_inner();
    let first = parts
        .next()
        .ok_or_else(|| ParseError::Unexpected("missing constraint filter".into()))?;
    let entity = match first.as_rule() {
        Rule::kw_all => return Ok(ShowConstraintFilter::All),
        Rule::kw_node => Some(ConstraintEntity::Node),
        Rule::kw_relationship | Rule::kw_rel => Some(ConstraintEntity::Relationship),
        _ => None,
    };
    let last = parts.next_back().unwrap_or(first);
    let constraint_type = match last.as_rule() {
        Rule::kw_unique | Rule::kw_uniqueness => ShowConstraintType::Uniqueness,
        Rule::kw_key => ShowConstraintType::Key,
        Rule::kw_exist | Rule::kw_existence => ShowConstraintType::PropertyExistence,
        Rule::kw_type => ShowConstraintType::PropertyType,
        rule => return Err(unexpected("constraint type", rule)),
    };
    Ok(ShowConstraintFilter::ByType {
        constraint_type,
        entity,
    })
}

fn walk_show_database_target(pair: Pair<Rule>) -> Result<Option<ShowDatabaseTarget>, ParseError> {
    let mut parts = pair.into_inner();
    let first = parts
        .next()
        .ok_or_else(|| ParseError::Unexpected("missing SHOW DATABASE target".into()))?;
    match first.as_rule() {
        Rule::kw_default => Ok(Some(ShowDatabaseTarget::Default)),
        Rule::kw_home => Ok(Some(ShowDatabaseTarget::Home)),
        Rule::kw_database | Rule::kw_databases => {
            let Some(name) = parts.next() else {
                return Ok(None);
            };
            let mut components = name.into_inner().peekable();
            if let Some(parameter) =
                components.next_if(|part| part.as_rule() == Rule::database_parameter)
            {
                return Ok(Some(ShowDatabaseTarget::Parameter(ident_name(
                    first_inner(parameter, "database parameter")?,
                ))));
            }
            Ok(Some(ShowDatabaseTarget::Name(
                components.map(ident_name).collect(),
            )))
        }
        rule => Err(unexpected("SHOW DATABASE target", rule)),
    }
}

fn walk_alias_command(pair: Pair<Rule>) -> Result<AdminCommand, ParseError> {
    let rule = pair.as_rule();
    let mut parts = pair.into_inner().skip(1).peekable();
    let or_replace = parts
        .next_if(|part| part.as_rule() == Rule::database_or_replace)
        .is_some();
    parts.next(); // ALIAS
    let name = parts
        .next()
        .ok_or_else(|| ParseError::Unexpected("missing alias name".into()))?;
    if name.as_rule() == Rule::ident {
        let name = ident_name(name);
        return Ok(match rule {
            Rule::create_alias_command => AdminCommand::CreateAlias(name),
            Rule::alter_alias_command => AdminCommand::AlterAlias(name),
            Rule::drop_alias_command => AdminCommand::DropAlias(name),
            rule => return Err(unexpected("alias command", rule)),
        });
    }
    let name = walk_database_target(name)?;
    let operation = match rule {
        Rule::create_alias_command => {
            let if_not_exists = parts
                .next_if(|part| part.as_rule() == Rule::database_if_not_exists)
                .is_some();
            if if_not_exists && or_replace {
                return Err(ParseError::Unexpected(
                    "CREATE ALIAS cannot combine OR REPLACE and IF NOT EXISTS".into(),
                ));
            }
            let target = parts
                .nth(2)
                .ok_or_else(|| ParseError::Unexpected("missing alias target".into()))?;
            LocalAliasOperation::Create {
                target: walk_database_target(target)?,
                if_not_exists,
                or_replace,
                properties: parts.next().map(walk_admin_map).transpose()?,
            }
        }
        Rule::alter_alias_command => {
            let if_exists = parts
                .next_if(|part| part.as_rule() == Rule::database_if_exists)
                .is_some();
            let mut target = None;
            let mut properties = None;
            for part in parts.skip(2) {
                match part.as_rule() {
                    Rule::alias_target if target.is_none() => {
                        let value = part
                            .into_inner()
                            .nth(1)
                            .ok_or_else(|| ParseError::Unexpected("missing alias target".into()))?;
                        target = Some(walk_database_target(value)?);
                    }
                    Rule::alias_properties if properties.is_none() => {
                        properties = Some(walk_admin_map(part)?)
                    }
                    Rule::alias_target => {
                        return Err(ParseError::Unexpected(
                            "duplicate alias TARGET clause".into(),
                        ))
                    }
                    Rule::alias_properties => {
                        return Err(ParseError::Unexpected(
                            "duplicate alias PROPERTIES clause".into(),
                        ))
                    }
                    rule => return Err(unexpected("ALTER ALIAS option", rule)),
                }
            }
            LocalAliasOperation::Alter {
                if_exists,
                target,
                properties,
            }
        }
        Rule::drop_alias_command => LocalAliasOperation::Drop {
            if_exists: parts
                .next_if(|part| part.as_rule() == Rule::database_if_exists)
                .is_some(),
        },
        rule => return Err(unexpected("alias command", rule)),
    };
    Ok(AdminCommand::LocalAlias {
        name,
        operation: Box::new(operation),
    })
}

fn walk_admin_map(pair: Pair<Rule>) -> Result<Expr, ParseError> {
    let value = pair
        .into_inner()
        .nth(1)
        .ok_or_else(|| ParseError::Unexpected("missing administration map".into()))?;
    if value.as_rule() == Rule::database_parameter {
        Ok(Expr::Param(ident_name(first_inner(
            value,
            "administration map parameter",
        )?)))
    } else {
        walk_expr(value)
    }
}

fn walk_database_lifecycle(pair: Pair<Rule>) -> Result<AdminCommand, ParseError> {
    let mut parts = pair.into_inner();
    let command = parts
        .next()
        .ok_or_else(|| ParseError::Unexpected("missing database lifecycle operation".into()))?;
    let rule = command.as_rule();
    let mut operands = command.into_inner().skip(1).peekable();
    let or_replace = operands
        .next_if(|part| part.as_rule() == Rule::database_or_replace)
        .is_some();
    let composite = operands
        .next_if(|part| part.as_rule() == Rule::kw_composite)
        .is_some();
    operands.next(); // DATABASE
    let target = operands
        .next()
        .ok_or_else(|| ParseError::Unexpected("missing database name".into()))?;
    let target = walk_database_target(target)?;
    let operation = match rule {
        Rule::create_database => walk_database_create_options(composite, or_replace, operands)?,
        Rule::drop_database => {
            let mut if_exists = false;
            let mut aliases = None;
            let mut data = None;
            for operand in operands {
                match operand.as_rule() {
                    Rule::kw_if => if_exists = true,
                    Rule::kw_restrict => aliases = Some(DatabaseDropAliases::Restrict),
                    Rule::kw_cascade => aliases = Some(DatabaseDropAliases::Cascade),
                    Rule::kw_dump => data = Some(DatabaseDropData::Dump),
                    Rule::kw_destroy => data = Some(DatabaseDropData::Destroy),
                    Rule::kw_exists | Rule::kw_alias | Rule::kw_aliases | Rule::kw_data => {}
                    rule => return Err(unexpected("DROP DATABASE option", rule)),
                }
            }
            if composite || aliases.is_some() || data.is_some() {
                DatabaseOperation::DropWithOptions {
                    if_exists,
                    composite,
                    aliases,
                    data,
                }
            } else {
                DatabaseOperation::Drop { if_exists }
            }
        }
        Rule::start_database => DatabaseOperation::Start,
        Rule::stop_database => DatabaseOperation::Stop,
        rule => return Err(unexpected("database lifecycle command", rule)),
    };
    let wait = parts.next().map(walk_database_wait).transpose()?;
    if let (DatabaseTarget::Name(name), None) = (&target, wait) {
        let simple_command = match operation {
            DatabaseOperation::Create { if_not_exists } => Some(AdminCommand::CreateDatabase {
                name: name.clone(),
                if_not_exists,
            }),
            DatabaseOperation::Drop { if_exists } => Some(AdminCommand::DropDatabase {
                name: name.clone(),
                if_exists,
            }),
            DatabaseOperation::Start => Some(AdminCommand::StartDatabase(name.clone())),
            DatabaseOperation::Stop => Some(AdminCommand::StopDatabase(name.clone())),
            DatabaseOperation::DropWithOptions { .. }
            | DatabaseOperation::CreateWithOptions(_)
            | DatabaseOperation::Alter { .. } => None,
        };
        if let Some(command) = simple_command {
            return Ok(command);
        }
    }
    Ok(AdminCommand::DatabaseLifecycle {
        operation,
        target,
        wait,
    })
}

fn walk_database_target(target: Pair<Rule>) -> Result<DatabaseTarget, ParseError> {
    match target.as_rule() {
        Rule::ident => Ok(DatabaseTarget::Name(ident_name(target))),
        Rule::alias_database_name => {
            let mut components = target.into_inner().peekable();
            let first = walk_database_target(
                components
                    .next()
                    .ok_or_else(|| ParseError::Unexpected("missing database name".into()))?,
            )?;
            if let DatabaseTarget::Name(name) = first {
                if components.peek().is_some() {
                    return Ok(DatabaseTarget::Qualified(
                        std::iter::once(name)
                            .chain(components.map(ident_name))
                            .collect(),
                    ));
                }
                return Ok(DatabaseTarget::Name(name));
            }
            Ok(first)
        }
        Rule::database_parameter => Ok(DatabaseTarget::Parameter(ident_name(first_inner(
            target,
            "database parameter",
        )?))),
        rule => Err(unexpected("database name", rule)),
    }
}

fn walk_database_language(pair: Pair<Rule>) -> Result<DatabaseCypherVersion, ParseError> {
    match pair.into_inner().next_back().map(|token| token.as_str()) {
        Some("5") => Ok(DatabaseCypherVersion::V5),
        Some("25") => Ok(DatabaseCypherVersion::V25),
        _ => Err(ParseError::Unexpected("invalid database language".into())),
    }
}

fn walk_alter_database(pair: Pair<Rule>) -> Result<AdminCommand, ParseError> {
    let mut parts = pair.into_inner().skip(2).peekable();
    let target = parts
        .next()
        .ok_or_else(|| ParseError::Unexpected("missing database name".into()))?;
    let target = walk_database_target(target)?;
    if parts.peek().is_none() {
        if let DatabaseTarget::Name(name) = target {
            return Ok(AdminCommand::AlterDatabase(name));
        }
        return Err(ParseError::Unexpected(
            "missing ALTER DATABASE action".into(),
        ));
    }

    let if_exists = parts
        .next_if(|part| part.as_rule() == Rule::database_if_exists)
        .is_some();
    let mut wait = None;
    let mut settings = DatabaseAlterSettings::default();
    let mut removals = Vec::new();
    let mut option_names = std::collections::HashSet::new();
    for part in parts {
        let duplicate =
            |clause| ParseError::Unexpected(format!("duplicate ALTER DATABASE {clause} clause"));
        match part.as_rule() {
            Rule::kw_set => {}
            Rule::database_access => {
                let access = match part.into_inner().next_back().map(|token| token.as_rule()) {
                    Some(Rule::kw_only) => DatabaseAccess::ReadOnly,
                    Some(Rule::kw_write) => DatabaseAccess::ReadWrite,
                    _ => {
                        return Err(ParseError::Unexpected(
                            "missing database access mode".into(),
                        ))
                    }
                };
                if settings.access.replace(access).is_some() {
                    return Err(duplicate("ACCESS"));
                }
            }
            Rule::database_topology => {
                if settings
                    .topology
                    .replace(walk_database_topology(part)?)
                    .is_some()
                {
                    return Err(duplicate("TOPOLOGY"));
                }
            }
            Rule::database_default_language => {
                if settings
                    .default_language
                    .replace(walk_database_language(part)?)
                    .is_some()
                {
                    return Err(duplicate("DEFAULT LANGUAGE"));
                }
            }
            Rule::database_set_option => {
                let mut operands = part.into_inner().skip(1);
                let name = operands
                    .next()
                    .map(ident_name)
                    .ok_or_else(|| ParseError::Unexpected("missing database option name".into()))?;
                let value = operands.next().ok_or_else(|| {
                    ParseError::Unexpected("missing database option value".into())
                })?;
                if !option_names.insert(name.clone()) {
                    return Err(duplicate(&format!("SET OPTION {name}")));
                }
                settings.options.push((name, walk_expr(value)?));
            }
            Rule::database_alter_remove => {
                let name = part
                    .into_inner()
                    .next_back()
                    .map(ident_name)
                    .ok_or_else(|| ParseError::Unexpected("missing database option name".into()))?;
                if !option_names.insert(name.clone()) {
                    return Err(duplicate(&format!("REMOVE OPTION {name}")));
                }
                removals.push(name);
            }
            Rule::database_wait => wait = Some(walk_database_wait(part)?),
            rule => return Err(unexpected("ALTER DATABASE action", rule)),
        }
    }
    let changes = if removals.is_empty() {
        DatabaseAlterChanges::Set(Box::new(settings))
    } else {
        DatabaseAlterChanges::RemoveOptions(removals)
    };
    Ok(AdminCommand::DatabaseLifecycle {
        operation: DatabaseOperation::Alter { if_exists, changes },
        target,
        wait,
    })
}

fn walk_database_create_options<'a>(
    composite: bool,
    or_replace: bool,
    operands: impl Iterator<Item = Pair<'a, Rule>>,
) -> Result<DatabaseOperation, ParseError> {
    let mut options = DatabaseCreateOptions {
        composite,
        or_replace,
        ..Default::default()
    };
    for part in operands {
        match part.as_rule() {
            Rule::database_if_not_exists => options.if_not_exists = true,
            Rule::database_default_language => {
                options.default_language = Some(walk_database_language(part)?);
            }
            Rule::database_topology => options.topology = Some(walk_database_topology(part)?),
            Rule::database_options => options.options = Some(walk_admin_map(part)?),
            rule => return Err(unexpected("CREATE DATABASE option", rule)),
        }
    }
    if or_replace && options.if_not_exists {
        return Err(ParseError::Unexpected(
            "CREATE DATABASE cannot combine OR REPLACE and IF NOT EXISTS".into(),
        ));
    }
    if composite
        || or_replace
        || options.default_language.is_some()
        || options.topology.is_some()
        || options.options.is_some()
    {
        Ok(DatabaseOperation::CreateWithOptions(Box::new(options)))
    } else {
        Ok(DatabaseOperation::Create {
            if_not_exists: options.if_not_exists,
        })
    }
}

fn walk_database_topology(pair: Pair<Rule>) -> Result<DatabaseTopology, ParseError> {
    let mut topology = DatabaseTopology::default();
    for replica in pair
        .into_inner()
        .filter(|part| part.as_rule() == Rule::database_replica)
    {
        let mut parts = replica.into_inner();
        let count = parts
            .next()
            .ok_or_else(|| ParseError::Unexpected("missing replica count".into()))?;
        let count = if count.as_rule() == Rule::database_parameter {
            DatabaseReplicaCount::Parameter(ident_name(first_inner(
                count,
                "replica count parameter",
            )?))
        } else {
            let raw = count.as_str();
            let value = raw
                .parse::<i32>()
                .map_err(|_| ParseError::InvalidInt(raw.into()))?;
            DatabaseReplicaCount::Literal(value as u32)
        };
        let (slot, role) = match parts.next().map(|part| part.as_rule()) {
            Some(Rule::kw_primaries) => (&mut topology.primaries, "PRIMARY"),
            Some(Rule::kw_secondaries) => (&mut topology.secondaries, "SECONDARY"),
            _ => return Err(ParseError::Unexpected("missing replica role".into())),
        };
        if slot.is_some() {
            return Err(ParseError::Unexpected(format!(
                "duplicate TOPOLOGY {role} clause"
            )));
        }
        if role == "PRIMARY" && count == DatabaseReplicaCount::Literal(0) {
            return Err(ParseError::Unexpected(
                "TOPOLOGY PRIMARY count must be positive".into(),
            ));
        }
        *slot = Some(count);
    }
    Ok(topology)
}

fn walk_database_wait(pair: Pair<Rule>) -> Result<DatabaseWait, ParseError> {
    let mut parts = pair.into_inner();
    match parts.next().map(|part| part.as_rule()) {
        Some(Rule::kw_nowait) => Ok(DatabaseWait::NoWait),
        Some(Rule::kw_wait) => {
            let seconds = parts
                .next()
                .map(|part| {
                    part.as_str()
                        .parse()
                        .map_err(|_| ParseError::InvalidInt(part.as_str().into()))
                })
                .transpose()?;
            Ok(DatabaseWait::Wait { seconds })
        }
        _ => Err(ParseError::Unexpected("missing database wait mode".into())),
    }
}

fn collect_expr_variables(expr: &Expr, names: &mut Vec<String>) {
    match expr {
        Expr::Variable(name) => names.push(name.clone()),
        Expr::Binary { lhs, rhs, .. } => {
            collect_expr_variables(lhs, names);
            collect_expr_variables(rhs, names);
        }
        Expr::Unary { operand, .. } => collect_expr_variables(operand, names),
        Expr::Property { base, .. } => collect_expr_variables(base, names),
        _ => {}
    }
}

fn walk_cypher_option(pair: Pair<Rule>) -> Result<QueryOption, ParseError> {
    let mut version = None;
    let mut settings = Vec::new();
    for inner in pair.into_inner() {
        match inner.as_rule() {
            Rule::cypher_version => version = Some(inner.as_str().to_owned()),
            Rule::cypher_setting => {
                let mut names = inner.into_inner().filter(|p| p.as_rule() == Rule::ident);
                let key = names.next().map(ident_name).unwrap_or_default();
                let value = names.next().map(ident_name).unwrap_or_default();
                settings.push((key, value));
            }
            _ => {}
        }
    }
    if let Some(version) = &version {
        if !matches!(cypher_major_version(version), Some(3 | 4 | 5 | 25)) {
            return Err(ParseError::Unexpected(format!(
                "unsupported CYPHER version `{version}`"
            )));
        }
    }
    let mut setting_keys = std::collections::HashSet::new();
    for (key, _) in &settings {
        if !setting_keys.insert(key.to_ascii_lowercase()) {
            return Err(ParseError::Unexpected(format!(
                "duplicate CYPHER setting `{key}`"
            )));
        }
    }
    Ok(QueryOption::Cypher { version, settings })
}

fn cypher_major_version(version: &str) -> Option<u32> {
    version.split('.').next().and_then(|part| part.parse().ok())
}

fn walk_query_option(pair: Pair<Rule>) -> Result<QueryOption, ParseError> {
    let limit = pair
        .into_inner()
        .find(|inner| inner.as_rule() == Rule::integer)
        .map(|inner| parse_unsigned_integer(inner.as_str()))
        .transpose()?;
    Ok(QueryOption::UsingPeriodicCommit { limit })
}

fn walk_index_command(pair: Pair<Rule>) -> Result<SchemaCommand, ParseError> {
    let rule = pair.as_rule();
    let names = pair
        .into_inner()
        .filter(|inner| inner.as_rule() == Rule::ident)
        .map(ident_name)
        .collect::<Vec<_>>();
    let (label, properties) = names
        .split_first()
        .ok_or_else(|| ParseError::Unexpected("index command: missing label".into()))?;
    let label = label.clone();
    let properties = properties.to_vec();
    match rule {
        Rule::create_index_command => Ok(SchemaCommand::CreateIndex { label, properties }),
        Rule::drop_index_command => Ok(SchemaCommand::DropIndex { label, properties }),
        other => Err(unexpected("index command", other)),
    }
}

fn walk_named_index_command(pair: Pair<Rule>) -> Result<SchemaCommand, ParseError> {
    let rule = pair.as_rule();
    let mut if_modifier = false;
    let mut index_kind = NamedIndexKind::Unspecified;
    let mut mode = NamedConstraintMode::Unique;
    let mut names = Vec::new();
    let mut dimensions = None;
    let mut similarity_function = None;
    let mut options = None;
    for part in pair.into_inner() {
        match part.as_rule() {
            Rule::ident => names.push(ident_name(part)),
            Rule::kw_if => if_modifier = true,
            Rule::kw_key => mode = NamedConstraintMode::NodeKey,
            Rule::kw_null => mode = NamedConstraintMode::NotNull,
            Rule::kw_vector => index_kind = NamedIndexKind::Vector,
            Rule::kw_text => index_kind = NamedIndexKind::Text,
            Rule::kw_point => index_kind = NamedIndexKind::Point,
            Rule::kw_range => index_kind = NamedIndexKind::Range,
            Rule::kw_fulltext => index_kind = NamedIndexKind::Fulltext,
            Rule::index_options => {
                let value = part
                    .into_inner()
                    .nth(1)
                    .ok_or_else(|| ParseError::Unexpected("index OPTIONS: missing value".into()))?;
                options = Some(walk_expr(value)?);
            }
            Rule::legacy_vector_options => {
                for option in part.into_inner() {
                    match option.as_rule() {
                        Rule::integer => {
                            dimensions = Some(parse_unsigned_integer(option.as_str())?)
                        }
                        Rule::ident => similarity_function = Some(ident_name(option)),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    let property = |reference: &[String]| {
        let names_variable = &names[1];
        if &reference[0] != names_variable {
            return Err(ParseError::Unexpected(format!(
                "index property variable `{}` must match `{names_variable}`",
                reference[0]
            )));
        }
        Ok(reference[1].clone())
    };
    let properties = || {
        names[3..]
            .chunks_exact(2)
            .map(property)
            .collect::<Result<Vec<_>, _>>()
    };
    match rule {
        Rule::create_vector_index_command if names.len() == 5 => {
            Ok(SchemaCommand::CreateVectorIndex {
                name: names[0].clone(),
                variable: names[1].clone(),
                label: names[2].clone(),
                property: property(&names[3..])?,
                dimensions,
                similarity_function,
                if_not_exists: if_modifier,
                options,
            })
        }
        Rule::create_text_index_command if names.len() == 5 => Ok(SchemaCommand::CreateTextIndex {
            name: names[0].clone(),
            variable: names[1].clone(),
            label: names[2].clone(),
            property: property(&names[3..])?,
            if_not_exists: if_modifier,
            options,
        }),
        Rule::create_point_index_command if names.len() == 5 => {
            Ok(SchemaCommand::CreatePointIndex {
                name: names[0].clone(),
                variable: names[1].clone(),
                label: names[2].clone(),
                property: property(&names[3..])?,
                if_not_exists: if_modifier,
                options,
            })
        }
        Rule::create_range_index_command if names.len() >= 5 => {
            Ok(SchemaCommand::CreateRangeIndex {
                name: names[0].clone(),
                variable: names[1].clone(),
                label: names[2].clone(),
                properties: properties()?,
                if_not_exists: if_modifier,
                options,
            })
        }
        Rule::create_fulltext_index_command if names.len() >= 5 => {
            Ok(SchemaCommand::CreateFulltextIndex {
                name: names[0].clone(),
                variable: names[1].clone(),
                relationship_type: names[2].clone(),
                properties: properties()?,
                if_not_exists: if_modifier,
                options,
            })
        }
        Rule::create_named_constraint_command if names.len() == 5 => {
            Ok(SchemaCommand::CreateNamedNodeConstraint {
                name: names[0].clone(),
                variable: names[1].clone(),
                label: names[2].clone(),
                property: names[4].clone(),
                mode,
            })
        }
        Rule::create_named_rel_constraint_command if names.len() == 5 => {
            Ok(SchemaCommand::CreateNamedRelationshipConstraint {
                name: names[0].clone(),
                variable: names[1].clone(),
                relationship_type: names[2].clone(),
                property: names[4].clone(),
            })
        }
        Rule::drop_named_constraint_command if names.len() == 1 => {
            Ok(SchemaCommand::DropNamedConstraint {
                name: names[0].clone(),
                if_exists: if_modifier,
            })
        }
        Rule::create_named_index_command if names.len() >= 5 && names.len() % 2 == 1 => {
            Ok(SchemaCommand::CreateNamedIndex {
                name: names[0].clone(),
                variable: names[1].clone(),
                label: names[2].clone(),
                properties: properties()?,
                if_not_exists: if_modifier,
                options,
            })
        }
        Rule::drop_named_index_command if names.len() == 1 => Ok(SchemaCommand::DropNamedIndex {
            name: names[0].clone(),
            if_exists: if_modifier,
            kind: index_kind,
        }),
        _ => Err(ParseError::Unexpected(
            "named index: malformed command".into(),
        )),
    }
}

enum ConstraintTarget {
    Node {
        variable: String,
        label: String,
    },
    Relationship {
        variable: String,
        relationship_type: String,
    },
}

fn walk_constraint_command(pair: Pair<Rule>) -> Result<SchemaCommand, ParseError> {
    let rule = pair.as_rule();
    let mut target = None;
    let mut expression = None;
    let mut unique = false;

    for inner in pair.into_inner() {
        match inner.as_rule() {
            Rule::node_constraint_target => {
                let mut names = inner.into_inner().map(ident_name);
                target = Some(ConstraintTarget::Node {
                    variable: names.next().ok_or_else(|| {
                        ParseError::Unexpected("constraint: missing node variable".into())
                    })?,
                    label: names.next().ok_or_else(|| {
                        ParseError::Unexpected("constraint: missing node label".into())
                    })?,
                });
            }
            Rule::relationship_constraint_target => {
                let mut names = inner.into_inner().map(ident_name);
                target = Some(ConstraintTarget::Relationship {
                    variable: names.next().ok_or_else(|| {
                        ParseError::Unexpected("constraint: missing relationship variable".into())
                    })?,
                    relationship_type: names.next().ok_or_else(|| {
                        ParseError::Unexpected("constraint: missing relationship type".into())
                    })?,
                });
            }
            Rule::expr => expression = Some(walk_expr(inner)?),
            Rule::unique_constraint => unique = true,
            _ => {}
        }
    }

    let expression = expression
        .ok_or_else(|| ParseError::Unexpected("constraint: missing expression".into()))?;
    match (
        rule,
        target.ok_or_else(|| ParseError::Unexpected("constraint: missing target".into()))?,
    ) {
        (Rule::create_constraint_command, ConstraintTarget::Node { variable, label }) => {
            Ok(SchemaCommand::CreateNodeConstraint {
                variable,
                label,
                expression,
                unique,
            })
        }
        (
            Rule::create_constraint_command,
            ConstraintTarget::Relationship {
                variable,
                relationship_type,
            },
        ) => Ok(SchemaCommand::CreateRelationshipConstraint {
            variable,
            relationship_type,
            expression,
        }),
        (Rule::drop_constraint_command, ConstraintTarget::Node { variable, label }) => {
            Ok(SchemaCommand::DropNodeConstraint {
                variable,
                label,
                expression,
                unique,
            })
        }
        (
            Rule::drop_constraint_command,
            ConstraintTarget::Relationship {
                variable,
                relationship_type,
            },
        ) => Ok(SchemaCommand::DropRelationshipConstraint {
            variable,
            relationship_type,
            expression,
        }),
        (other, _) => Err(unexpected("constraint command", other)),
    }
}

fn walk_clause(pair: Pair<Rule>) -> Result<Clause, ParseError> {
    match pair.as_rule() {
        Rule::match_clause => Ok(Clause::Match(walk_match(pair)?)),
        Rule::create_clause => Ok(Clause::Create(walk_create(pair)?)),
        Rule::insert_clause => Ok(Clause::Insert(walk_create_like(pair)?)),
        Rule::replace_clause => Ok(Clause::Replace(walk_create_like(pair)?)),
        Rule::merge_clause => Ok(Clause::Merge(walk_merge(pair)?)),
        Rule::set_clause => Ok(Clause::Set(walk_set(pair)?)),
        Rule::remove_clause => Ok(Clause::Remove(walk_remove(pair)?)),
        Rule::delete_clause => Ok(Clause::Delete(walk_delete(pair)?)),
        Rule::unwind_clause => Ok(Clause::Unwind(walk_unwind(pair)?)),
        Rule::foreach_clause => Ok(Clause::Foreach(walk_foreach(pair)?)),
        Rule::start_clause => Ok(Clause::Start(walk_start(pair)?)),
        Rule::load_csv_clause => Ok(Clause::LoadCsv(walk_load_csv(pair)?)),
        Rule::call_clause => {
            let inner = pair
                .into_inner()
                .next()
                .ok_or_else(|| ParseError::Unexpected("CALL: missing body".into()))?;
            match inner.as_rule() {
                Rule::optional_call_subquery => {
                    let clauses =
                        walk_call_body(inner.into_inner().filter(|p| {
                            !matches!(p.as_rule(), Rule::kw_optional | Rule::kw_call)
                        }))?;
                    Ok(Clause::OptionalSubquery(clauses))
                }
                Rule::optional_call => Ok(Clause::Call(walk_call(inner)?)),
                Rule::call_subquery => walk_subquery(inner),
                Rule::call_procedure => Ok(Clause::Call(walk_call(inner)?)),
                other => Err(unexpected("CALL", other)),
            }
        }
        Rule::where_clause => Ok(Clause::Where(walk_clause_expr(pair)?)),
        Rule::let_clause => Ok(Clause::Let(walk_let(pair)?)),
        Rule::use_clause => Ok(Clause::Use(walk_use(pair)?)),
        Rule::when_clause => Ok(Clause::When(walk_when(pair)?)),
        Rule::finish_clause => Ok(Clause::Finish),
        Rule::next_clause => Ok(Clause::Next),
        Rule::query_block => {
            let clauses = pair
                .into_inner()
                .map(walk_clause)
                .collect::<Result<Vec<_>, _>>()?;
            validate_clause_placement(&clauses)?;
            Ok(Clause::QueryBlock(clauses))
        }
        Rule::with_clause => Ok(Clause::With(walk_return(pair)?)),
        Rule::return_clause => Ok(Clause::Return(walk_return(pair)?)),
        Rule::order_by_clause => Ok(Clause::OrderBy(walk_order_by(pair)?)),
        Rule::limit_clause => Ok(Clause::Limit(walk_clause_expr(pair)?)),
        Rule::skip_clause => Ok(Clause::Skip(walk_clause_expr(pair)?)),
        Rule::union_clause => Ok(Clause::Union(UnionClause {
            all: pair.into_inner().any(|item| item.as_rule() == Rule::kw_all),
        })),
        r => Err(unexpected("clause", r)),
    }
}

fn walk_let(pair: Pair<Rule>) -> Result<Vec<ReturnItem>, ParseError> {
    pair.into_inner()
        .filter(|inner| inner.as_rule() == Rule::let_item)
        .map(|item| {
            let mut inner = item.into_inner();
            let expr = inner
                .next()
                .ok_or_else(|| ParseError::Unexpected("LET: missing expression".into()))
                .and_then(walk_expr)?;
            let alias = inner
                .find(|part| part.as_rule() == Rule::ident)
                .map(ident_name)
                .ok_or_else(|| ParseError::Unexpected("LET: missing variable name".into()))?;
            Ok(ReturnItem {
                expr,
                alias: Some(alias),
            })
        })
        .collect()
}

fn walk_use(pair: Pair<Rule>) -> Result<Expr, ParseError> {
    let expr = pair
        .into_inner()
        .find(|inner| inner.as_rule() == Rule::expr)
        .ok_or_else(|| ParseError::Unexpected("USE: missing graph expression".into()))?;
    walk_expr(expr)
}

fn walk_create_like(pair: Pair<Rule>) -> Result<CreateClause, ParseError> {
    let pattern_list = pair
        .into_inner()
        .find(|inner| {
            matches!(
                inner.as_rule(),
                Rule::pattern_list | Rule::insert_pattern_list
            )
        })
        .ok_or_else(|| ParseError::Unexpected("update: missing pattern".into()))?;
    let patterns = pattern_list
        .into_inner()
        .map(|inner| match inner.as_rule() {
            Rule::pattern => walk_pattern(inner),
            Rule::insert_pattern => walk_insert_pattern(inner),
            rule => Err(unexpected("update pattern", rule)),
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(CreateClause {
        unique: false,
        patterns,
    })
}

fn walk_when(pair: Pair<Rule>) -> Result<WhenClause, ParseError> {
    let mut branches = Vec::new();
    let mut else_branch = None;
    for inner in pair.into_inner() {
        match inner.as_rule() {
            Rule::when_branch => {
                let mut predicate = None;
                let mut clauses = Vec::new();
                for part in inner.into_inner() {
                    match part.as_rule() {
                        Rule::expr => predicate = Some(walk_expr(part)?),
                        Rule::when_body => clauses = walk_when_body(part)?,
                        _ => {}
                    }
                }
                branches.push(WhenBranch {
                    predicate: predicate
                        .ok_or_else(|| ParseError::Unexpected("WHEN: missing predicate".into()))?,
                    clauses,
                });
            }
            Rule::when_body => else_branch = Some(walk_when_body(inner)?),
            _ => {}
        }
    }
    if branches.is_empty() {
        return Err(ParseError::Unexpected("WHEN: missing branch".into()));
    }
    Ok(WhenClause {
        branches,
        else_branch,
    })
}

fn walk_when_body(pair: Pair<Rule>) -> Result<Vec<Clause>, ParseError> {
    let mut clauses = Vec::new();
    for part in pair.into_inner() {
        if part.as_rule() == Rule::when_block {
            for clause in part.into_inner() {
                clauses.push(walk_clause(clause)?);
            }
        } else {
            clauses.push(walk_clause(first_inner(part, "WHEN body")?)?);
        }
    }
    Ok(clauses)
}

fn walk_start(pair: Pair<Rule>) -> Result<StartClause, ParseError> {
    let mut points = Vec::new();
    let mut predicate = None;
    for inner in pair.into_inner() {
        match inner.as_rule() {
            Rule::start_point => points.push(walk_start_point(inner)?),
            Rule::expr => predicate = Some(walk_expr(inner)?),
            _ => {}
        }
    }
    Ok(StartClause { points, predicate })
}

fn walk_start_point(pair: Pair<Rule>) -> Result<StartPoint, ParseError> {
    let mut parts = pair.into_inner();
    let variable = ident_name(
        parts
            .next()
            .ok_or_else(|| ParseError::Unexpected("START: missing variable".into()))?,
    );
    let entity = match parts
        .next()
        .and_then(|p| p.into_inner().next())
        .map(|p| p.as_rule())
    {
        Some(Rule::kw_node) => StartEntity::Node,
        Some(Rule::kw_rel | Rule::kw_relationship) => StartEntity::Relationship,
        _ => return Err(ParseError::Unexpected("START: invalid entity kind".into())),
    };
    let remaining = parts.collect::<Vec<_>>();
    let lookup = match remaining.first().map(|p| p.as_rule()) {
        None => StartLookup::All,
        Some(Rule::integer) => StartLookup::Ids(
            remaining
                .iter()
                .map(|p| {
                    parse_unsigned_integer(p.as_str()).and_then(|n| {
                        i64::try_from(n).map_err(|_| ParseError::InvalidInt(p.as_str().into()))
                    })
                })
                .collect::<Result<Vec<_>, _>>()?,
        ),
        Some(Rule::ident) => {
            let name = ident_name(remaining[0].clone());
            match remaining.len() {
                2 => StartLookup::Index {
                    name,
                    property: None,
                    value: walk_start_value(remaining[1].clone())?,
                },
                3 => StartLookup::Index {
                    name,
                    property: Some(ident_name(remaining[1].clone())),
                    value: walk_start_value(remaining[2].clone())?,
                },
                _ => {
                    return Err(ParseError::Unexpected(
                        "START: malformed index lookup".into(),
                    ))
                }
            }
        }
        _ => return Err(ParseError::Unexpected("START: malformed lookup".into())),
    };
    Ok(StartPoint {
        variable,
        entity,
        lookup,
    })
}

fn walk_start_value(pair: Pair<Rule>) -> Result<Expr, ParseError> {
    let inner = if pair.as_rule() == Rule::start_lookup_value {
        first_inner(pair, "START lookup value")?
    } else {
        pair
    };
    walk_expr(inner)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ProjectionOwner {
    With,
    Return,
}

struct ProjectionModifiers {
    owner: ProjectionOwner,
    order_by: bool,
    skip: bool,
    limit: bool,
    where_clause: bool,
}

impl ProjectionModifiers {
    fn new(owner: ProjectionOwner) -> Self {
        Self {
            owner,
            order_by: false,
            skip: false,
            limit: false,
            where_clause: false,
        }
    }
}

fn validate_clause_placement(clauses: &[Clause]) -> Result<(), ParseError> {
    if clauses
        .windows(2)
        .any(|pair| matches!(pair, [Clause::When(_), Clause::When(_)]))
    {
        return Err(placement_error(
            "sequential conditional queries require NEXT",
        ));
    }
    let sequential = clauses.iter().any(|clause| matches!(clause, Clause::Next));
    let mut segments = clauses
        .split(|clause| matches!(clause, Clause::Next))
        .peekable();
    while let Some(segment) = segments.next() {
        if segment.is_empty() {
            return Err(placement_error("NEXT requires a query on both sides"));
        }
        for branch in segment.split(|clause| matches!(clause, Clause::Union(_))) {
            if branch.is_empty() {
                return Err(placement_error("UNION requires a query on both sides"));
            }
            validate_segment_placement(branch)?;
            if sequential
                && !terminal_clause(branch).is_some_and(can_end_query)
                && !(segments.peek().is_none() && matches!(branch, [Clause::Call(_)]))
            {
                return Err(placement_error(
                    "NEXT segments must end in a result or a unit clause",
                ));
            }
            if segments.peek().is_some() {
                validate_next_projection(branch)?;
            }
        }
    }
    Ok(())
}

fn validate_next_projection(clauses: &[Clause]) -> Result<(), ParseError> {
    for clause in clauses {
        match clause {
            Clause::Return(projection)
                if projection.items.iter().any(|item| {
                    item.alias.is_none() && !matches!(item.expr, Expr::Variable(_))
                }) =>
            {
                return Err(placement_error("RETURN before NEXT requires named columns"))
            }
            Clause::QueryBlock(clauses) => {
                for branch in final_query_branches(clauses) {
                    validate_next_projection(branch)?;
                }
            }
            Clause::When(when) => {
                for branch in &when.branches {
                    validate_next_projection(&branch.clauses)?;
                }
                if let Some(branch) = &when.else_branch {
                    validate_next_projection(branch)?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn validate_segment_placement(clauses: &[Clause]) -> Result<(), ParseError> {
    if clauses.len() > 1
        && clauses
            .iter()
            .any(|clause| matches!(clause, Clause::QueryBlock(_)))
    {
        return Err(placement_error(
            "a braced query must form a complete branch",
        ));
    }
    if clauses
        .iter()
        .enumerate()
        .any(|(index, clause)| matches!(clause, Clause::Use(_)) && index != 0)
    {
        return Err(placement_error("USE must be the first clause"));
    }
    if clauses
        .iter()
        .enumerate()
        .any(|(index, clause)| matches!(clause, Clause::Start(_)) && index != 0)
    {
        return Err(placement_error("START must be the first clause"));
    }
    let mut match_where_available = false;
    let mut projection = None::<ProjectionModifiers>;

    for clause in clauses {
        if let Clause::When(when) = clause {
            for branch in &when.branches {
                validate_clause_placement(&branch.clauses)?;
            }
            if let Some(branch) = &when.else_branch {
                validate_clause_placement(branch)?;
            }
        }
        match clause {
            Clause::Where(_) => {
                if match_where_available {
                    match_where_available = false;
                    continue;
                }
                let Some(state) = projection.as_mut() else {
                    return Err(placement_error("WHERE must follow MATCH or WITH"));
                };
                if state.owner != ProjectionOwner::With || state.where_clause {
                    return Err(placement_error("WHERE must follow MATCH or WITH"));
                }
                state.where_clause = true;
            }
            Clause::OrderBy(_) => {
                let Some(state) = projection.as_mut() else {
                    return Err(placement_error("ORDER BY must follow WITH or RETURN"));
                };
                if state.order_by || state.skip || state.limit || state.where_clause {
                    return Err(placement_error(
                        "ORDER BY must precede SKIP, LIMIT, and WHERE",
                    ));
                }
                state.order_by = true;
            }
            Clause::Skip(_) => {
                let Some(state) = projection.as_mut() else {
                    return Err(placement_error("SKIP must follow WITH or RETURN"));
                };
                if state.skip || state.limit || state.where_clause {
                    return Err(placement_error("SKIP must precede LIMIT and WHERE"));
                }
                state.skip = true;
            }
            Clause::Limit(_) => {
                let Some(state) = projection.as_mut() else {
                    return Err(placement_error("LIMIT must follow WITH or RETURN"));
                };
                if state.limit || state.where_clause {
                    return Err(placement_error("LIMIT must precede WHERE"));
                }
                state.limit = true;
            }
            Clause::Union(_) => unreachable!("UNION branches are validated separately"),
            clause => {
                if projection
                    .as_ref()
                    .is_some_and(|state| state.owner == ProjectionOwner::Return)
                {
                    return Err(placement_error("RETURN must terminate a UNION branch"));
                }
                match_where_available = false;
                projection = None;
                match clause {
                    Clause::Match(_) => match_where_available = true,
                    Clause::With(_) => {
                        projection = Some(ProjectionModifiers::new(ProjectionOwner::With));
                    }
                    Clause::Return(_) => {
                        projection = Some(ProjectionModifiers::new(ProjectionOwner::Return));
                    }
                    _ => {}
                }
            }
        }
    }

    if let Some(index) = clauses
        .iter()
        .position(|clause| matches!(clause, Clause::Finish))
    {
        if index + 1 != clauses.len() {
            return Err(placement_error("FINISH must be the final clause"));
        }
    }

    Ok(())
}

fn placement_error(message: &str) -> ParseError {
    ParseError::Unexpected(format!("invalid clause placement: {message}"))
}

// --- clauses --------------------------------------------------------------

fn walk_clause_expr(pair: Pair<Rule>) -> Result<Expr, ParseError> {
    let inner = first_operand(pair, "clause expr")?;
    walk_expr(inner)
}

fn walk_create(pair: Pair<Rule>) -> Result<CreateClause, ParseError> {
    let mut unique = false;
    let pattern_list = pair
        .into_inner()
        .inspect(|p| unique |= p.as_rule() == Rule::kw_unique)
        .find(|p| p.as_rule() == Rule::pattern_list)
        .ok_or_else(|| ParseError::Unexpected("create: missing pattern list".into()))?;
    let patterns = pattern_list
        .into_inner()
        .map(walk_pattern)
        .collect::<Result<_, _>>()?;
    Ok(CreateClause { unique, patterns })
}

fn walk_merge(pair: Pair<Rule>) -> Result<MergeClause, ParseError> {
    let mut pattern = None;
    let mut actions = Vec::new();
    for inner in pair.into_inner() {
        match inner.as_rule() {
            Rule::pattern => pattern = Some(walk_pattern(inner)?),
            Rule::merge_action => actions.push(walk_merge_action(inner)?),
            _ => {}
        }
    }
    Ok(MergeClause {
        pattern: pattern.ok_or_else(|| ParseError::Unexpected("merge: missing pattern".into()))?,
        actions,
    })
}

fn walk_merge_action(pair: Pair<Rule>) -> Result<MergeAction, ParseError> {
    let mut kind = None;
    let mut items = None;
    for inner in pair.into_inner() {
        match inner.as_rule() {
            Rule::merge_action_kind => {
                kind = Some(if inner.as_str().eq_ignore_ascii_case("MATCH") {
                    MergeActionKind::OnMatch
                } else {
                    MergeActionKind::OnCreate
                });
            }
            Rule::set_items => items = Some(walk_set_items(inner)?),
            _ => {}
        }
    }
    Ok(MergeAction {
        kind: kind.ok_or_else(|| ParseError::Unexpected("merge action: missing kind".into()))?,
        items: items.ok_or_else(|| ParseError::Unexpected("merge action: missing SET".into()))?,
    })
}

fn walk_set(pair: Pair<Rule>) -> Result<SetClause, ParseError> {
    let items = pair
        .into_inner()
        .find(|p| p.as_rule() == Rule::set_items)
        .ok_or_else(|| ParseError::Unexpected("set: missing items".into()))?;
    Ok(SetClause {
        items: walk_set_items(items)?,
    })
}

fn walk_set_items(pair: Pair<Rule>) -> Result<Vec<SetItem>, ParseError> {
    pair.into_inner().map(walk_set_item).collect()
}

fn walk_set_item(pair: Pair<Rule>) -> Result<SetItem, ParseError> {
    let item = first_inner(pair, "set item")?;
    let rule = item.as_rule();
    let mut inner = item.into_inner();
    match rule {
        Rule::set_property => {
            let property =
                walk_property_target(inner.next().ok_or_else(|| {
                    ParseError::Unexpected("set property: missing target".into())
                })?)?;
            let value =
                walk_expr(inner.next().ok_or_else(|| {
                    ParseError::Unexpected("set property: missing value".into())
                })?)?;
            Ok(SetItem::Property { property, value })
        }
        Rule::set_all_properties | Rule::merge_properties => {
            let variable = ident_name(
                inner
                    .next()
                    .ok_or_else(|| ParseError::Unexpected("set map: missing variable".into()))?,
            );
            let value = walk_expr(
                inner
                    .next()
                    .ok_or_else(|| ParseError::Unexpected("set map: missing value".into()))?,
            )?;
            if rule == Rule::set_all_properties {
                Ok(SetItem::AllProperties { variable, value })
            } else {
                Ok(SetItem::MergeProperties { variable, value })
            }
        }
        Rule::set_labels => {
            let variable =
                ident_name(inner.next().ok_or_else(|| {
                    ParseError::Unexpected("set labels: missing variable".into())
                })?);
            let labels = inner
                .map(|label| first_inner(label, "SET label").map(ident_name))
                .collect::<Result<Vec<_>, ParseError>>()?;
            Ok(SetItem::Labels { variable, labels })
        }
        r => Err(unexpected("set item", r)),
    }
}

fn walk_property_target(pair: Pair<Rule>) -> Result<Expr, ParseError> {
    let mut inner = pair.into_inner();
    let var = inner
        .next()
        .ok_or_else(|| ParseError::Unexpected("property target: missing variable".into()))?;
    let mut expr = walk_expr(var)?;
    for access in inner {
        let key = first_inner(access, "property target access")?;
        expr = Expr::Property {
            base: Box::new(expr),
            key: ident_name(key),
        };
    }
    Ok(expr)
}

fn walk_remove(pair: Pair<Rule>) -> Result<RemoveClause, ParseError> {
    let items = pair
        .into_inner()
        .find(|p| p.as_rule() == Rule::remove_items)
        .ok_or_else(|| ParseError::Unexpected("remove: missing items".into()))?;
    Ok(RemoveClause {
        items: items
            .into_inner()
            .map(walk_remove_item)
            .collect::<Result<_, _>>()?,
    })
}

fn walk_remove_item(pair: Pair<Rule>) -> Result<RemoveItem, ParseError> {
    let item = first_inner(pair, "remove item")?;
    match item.as_rule() {
        Rule::property_target => Ok(RemoveItem::Property(walk_property_target(item)?)),
        Rule::remove_labels => {
            let mut inner = item.into_inner();
            let variable =
                ident_name(inner.next().ok_or_else(|| {
                    ParseError::Unexpected("remove labels: missing variable".into())
                })?);
            let labels = inner
                .map(|label| first_inner(label, "REMOVE label").map(ident_name))
                .collect::<Result<Vec<_>, ParseError>>()?;
            Ok(RemoveItem::Labels { variable, labels })
        }
        r => Err(unexpected("remove item", r)),
    }
}

fn walk_delete(pair: Pair<Rule>) -> Result<DeleteClause, ParseError> {
    let mut detach = false;
    let mut expressions = Vec::new();
    for inner in pair.into_inner() {
        match inner.as_rule() {
            Rule::kw_detach => detach = true,
            Rule::expression_list => {
                expressions = inner
                    .into_inner()
                    .map(walk_expr)
                    .collect::<Result<_, _>>()?;
            }
            _ => {}
        }
    }
    Ok(DeleteClause {
        detach,
        expressions,
    })
}

fn walk_unwind(pair: Pair<Rule>) -> Result<UnwindClause, ParseError> {
    let mut expr = None;
    let mut alias = None;
    for inner in pair.into_inner() {
        match inner.as_rule() {
            Rule::expr => expr = Some(walk_expr(inner)?),
            Rule::ident => alias = Some(ident_name(inner)),
            _ => {}
        }
    }
    Ok(UnwindClause {
        expr: expr.ok_or_else(|| ParseError::Unexpected("unwind: missing expression".into()))?,
        alias: alias.ok_or_else(|| ParseError::Unexpected("unwind: missing alias".into()))?,
    })
}

fn walk_foreach(pair: Pair<Rule>) -> Result<ForeachClause, ParseError> {
    let mut variable = None;
    let mut expression = None;
    let mut clauses = Vec::new();

    for inner in pair.into_inner() {
        match inner.as_rule() {
            Rule::ident if variable.is_none() => variable = Some(ident_name(inner)),
            Rule::expr => expression = Some(walk_expr(inner)?),
            Rule::match_clause
            | Rule::create_clause
            | Rule::merge_clause
            | Rule::set_clause
            | Rule::remove_clause
            | Rule::delete_clause
            | Rule::unwind_clause
            | Rule::foreach_clause
            | Rule::start_clause
            | Rule::load_csv_clause
            | Rule::call_clause
            | Rule::where_clause
            | Rule::let_clause
            | Rule::use_clause
            | Rule::when_clause
            | Rule::finish_clause
            | Rule::next_clause
            | Rule::insert_clause
            | Rule::replace_clause
            | Rule::with_clause
            | Rule::return_clause
            | Rule::order_by_clause
            | Rule::limit_clause
            | Rule::skip_clause => clauses.push(walk_clause(inner)?),
            _ => {}
        }
    }

    Ok(ForeachClause {
        variable: variable
            .ok_or_else(|| ParseError::Unexpected("foreach: missing variable".into()))?,
        expression: expression
            .ok_or_else(|| ParseError::Unexpected("foreach: missing expression".into()))?,
        clauses,
    })
}

fn walk_load_csv(pair: Pair<Rule>) -> Result<LoadCsvClause, ParseError> {
    let mut with_headers = false;
    let mut url = None;
    let mut variable = None;
    let mut field_terminator = None;

    for inner in pair.into_inner() {
        match inner.as_rule() {
            Rule::with_headers => with_headers = true,
            Rule::expr => url = Some(walk_expr(inner)?),
            Rule::ident => variable = Some(ident_name(inner)),
            Rule::field_terminator => {
                let literal = inner
                    .into_inner()
                    .find(|item| item.as_rule() == Rule::string_lit)
                    .ok_or_else(|| {
                        ParseError::Unexpected("load csv: missing field terminator".into())
                    })?;
                field_terminator = Some(decode_string_literal(literal.as_str())?);
            }
            _ => {}
        }
    }

    Ok(LoadCsvClause {
        with_headers,
        url: url.ok_or_else(|| ParseError::Unexpected("load csv: missing URL".into()))?,
        variable: variable
            .ok_or_else(|| ParseError::Unexpected("load csv: missing variable".into()))?,
        field_terminator,
    })
}

fn walk_call(pair: Pair<Rule>) -> Result<CallClause, ParseError> {
    let mut name = None;
    let mut arguments = Vec::new();
    let mut yields = Vec::new();
    let mut predicate = None;

    for inner in pair.into_inner() {
        match inner.as_rule() {
            Rule::kw_call | Rule::kw_optional | Rule::kw_yield | Rule::kw_where => {}
            Rule::procedure_name => {
                name = Some(
                    inner
                        .into_inner()
                        .map(ident_name)
                        .collect::<Vec<_>>()
                        .join("."),
                );
            }
            Rule::call_arguments => {
                if let Some(list) = inner.into_inner().next() {
                    arguments = list
                        .into_inner()
                        .map(walk_expr)
                        .collect::<Result<Vec<_>, _>>()?;
                }
            }
            Rule::yield_body => {
                if let Some(body) = inner.into_inner().next() {
                    if body.as_rule() == Rule::yield_items {
                        yields = body
                            .into_inner()
                            .map(walk_yield_item)
                            .collect::<Result<Vec<_>, _>>()?;
                    }
                }
            }
            Rule::expr => predicate = Some(walk_expr(inner)?),
            r => return Err(unexpected("CALL", r)),
        }
    }

    Ok(CallClause {
        name: name.ok_or_else(|| ParseError::Unexpected("CALL: missing procedure name".into()))?,
        arguments,
        yields,
        predicate,
    })
}

fn walk_call_body<'a>(
    parts: impl Iterator<Item = Pair<'a, Rule>>,
) -> Result<Vec<Clause>, ParseError> {
    let mut parts = parts.peekable();
    let scope = if parts
        .peek()
        .is_some_and(|part| part.as_rule() == Rule::call_scope)
    {
        let mut scope = parts.next().unwrap().into_inner().peekable();
        Some(
            if scope
                .peek()
                .is_some_and(|part| part.as_rule() == Rule::wildcard_argument)
            {
                SubqueryImports::All
            } else {
                let names: Vec<_> = scope.map(ident_name).collect();
                let unique: std::collections::HashSet<_> = names.iter().collect();
                if unique.len() != names.len() {
                    return Err(placement_error("CALL scope contains duplicate variables"));
                }
                SubqueryImports::Named(names)
            },
        )
    } else {
        None
    };
    let mut clauses = parts.map(walk_clause).collect::<Result<Vec<_>, _>>()?;
    validate_clause_placement(&clauses)?;
    if let Some(imports) = scope {
        clauses.insert(0, Clause::SubqueryScope(imports));
    }
    Ok(clauses)
}

fn walk_subquery(pair: Pair<Rule>) -> Result<Clause, ParseError> {
    let mut transaction = None;
    let clauses = walk_call_body(pair.into_inner().filter_map(|part| match part.as_rule() {
        Rule::kw_call => None,
        Rule::transaction_clause => {
            transaction = Some(part);
            None
        }
        _ => Some(part),
    }))?;
    let Some(transaction) = transaction else {
        return Ok(Clause::Subquery(clauses));
    };

    let mut concurrent = false;
    let mut concurrency = None;
    let mut concurrency_parameter = None;
    let mut batch_size = None;
    let mut batch_size_parameter = None;
    let mut on_error = None;
    let mut status_variable = None;
    let mut disjoint = None;
    for part in transaction.into_inner() {
        match part.as_rule() {
            Rule::kw_in | Rule::kw_transactions => {}
            Rule::transaction_concurrency | Rule::transaction_batch_size => {
                let rule = part.as_rule();
                let (literal, parameter) = match part
                    .into_inner()
                    .find(|value| matches!(value.as_rule(), Rule::integer | Rule::param))
                {
                    Some(value) if value.as_rule() == Rule::integer => {
                        (Some(parse_unsigned_integer(value.as_str())?), None)
                    }
                    Some(value) => (None, Some(ident_name(first_inner(value, "parameter")?))),
                    None => (None, None),
                };
                if rule == Rule::transaction_concurrency {
                    concurrent = true;
                    concurrency = literal;
                    concurrency_parameter = parameter;
                } else {
                    batch_size = literal;
                    batch_size_parameter = parameter;
                }
            }
            Rule::transaction_status => {
                status_variable = part
                    .into_inner()
                    .find(|value| value.as_rule() == Rule::ident)
                    .map(ident_name);
            }
            Rule::transaction_error => {
                let mode = part.into_inner().next_back().ok_or_else(|| {
                    ParseError::Unexpected("ON ERROR: missing transaction error mode".into())
                })?;
                on_error = Some(if mode.as_rule() == Rule::transaction_retry {
                    let mut seconds = None;
                    let mut fallback = TransactionRetryFallback::Fail;
                    for value in mode.into_inner() {
                        match value.as_rule() {
                            Rule::expr => seconds = Some(walk_expr(value)?),
                            Rule::transaction_error_action => {
                                fallback = walk_transaction_action(value)?
                            }
                            _ => {}
                        }
                    }
                    TransactionErrorMode::Retry { seconds, fallback }
                } else {
                    match walk_transaction_action(mode)? {
                        TransactionRetryFallback::Continue => TransactionErrorMode::Continue,
                        TransactionRetryFallback::Break => TransactionErrorMode::Break,
                        TransactionRetryFallback::Fail => TransactionErrorMode::Fail,
                    }
                });
            }
            Rule::transaction_disjoint => {
                let policy = part
                    .into_inner()
                    .next_back()
                    .ok_or_else(|| ParseError::Unexpected("DISJOINT BY: missing policy".into()))?;
                disjoint = Some(match policy.as_rule() {
                    Rule::kw_none => TransactionDisjoint::None,
                    Rule::kw_auto => TransactionDisjoint::Auto,
                    Rule::expression_list => TransactionDisjoint::Expressions(
                        policy
                            .into_inner()
                            .map(walk_expr)
                            .collect::<Result<_, _>>()?,
                    ),
                    other => return Err(unexpected("DISJOINT BY", other)),
                });
            }
            other => return Err(unexpected("IN TRANSACTIONS", other)),
        }
    }
    Ok(Clause::SubqueryInTransactions {
        clauses,
        concurrent,
        batch_size,
        batch_size_parameter,
        concurrency,
        concurrency_parameter,
        on_error,
        status_variable,
        disjoint,
    })
}

fn walk_transaction_action(pair: Pair<Rule>) -> Result<TransactionRetryFallback, ParseError> {
    match first_inner(pair, "transaction error action")?.as_rule() {
        Rule::kw_continue => Ok(TransactionRetryFallback::Continue),
        Rule::kw_break => Ok(TransactionRetryFallback::Break),
        Rule::kw_fail => Ok(TransactionRetryFallback::Fail),
        other => Err(unexpected("transaction error action", other)),
    }
}

fn walk_yield_item(pair: Pair<Rule>) -> Result<YieldItem, ParseError> {
    let mut identifiers = pair
        .into_inner()
        .filter(|item| item.as_rule() == Rule::ident)
        .map(ident_name);
    let field = identifiers
        .next()
        .ok_or_else(|| ParseError::Unexpected("YIELD: missing field".into()))?;
    Ok(YieldItem {
        field,
        alias: identifiers.next(),
    })
}

fn walk_match(pair: Pair<Rule>) -> Result<MatchClause, ParseError> {
    let mut patterns = Vec::new();
    let mut hints = Vec::new();
    let mut optional = false;
    for inner in pair.into_inner() {
        match inner.as_rule() {
            Rule::optional_kw => optional = true,
            Rule::pattern_list => {
                for p in inner.into_inner() {
                    patterns.push(walk_pattern(p)?);
                }
            }
            Rule::using_index_hint | Rule::using_scan_hint | Rule::using_join_hint => {
                hints.push(walk_match_hint(inner)?);
            }
            _ => {}
        }
    }
    Ok(MatchClause {
        optional,
        patterns,
        hints,
    })
}

fn walk_match_hint(pair: Pair<Rule>) -> Result<MatchHint, ParseError> {
    let rule = pair.as_rule();
    let identifiers = pair
        .into_inner()
        .filter(|item| item.as_rule() == Rule::ident)
        .map(ident_name)
        .collect::<Vec<_>>();
    match rule {
        Rule::using_index_hint => match identifiers.as_slice() {
            [variable, label, property] => Ok(MatchHint::Index {
                variable: variable.clone(),
                label: label.clone(),
                property: property.clone(),
            }),
            _ => Err(ParseError::Unexpected(
                "USING INDEX: expected variable, label, and property".into(),
            )),
        },
        Rule::using_scan_hint => match identifiers.as_slice() {
            [variable, label] => Ok(MatchHint::Scan {
                variable: variable.clone(),
                label: label.clone(),
            }),
            _ => Err(ParseError::Unexpected(
                "USING SCAN: expected variable and label".into(),
            )),
        },
        Rule::using_join_hint if !identifiers.is_empty() => Ok(MatchHint::Join {
            variables: identifiers,
        }),
        Rule::using_join_hint => Err(ParseError::Unexpected(
            "USING JOIN ON: expected at least one variable".into(),
        )),
        r => Err(unexpected("MATCH hint", r)),
    }
}

fn walk_order_by(pair: Pair<Rule>) -> Result<Vec<OrderItem>, ParseError> {
    let mut items = Vec::new();
    for inner in pair.into_inner() {
        if inner.as_rule() == Rule::order_items {
            for oi in inner.into_inner() {
                items.push(walk_order_item(oi)?);
            }
        }
    }
    Ok(items)
}

fn walk_order_item(pair: Pair<Rule>) -> Result<OrderItem, ParseError> {
    let mut iter = pair.into_inner();
    let expr_pair = iter
        .next()
        .ok_or_else(|| ParseError::Unexpected("order_item: empty".into()))?;
    let expr = walk_expr(expr_pair)?;
    let mut desc = false;
    for d in iter {
        if d.as_rule() == Rule::order_dir {
            desc = d.as_str().eq_ignore_ascii_case("DESC");
        }
    }
    Ok(OrderItem { expr, desc })
}

fn walk_return(pair: Pair<Rule>) -> Result<ReturnClause, ParseError> {
    for inner in pair.into_inner() {
        if inner.as_rule() == Rule::return_items {
            return walk_return_items(inner);
        }
    }
    Err(ParseError::Unexpected("RETURN: missing projection".into()))
}

fn walk_return_items(pair: Pair<Rule>) -> Result<ReturnClause, ParseError> {
    let mut items = Vec::new();
    let mut distinct = false;
    let mut include_existing = false;
    for ri in pair.into_inner() {
        match ri.as_rule() {
            Rule::kw_distinct => distinct = true,
            Rule::return_all => {
                include_existing = true;
                items.extend(
                    ri.into_inner()
                        .map(walk_return_item)
                        .collect::<Result<Vec<_>, _>>()?,
                );
            }
            Rule::return_item_list => {
                items.extend(
                    ri.into_inner()
                        .map(walk_return_item)
                        .collect::<Result<Vec<_>, _>>()?,
                );
            }
            r => return Err(unexpected("return items", r)),
        }
    }
    Ok(ReturnClause {
        distinct,
        include_existing,
        items,
    })
}

fn walk_return_item(pair: Pair<Rule>) -> Result<ReturnItem, ParseError> {
    let mut iter = pair.into_inner();
    let expr_pair = iter
        .next()
        .ok_or_else(|| ParseError::Unexpected("return_item: empty".into()))?;
    let expr = walk_expr(expr_pair)?;
    let mut alias = None;
    for a in iter {
        if a.as_rule() == Rule::alias {
            for ai in a.into_inner() {
                if ai.as_rule() == Rule::ident {
                    alias = Some(ident_name(ai));
                }
            }
        }
    }
    Ok(ReturnItem { expr, alias })
}

// --- patterns -------------------------------------------------------------

fn walk_insert_pattern(pair: Pair<Rule>) -> Result<Pattern, ParseError> {
    let mut parts = pair.into_inner();
    let first = parts
        .next()
        .ok_or_else(|| ParseError::Unexpected("INSERT: missing path".into()))?;
    let pattern = if let Some(path) = parts.next() {
        let mut pattern = walk_pattern_path(path, None)?;
        pattern.path_variable = Some(ident_name(first));
        pattern
    } else {
        walk_pattern_path(first, None)?
    };
    for chain in &pattern.chain {
        if chain.rel.direction == Direction::Undirected
            || chain.rel.types.len() != 1
            || chain.rel.range.is_some()
        {
            return Err(ParseError::Unexpected(
                "INSERT requires a directed relationship with a single type and no length range"
                    .into(),
            ));
        }
        if chain.rel.property_map.is_some() {
            return Err(ParseError::Unexpected(
                "INSERT relationship properties require a map literal".into(),
            ));
        }
    }
    Ok(pattern)
}

fn walk_pattern(pair: Pair<Rule>) -> Result<Pattern, ParseError> {
    let inner = first_inner(pair, "pattern")?;
    match inner.as_rule() {
        Rule::named_pattern => walk_named_pattern(inner),
        Rule::pattern_path => walk_pattern_path(inner, None),
        Rule::shortest_path_pattern => walk_shortest_path_pattern(inner),
        r => Err(unexpected("pattern", r)),
    }
}

fn walk_named_pattern(pair: Pair<Rule>) -> Result<Pattern, ParseError> {
    let mut inner = pair.into_inner();
    let variable = ident_name(
        inner
            .next()
            .ok_or_else(|| ParseError::Unexpected("named path: missing variable".into()))?,
    );
    let body = inner
        .next()
        .ok_or_else(|| ParseError::Unexpected("named path: missing pattern".into()))?;
    let mut pattern = match body.as_rule() {
        Rule::pattern_path => walk_pattern_path(body, None)?,
        Rule::shortest_path_pattern => walk_shortest_path_pattern(body)?,
        rule => return Err(unexpected("named path", rule)),
    };
    pattern.path_variable = Some(variable);
    Ok(pattern)
}

fn walk_shortest_path_pattern(pair: Pair<Rule>) -> Result<Pattern, ParseError> {
    let mut shortest = None;
    let mut path = None;
    for item in pair.into_inner() {
        match item.as_rule() {
            Rule::shortest_path_kind => {
                shortest = Some(if item.as_str().eq_ignore_ascii_case("shortestPath") {
                    ShortestPathMode::Single
                } else {
                    ShortestPathMode::All
                });
            }
            Rule::pattern_path => path = Some(item),
            r => return Err(unexpected("shortest path", r)),
        }
    }
    walk_pattern_path(
        path.ok_or_else(|| ParseError::Unexpected("shortest path: missing path".into()))?,
        shortest,
    )
}

fn walk_pattern_path(
    pair: Pair<Rule>,
    shortest: Option<ShortestPathMode>,
) -> Result<Pattern, ParseError> {
    let mut iter = pair.into_inner();
    let anchor = walk_node(
        iter.next()
            .ok_or_else(|| ParseError::Unexpected("pattern: missing anchor".into()))?,
    )?;
    let mut chain = Vec::new();
    for c in iter {
        if matches!(c.as_rule(), Rule::rel_chain | Rule::insert_rel_chain) {
            let mut ci = c.into_inner();
            let rel = walk_rel(
                ci.next()
                    .ok_or_else(|| ParseError::Unexpected("rel_chain: missing rel".into()))?,
            )?;
            let node = walk_node(
                ci.next()
                    .ok_or_else(|| ParseError::Unexpected("rel_chain: missing node".into()))?,
            )?;
            chain.push(RelChain { rel, node });
        }
    }
    Ok(Pattern {
        path_variable: None,
        anchor,
        chain,
        shortest,
    })
}

fn walk_node(pair: Pair<Rule>) -> Result<NodePattern, ParseError> {
    let mut var = None;
    let mut labels = Vec::new();
    let mut properties = Vec::new();
    let mut property_map = None;
    for inner in pair.into_inner() {
        match inner.as_rule() {
            Rule::ident => var = Some(ident_name(inner)),
            Rule::insert_labels => labels.extend(inner.into_inner().map(ident_name)),
            Rule::labels => {
                for l in inner.into_inner() {
                    if l.as_rule() == Rule::label {
                        for li in l.into_inner() {
                            if li.as_rule() == Rule::ident {
                                labels.push(ident_name(li));
                            }
                        }
                    }
                }
            }
            Rule::pattern_properties | Rule::insert_properties => {
                let value = first_inner(inner, "node properties")?;
                match value.as_rule() {
                    Rule::map_literal => properties = walk_map_entries(value)?,
                    Rule::param => property_map = Some(walk_expr(value)?),
                    rule => return Err(unexpected("node properties", rule)),
                }
            }
            _ => {}
        }
    }
    Ok(NodePattern {
        var,
        labels,
        properties,
        property_map,
    })
}

fn walk_rel(pair: Pair<Rule>) -> Result<RelPattern, ParseError> {
    let inner = first_inner(pair, "rel_pattern")?;
    let direction = match inner.as_rule() {
        Rule::rel_left => Direction::Incoming,
        Rule::rel_right => Direction::Outgoing,
        Rule::rel_undirected => Direction::Undirected,
        r => return Err(unexpected("rel direction", r)),
    };

    let mut var = None;
    let mut types = Vec::new();
    let mut properties = Vec::new();
    let mut property_map = None;
    let mut range = None;
    for d in inner.into_inner() {
        if d.as_rule() == Rule::rel_detail {
            for di in d.into_inner() {
                match di.as_rule() {
                    Rule::ident => var = Some(ident_name(di)),
                    Rule::rel_types => {
                        for t in di.into_inner() {
                            if t.as_rule() == Rule::ident {
                                types.push(ident_name(t));
                            }
                        }
                    }
                    Rule::pattern_properties => {
                        let value = first_inner(di, "relationship properties")?;
                        match value.as_rule() {
                            Rule::map_literal => properties = walk_map_entries(value)?,
                            Rule::param => property_map = Some(walk_expr(value)?),
                            rule => return Err(unexpected("relationship properties", rule)),
                        }
                    }
                    Rule::rel_range => range = Some(walk_relationship_range(di)?),
                    _ => {}
                }
            }
        }
    }
    Ok(RelPattern {
        var,
        direction,
        types,
        properties,
        property_map,
        range,
    })
}

fn walk_relationship_range(pair: Pair<Rule>) -> Result<RelationshipRange, ParseError> {
    let Some(bounds) = pair.into_inner().next() else {
        return Ok(RelationshipRange {
            start: None,
            end: None,
        });
    };

    match bounds.as_rule() {
        Rule::fixed_length => {
            let length = parse_range_bound(first_inner(bounds, "fixed relationship length")?)?;
            Ok(RelationshipRange {
                start: Some(length),
                end: Some(length),
            })
        }
        Rule::range_bounds => {
            let mut start = None;
            let mut end = None;
            for bound in bounds.into_inner() {
                match bound.as_rule() {
                    Rule::range_start => {
                        start = Some(parse_range_bound(first_inner(bound, "range start")?)?)
                    }
                    Rule::range_end => {
                        end = Some(parse_range_bound(first_inner(bound, "range end")?)?)
                    }
                    r => return Err(unexpected("relationship range", r)),
                }
            }
            Ok(RelationshipRange { start, end })
        }
        r => Err(unexpected("relationship range", r)),
    }
}

fn parse_range_bound(pair: Pair<Rule>) -> Result<u64, ParseError> {
    parse_unsigned_integer(pair.as_str())
}

/// Walk a `map_literal` rule's children and return the (key, value) pairs.
fn walk_map_entries(pair: Pair<Rule>) -> Result<Vec<(String, Expr)>, ParseError> {
    let mut out = Vec::new();
    for entry in pair.into_inner() {
        if entry.as_rule() != Rule::map_entry {
            continue;
        }
        let mut iter = entry.into_inner();
        let key_pair = iter
            .next()
            .ok_or_else(|| ParseError::Unexpected("map_entry: missing key".into()))?;
        let val_pair = iter
            .next()
            .ok_or_else(|| ParseError::Unexpected("map_entry: missing value".into()))?;
        let key = ident_name(key_pair);
        let val = walk_expr(val_pair)?;
        out.push((key, val));
    }
    Ok(out)
}

// --- expressions ----------------------------------------------------------

fn walk_expr(pair: Pair<Rule>) -> Result<Expr, ParseError> {
    match pair.as_rule() {
        Rule::expr => walk_expr(first_inner(pair, "expr")?),
        Rule::or_expr => walk_left_assoc_no_op(pair, BinOp::Or),
        Rule::xor_expr => walk_left_assoc_no_op(pair, BinOp::Xor),
        Rule::and_expr => walk_left_assoc_no_op(pair, BinOp::And),
        Rule::not_op => {
            let inner = first_operand(pair, "not")?;
            Ok(Expr::Unary {
                op: UnOp::Not,
                operand: Box::new(walk_expr(inner)?),
            })
        }
        Rule::cmp_expr => walk_cmp(pair),
        Rule::add_expr => walk_left_assoc_with_op(pair, |s| match s {
            "+" => Some(BinOp::Add),
            "-" => Some(BinOp::Sub),
            _ => None,
        }),
        Rule::mul_expr => walk_left_assoc_with_op(pair, |s| match s {
            "*" => Some(BinOp::Mul),
            "/" => Some(BinOp::Div),
            "%" => Some(BinOp::Mod),
            _ => None,
        }),
        Rule::pow_expr => walk_right_assoc_pow(pair),
        Rule::pos_op => {
            let inner = first_inner(pair, "positive")?;
            Ok(Expr::Unary {
                op: UnOp::Pos,
                operand: Box::new(walk_expr(inner)?),
            })
        }
        Rule::neg_op => {
            let inner = first_inner(pair, "neg")?;
            Ok(Expr::Unary {
                op: UnOp::Neg,
                operand: Box::new(walk_expr(inner)?),
            })
        }
        Rule::regex_expr => walk_left_assoc_with_op(pair, |s| match s {
            "=~" => Some(BinOp::RegexMatch),
            _ => None,
        }),
        Rule::postfix_expr => walk_postfix(pair),
        Rule::pattern_expression => walk_pattern_expression(pair),
        Rule::paren_expr => walk_expr(first_inner(pair, "paren")?),
        Rule::case_expression => walk_case_expression(pair),
        Rule::pattern_comprehension => walk_pattern_comprehension(pair),
        Rule::list_comprehension => walk_list_comprehension(pair),
        Rule::filter_expression => walk_filter_expression(pair),
        Rule::extract_expression => walk_extract_expression(pair),
        Rule::reduce_expression => walk_reduce_expression(pair),
        Rule::collection_predicate => walk_collection_predicate(pair),
        Rule::function_call => walk_function_call(pair),
        Rule::subquery_expression => walk_subquery_expression(pair),
        Rule::var_ref => {
            let inner = first_inner(pair, "var_ref")?;
            Ok(Expr::Variable(ident_name(inner)))
        }
        Rule::param => Ok(Expr::Param(ident_name(first_inner(pair, "parameter")?))),
        Rule::integer => {
            let s = pair.as_str();
            let value = parse_unsigned_integer(s).and_then(|value| {
                i64::try_from(value).map_err(|_| ParseError::InvalidInt(s.into()))
            })?;
            Ok(Expr::Literal(Literal::Int(value)))
        }
        Rule::float => {
            let s = pair.as_str();
            let value = s
                .parse::<f64>()
                .map_err(|_| ParseError::InvalidFloat(s.into()))?;
            if !value.is_finite() {
                return Err(ParseError::InvalidFloat(s.into()));
            }
            Ok(Expr::Literal(Literal::Float(value)))
        }
        Rule::string_lit => Ok(Expr::Literal(Literal::String(decode_string_literal(
            pair.as_str(),
        )?))),
        Rule::bool_lit => Ok(Expr::Literal(Literal::Bool(
            pair.as_str().eq_ignore_ascii_case("true"),
        ))),
        Rule::null_lit => Ok(Expr::Literal(Literal::Null)),
        Rule::list_lit => {
            let mut items = Vec::new();
            for item in pair.into_inner() {
                items.push(walk_expr(item)?);
            }
            Ok(Expr::List(items))
        }
        Rule::map_literal => {
            let entries = walk_map_entries(pair)?;
            Ok(Expr::Map(entries))
        }
        r => Err(unexpected("walk_expr", r)),
    }
}

fn parse_unsigned_integer(raw: &str) -> Result<u64, ParseError> {
    let (digits, radix) = if let Some(digits) = raw.strip_prefix("0x") {
        (digits, 16)
    } else if raw.len() > 1 && raw.starts_with('0') {
        (&raw[1..], 8)
    } else {
        (raw, 10)
    };
    u64::from_str_radix(digits, radix).map_err(|_| ParseError::InvalidInt(raw.into()))
}

fn walk_pattern_expression(pair: Pair<Rule>) -> Result<Expr, ParseError> {
    let pattern = match first_inner(pair, "pattern expression")? {
        path if path.as_rule() == Rule::pattern_expression_path => walk_pattern_path(path, None)?,
        shortest if shortest.as_rule() == Rule::shortest_path_pattern => {
            walk_shortest_path_pattern(shortest)?
        }
        other => return Err(unexpected("pattern expression", other.as_rule())),
    };
    Ok(Expr::PatternExpression {
        pattern: Box::new(pattern),
    })
}

fn walk_filter_expression(pair: Pair<Rule>) -> Result<Expr, ParseError> {
    let mut inner = pair.into_inner().filter(|item| !is_kw(item));
    let variable = ident_name(
        inner
            .next()
            .ok_or_else(|| ParseError::Unexpected("FILTER: missing variable".into()))?,
    );
    let source = walk_expr(
        inner
            .next()
            .ok_or_else(|| ParseError::Unexpected("FILTER: missing source".into()))?,
    )?;
    let predicate = inner.next().map(walk_expr).transpose()?.map(Box::new);
    Ok(Expr::Filter {
        variable,
        source: Box::new(source),
        predicate,
    })
}

fn walk_extract_expression(pair: Pair<Rule>) -> Result<Expr, ParseError> {
    let mut inner = pair.into_inner().filter(|item| !is_kw(item));
    let variable = ident_name(
        inner
            .next()
            .ok_or_else(|| ParseError::Unexpected("EXTRACT: missing variable".into()))?,
    );
    let source = walk_expr(
        inner
            .next()
            .ok_or_else(|| ParseError::Unexpected("EXTRACT: missing source".into()))?,
    )?;
    let projection = inner.next().map(walk_expr).transpose()?.map(Box::new);
    Ok(Expr::Extract {
        variable,
        source: Box::new(source),
        projection,
    })
}

fn walk_reduce_expression(pair: Pair<Rule>) -> Result<Expr, ParseError> {
    let mut inner = pair.into_inner().filter(|item| !is_kw(item));
    let accumulator = ident_name(
        inner
            .next()
            .ok_or_else(|| ParseError::Unexpected("REDUCE: missing accumulator".into()))?,
    );
    let initial = walk_expr(
        inner
            .next()
            .ok_or_else(|| ParseError::Unexpected("REDUCE: missing initial value".into()))?,
    )?;
    let variable = ident_name(
        inner
            .next()
            .ok_or_else(|| ParseError::Unexpected("REDUCE: missing variable".into()))?,
    );
    let source = walk_expr(
        inner
            .next()
            .ok_or_else(|| ParseError::Unexpected("REDUCE: missing source".into()))?,
    )?;
    let expression = inner.next().map(walk_expr).transpose()?.map(Box::new);
    Ok(Expr::Reduce {
        accumulator,
        initial: Box::new(initial),
        variable,
        source: Box::new(source),
        expression,
    })
}

fn walk_pattern_comprehension(pair: Pair<Rule>) -> Result<Expr, ParseError> {
    let mut path_variable = None;
    let mut pattern = None;
    let mut expressions = Vec::new();
    let mut has_where = false;
    for item in pair.into_inner() {
        match item.as_rule() {
            Rule::ident => path_variable = Some(ident_name(item)),
            Rule::pattern_expression_path => {
                pattern = Some(walk_pattern_path(item, None)?);
            }
            Rule::kw_where => has_where = true,
            Rule::expr => expressions.push(walk_expr(item)?),
            r => return Err(unexpected("pattern comprehension", r)),
        }
    }
    let mut expressions = expressions.into_iter();
    let predicate = if has_where {
        Some(Box::new(expressions.next().ok_or_else(|| {
            ParseError::Unexpected("pattern comprehension: missing WHERE predicate".into())
        })?))
    } else {
        None
    };
    let projection = expressions.next().ok_or_else(|| {
        ParseError::Unexpected("pattern comprehension: missing projection".into())
    })?;

    Ok(Expr::PatternComprehension {
        path_variable,
        pattern: Box::new(pattern.ok_or_else(|| {
            ParseError::Unexpected("pattern comprehension: missing pattern".into())
        })?),
        predicate,
        projection: Box::new(projection),
    })
}

fn walk_list_comprehension(pair: Pair<Rule>) -> Result<Expr, ParseError> {
    let mut inner = pair.into_inner();
    let variable =
        ident_name(inner.next().ok_or_else(|| {
            ParseError::Unexpected("list comprehension: missing variable".into())
        })?);
    let mut expressions = Vec::new();
    let mut has_where = false;
    for item in inner {
        match item.as_rule() {
            Rule::kw_in => {}
            Rule::kw_where => has_where = true,
            Rule::expr => expressions.push(walk_expr(item)?),
            r => return Err(unexpected("list comprehension", r)),
        }
    }
    let mut expressions = expressions.into_iter();
    let source = expressions
        .next()
        .ok_or_else(|| ParseError::Unexpected("list comprehension: missing source".into()))?;
    let predicate = if has_where {
        Some(Box::new(expressions.next().ok_or_else(|| {
            ParseError::Unexpected("list comprehension: missing WHERE predicate".into())
        })?))
    } else {
        None
    };
    let projection = expressions.next().map(Box::new);

    Ok(Expr::ListComprehension {
        variable,
        source: Box::new(source),
        predicate,
        projection,
    })
}

fn walk_collection_predicate(pair: Pair<Rule>) -> Result<Expr, ParseError> {
    let mut inner = pair.into_inner();
    let kind_pair = inner.next().ok_or_else(|| {
        ParseError::Unexpected("collection predicate: missing predicate kind".into())
    })?;
    let kind = match kind_pair.as_str().to_ascii_lowercase().as_str() {
        "all" => CollectionPredicateKind::All,
        "any" => CollectionPredicateKind::Any,
        "none" => CollectionPredicateKind::None,
        "single" => CollectionPredicateKind::Single,
        _ => return Err(unexpected("collection predicate kind", kind_pair.as_rule())),
    };
    let variable =
        ident_name(inner.next().ok_or_else(|| {
            ParseError::Unexpected("collection predicate: missing variable".into())
        })?);
    let mut expressions = inner.filter(|item| !is_kw(item)).map(walk_expr);
    let source = expressions
        .next()
        .ok_or_else(|| ParseError::Unexpected("collection predicate: missing source".into()))??;
    let predicate = expressions.next().transpose()?.map(Box::new);

    Ok(Expr::CollectionPredicate {
        kind,
        variable,
        source: Box::new(source),
        predicate,
    })
}

fn walk_case_expression(pair: Pair<Rule>) -> Result<Expr, ParseError> {
    let mut operand = None;
    let mut alternatives = Vec::new();
    let mut else_expr = None;

    for item in pair.into_inner() {
        match item.as_rule() {
            Rule::expr if alternatives.is_empty() && operand.is_none() => {
                operand = Some(Box::new(walk_expr(item)?));
            }
            Rule::case_alternative => alternatives.push(walk_case_alternative(item)?),
            Rule::case_default => {
                else_expr = Some(Box::new(walk_expr(first_operand(item, "case ELSE")?)?));
            }
            r if is_kw_rule(r) => {}
            r => return Err(unexpected("case expression", r)),
        }
    }

    Ok(Expr::Case {
        operand,
        alternatives,
        else_expr,
    })
}

fn walk_case_alternative(pair: Pair<Rule>) -> Result<CaseAlternative, ParseError> {
    let mut expressions = pair.into_inner().filter(|item| !is_kw(item)).map(walk_expr);
    let when = expressions
        .next()
        .ok_or_else(|| ParseError::Unexpected("case WHEN: missing predicate".into()))??;
    let then = expressions
        .next()
        .ok_or_else(|| ParseError::Unexpected("case THEN: missing value".into()))??;
    Ok(CaseAlternative { when, then })
}

fn walk_function_call(pair: Pair<Rule>) -> Result<Expr, ParseError> {
    let mut inner = pair.into_inner();
    let name_pair = inner
        .next()
        .ok_or_else(|| ParseError::Unexpected("function call: missing name".into()))?;
    let name = name_pair
        .into_inner()
        .map(ident_name)
        .collect::<Vec<_>>()
        .join(".");

    let mut distinct = false;
    let arguments = match inner.next() {
        None => FunctionArguments::Expressions(Vec::new()),
        Some(body) => {
            let mut expressions = Vec::new();
            let mut wildcard = false;
            for item in body.into_inner() {
                match item.as_rule() {
                    Rule::kw_distinct => distinct = true,
                    Rule::wildcard_argument => wildcard = true,
                    Rule::expression_list => {
                        expressions = item
                            .into_inner()
                            .map(walk_expr)
                            .collect::<Result<Vec<_>, _>>()?;
                    }
                    r => return Err(unexpected("function call body", r)),
                }
            }
            if wildcard {
                FunctionArguments::Wildcard
            } else {
                FunctionArguments::Expressions(expressions)
            }
        }
    };

    Ok(Expr::FunctionCall {
        name,
        distinct,
        arguments,
    })
}

fn walk_subquery_expression(pair: Pair<Rule>) -> Result<Expr, ParseError> {
    let mut kind = None;
    let mut clauses = Vec::new();
    for part in pair.into_inner() {
        match part.as_rule() {
            Rule::kw_exists => kind = Some(SubqueryExprKind::Exists),
            Rule::kw_count => kind = Some(SubqueryExprKind::Count),
            Rule::clause => clauses.push(walk_clause(part)?),
            _ => clauses.push(walk_clause(part)?),
        }
    }
    validate_clause_placement(&clauses)?;
    Ok(Expr::Subquery {
        kind: kind
            .ok_or_else(|| ParseError::Unexpected("subquery expression: missing kind".into()))?,
        clauses,
    })
}

/// `or_expr` and `and_expr` interleave operand - kw_or/kw_and - operand - ...
/// We walk operands and skip the keyword tokens.
fn walk_left_assoc_no_op(pair: Pair<Rule>, op: BinOp) -> Result<Expr, ParseError> {
    let mut acc: Option<Expr> = None;
    for inner in pair.into_inner() {
        if is_kw(&inner) {
            continue;
        }
        let next = walk_expr(inner)?;
        acc = Some(match acc {
            None => next,
            Some(lhs) => Expr::Binary {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(next),
            },
        });
    }
    acc.ok_or_else(|| ParseError::Unexpected("left_assoc: no operands".into()))
}

/// `add_expr` and `mul_expr` interleave operand, op, operand, op, ...
fn walk_left_assoc_with_op<F>(pair: Pair<Rule>, op_for: F) -> Result<Expr, ParseError>
where
    F: Fn(&str) -> Option<BinOp>,
{
    let mut iter = pair.into_inner();
    let first = iter
        .next()
        .ok_or_else(|| ParseError::Unexpected("arith: empty".into()))?;
    let mut acc = walk_expr(first)?;
    while let Some(op_pair) = iter.next() {
        let op = op_for(op_pair.as_str())
            .ok_or_else(|| ParseError::Unexpected(format!("arith op: {}", op_pair.as_str())))?;
        let rhs_pair = iter
            .next()
            .ok_or_else(|| ParseError::Unexpected("arith: missing rhs".into()))?;
        let rhs = walk_expr(rhs_pair)?;
        acc = Expr::Binary {
            op,
            lhs: Box::new(acc),
            rhs: Box::new(rhs),
        };
    }
    Ok(acc)
}

fn walk_right_assoc_pow(pair: Pair<Rule>) -> Result<Expr, ParseError> {
    let mut iter = pair.into_inner();
    let lhs = walk_expr(
        iter.next()
            .ok_or_else(|| ParseError::Unexpected("power: empty".into()))?,
    )?;
    let Some(op) = iter.next() else {
        return Ok(lhs);
    };
    if op.as_rule() != Rule::pow_op {
        return Err(unexpected("power", op.as_rule()));
    }
    let rhs = walk_expr(
        iter.next()
            .ok_or_else(|| ParseError::Unexpected("power: missing rhs".into()))?,
    )?;
    Ok(Expr::Binary {
        op: BinOp::Pow,
        lhs: Box::new(lhs),
        rhs: Box::new(rhs),
    })
}

fn walk_cmp(pair: Pair<Rule>) -> Result<Expr, ParseError> {
    let mut iter = pair.into_inner();
    let lhs_pair = iter
        .next()
        .ok_or_else(|| ParseError::Unexpected("cmp: empty".into()))?;
    let lhs = walk_expr(lhs_pair)?;
    let tail = match iter.next() {
        Some(p) => p,
        None => return Ok(lhs),
    };
    if tail.as_rule() == Rule::rel_comparison_tail {
        let mut operators = Vec::new();
        let mut arguments = vec![lhs];
        for comparison in std::iter::once(tail).chain(iter) {
            let mut parts = comparison.into_inner();
            let op = comparison_op(
                parts
                    .next()
                    .ok_or_else(|| ParseError::Unexpected("comparison: missing op".into()))?
                    .as_str(),
            )?;
            let argument = walk_expr(
                parts
                    .next()
                    .ok_or_else(|| ParseError::Unexpected("comparison: missing rhs".into()))?,
            )?;
            operators.push(op);
            arguments.push(argument);
        }
        if operators.len() == 1 {
            return Ok(Expr::Binary {
                op: operators[0],
                lhs: Box::new(arguments.remove(0)),
                rhs: Box::new(arguments.remove(0)),
            });
        }
        return Ok(Expr::ComparisonChain {
            operators,
            arguments,
        });
    }
    match tail.as_rule() {
        Rule::cmp_op_tail => {
            let mut tail_iter = tail.into_inner();
            let op_pair = tail_iter
                .next()
                .ok_or_else(|| ParseError::Unexpected("cmp_op_tail: missing op".into()))?;
            let rhs_pair = tail_iter
                .next()
                .ok_or_else(|| ParseError::Unexpected("cmp_op_tail: missing rhs".into()))?;
            let op = comparison_op(op_pair.as_str())?;
            let rhs = walk_expr(rhs_pair)?;
            Ok(Expr::Binary {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            })
        }
        Rule::in_op_tail => {
            let rhs_pair = first_operand(tail, "in_op_tail")?;
            let rhs = walk_expr(rhs_pair)?;
            Ok(Expr::Binary {
                op: BinOp::In,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            })
        }
        Rule::starts_with_tail => {
            let rhs_pair = first_operand(tail, "starts_with_tail")?;
            let rhs = walk_expr(rhs_pair)?;
            Ok(Expr::Binary {
                op: BinOp::StartsWith,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            })
        }
        Rule::ends_with_tail => {
            let rhs_pair = first_operand(tail, "ends_with_tail")?;
            let rhs = walk_expr(rhs_pair)?;
            Ok(Expr::Binary {
                op: BinOp::EndsWith,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            })
        }
        Rule::contains_tail => {
            let rhs_pair = first_operand(tail, "contains_tail")?;
            let rhs = walk_expr(rhs_pair)?;
            Ok(Expr::Binary {
                op: BinOp::Contains,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            })
        }
        Rule::is_null_tail => Ok(Expr::Unary {
            op: UnOp::IsNull,
            operand: Box::new(lhs),
        }),
        Rule::is_not_null_tail => Ok(Expr::Unary {
            op: UnOp::IsNotNull,
            operand: Box::new(lhs),
        }),
        r => Err(unexpected("cmp tail", r)),
    }
}

fn comparison_op(operator: &str) -> Result<BinOp, ParseError> {
    match operator {
        "=" => Ok(BinOp::Eq),
        "<>" => Ok(BinOp::Neq),
        "<" => Ok(BinOp::Lt),
        "<=" => Ok(BinOp::Lte),
        ">" => Ok(BinOp::Gt),
        ">=" => Ok(BinOp::Gte),
        other => Err(ParseError::Unexpected(format!("cmp op: {other}"))),
    }
}

fn walk_postfix(pair: Pair<Rule>) -> Result<Expr, ParseError> {
    let mut iter = pair.into_inner();
    let first = iter
        .next()
        .ok_or_else(|| ParseError::Unexpected("postfix: empty".into()))?;
    let mut acc = walk_expr(first)?;
    for p in iter {
        match p.as_rule() {
            Rule::prop_access => {
                let key = first_inner(p, "prop_access")?;
                acc = Expr::Property {
                    base: Box::new(acc),
                    key: ident_name(key),
                };
            }
            Rule::label_predicate => {
                let labels = p
                    .into_inner()
                    .filter(|label| label.as_rule() == Rule::label)
                    .map(|label| first_inner(label, "label predicate").map(ident_name))
                    .collect::<Result<Vec<_>, _>>()?;
                acc = Expr::LabelPredicate {
                    expression: Box::new(acc),
                    labels,
                };
            }
            Rule::collection_subscript => {
                acc = Expr::Subscript {
                    base: Box::new(acc),
                    index: Box::new(walk_expr(first_inner(p, "subscript")?)?),
                };
            }
            Rule::collection_slice => {
                let mut start = None;
                let mut end = None;
                for bound in p.into_inner() {
                    match bound.as_rule() {
                        Rule::slice_start => {
                            start = Some(Box::new(walk_expr(first_inner(bound, "slice start")?)?));
                        }
                        Rule::slice_end => {
                            end = Some(Box::new(walk_expr(first_inner(bound, "slice end")?)?));
                        }
                        r => return Err(unexpected("slice", r)),
                    }
                }
                acc = Expr::Slice {
                    base: Box::new(acc),
                    start,
                    end,
                };
            }
            Rule::map_projection => {
                let items = p
                    .into_inner()
                    .map(walk_map_projection_item)
                    .collect::<Result<Vec<_>, _>>()?;
                acc = Expr::MapProjection {
                    base: Box::new(acc),
                    items,
                };
            }
            r => return Err(unexpected("postfix", r)),
        }
    }
    Ok(acc)
}

fn walk_map_projection_item(pair: Pair<Rule>) -> Result<MapProjectionItem, ParseError> {
    match pair.as_rule() {
        Rule::map_projection_literal => {
            let mut inner = pair.into_inner();
            let key = ident_name(
                inner
                    .next()
                    .ok_or_else(|| ParseError::Unexpected("map projection: missing key".into()))?,
            );
            let value =
                walk_expr(inner.next().ok_or_else(|| {
                    ParseError::Unexpected("map projection: missing value".into())
                })?)?;
            Ok(MapProjectionItem::Literal { key, value })
        }
        Rule::map_projection_property => Ok(MapProjectionItem::Property(ident_name(first_inner(
            pair,
            "map projection property",
        )?))),
        Rule::map_projection_variable => Ok(MapProjectionItem::Variable(ident_name(first_inner(
            pair,
            "map projection variable",
        )?))),
        Rule::map_projection_all => Ok(MapProjectionItem::AllProperties),
        r => Err(unexpected("map projection item", r)),
    }
}

fn ident_name(pair: Pair<Rule>) -> String {
    let raw = pair.as_str();
    if raw.starts_with('`') && raw.ends_with('`') {
        raw[1..raw.len() - 1].replace("``", "`")
    } else {
        raw.to_string()
    }
}

fn decode_string_literal(raw: &str) -> Result<String, ParseError> {
    let mut chars = raw[1..raw.len() - 1].chars().peekable();
    let mut decoded = String::new();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            decoded.push(ch);
            continue;
        }

        let escape = chars
            .next()
            .ok_or_else(|| ParseError::InvalidString("trailing backslash".into()))?;
        match escape {
            'a' => decoded.push('\u{0007}'),
            'b' => decoded.push('\u{0008}'),
            'f' => decoded.push('\u{000c}'),
            'n' => decoded.push('\n'),
            'r' => decoded.push('\r'),
            't' => decoded.push('\t'),
            'v' => decoded.push('\u{000b}'),
            '\\' => decoded.push('\\'),
            '\'' => decoded.push('\''),
            '"' => decoded.push('"'),
            '?' => decoded.push('?'),
            'u' => {
                let code = read_hex_escape(&mut chars, 4)?;
                if (0xd800..=0xdbff).contains(&code) {
                    if chars.next() != Some('\\') || chars.next() != Some('u') {
                        return Err(ParseError::InvalidString(
                            "high surrogate must be followed by a low surrogate".into(),
                        ));
                    }
                    let low = read_hex_escape(&mut chars, 4)?;
                    if !(0xdc00..=0xdfff).contains(&low) {
                        return Err(ParseError::InvalidString(
                            "high surrogate must be followed by a low surrogate".into(),
                        ));
                    }
                    let scalar = 0x10000 + ((code - 0xd800) << 10) + (low - 0xdc00);
                    decoded.push(char::from_u32(scalar).ok_or_else(|| {
                        ParseError::InvalidString(format!("invalid Unicode scalar U+{scalar:04X}"))
                    })?);
                } else {
                    decoded.push(decode_scalar(code)?);
                }
            }
            'U' => decoded.push(decode_scalar(read_hex_escape(&mut chars, 8)?)?),
            other => {
                return Err(ParseError::InvalidString(format!(
                    "unknown escape sequence \\{other}"
                )));
            }
        }
    }
    Ok(decoded)
}

fn read_hex_escape(
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
    digits: usize,
) -> Result<u32, ParseError> {
    let mut value = 0_u32;
    for _ in 0..digits {
        let digit = chars
            .next()
            .and_then(|ch| ch.to_digit(16))
            .ok_or_else(|| ParseError::InvalidString("incomplete Unicode escape".into()))?;
        value = (value << 4) | digit;
    }
    Ok(value)
}

fn decode_scalar(value: u32) -> Result<char, ParseError> {
    char::from_u32(value)
        .ok_or_else(|| ParseError::InvalidString(format!("invalid Unicode scalar U+{value:04X}")))
}

// --- helpers --------------------------------------------------------------

fn first_inner<'a>(pair: Pair<'a, Rule>, what: &'static str) -> Result<Pair<'a, Rule>, ParseError> {
    pair.into_inner()
        .next()
        .ok_or_else(|| ParseError::Unexpected(format!("{what}: missing inner")))
}

/// Return the first child that isn't a `kw_*` token.
fn first_operand<'a>(
    pair: Pair<'a, Rule>,
    what: &'static str,
) -> Result<Pair<'a, Rule>, ParseError> {
    for inner in pair.into_inner() {
        if !is_kw(&inner) {
            return Ok(inner);
        }
    }
    Err(ParseError::Unexpected(format!("{what}: missing operand")))
}

fn is_kw(p: &Pair<Rule>) -> bool {
    is_kw_rule(p.as_rule())
}

fn is_kw_rule(rule: Rule) -> bool {
    matches!(
        rule,
        Rule::kw_match
            | Rule::kw_optional
            | Rule::kw_where
            | Rule::kw_return
            | Rule::kw_as
            | Rule::kw_order
            | Rule::kw_by
            | Rule::kw_asc
            | Rule::kw_desc
            | Rule::kw_limit
            | Rule::kw_skip
            | Rule::kw_offset
            | Rule::kw_with
            | Rule::kw_and
            | Rule::kw_or
            | Rule::kw_xor
            | Rule::kw_not
            | Rule::kw_in
            | Rule::kw_true
            | Rule::kw_false
            | Rule::kw_null
            | Rule::kw_is
            | Rule::kw_starts
            | Rule::kw_ends
            | Rule::kw_contains
            | Rule::kw_distinct
            | Rule::kw_create
            | Rule::kw_merge
            | Rule::kw_set
            | Rule::kw_delete
            | Rule::kw_detach
            | Rule::kw_unwind
            | Rule::kw_on
            | Rule::kw_call
            | Rule::kw_yield
            | Rule::kw_case
            | Rule::kw_when
            | Rule::kw_then
            | Rule::kw_else
            | Rule::kw_end
            | Rule::kw_union
            | Rule::kw_all
            | Rule::kw_any
            | Rule::kw_none
            | Rule::kw_single
            | Rule::kw_filter
            | Rule::kw_extract
            | Rule::kw_reduce
            | Rule::kw_shortest_path
            | Rule::kw_all_shortest_paths
    )
}

fn unexpected(ctx: &str, rule: Rule) -> ParseError {
    ParseError::Unexpected(format!("{ctx}: {rule:?}"))
}
