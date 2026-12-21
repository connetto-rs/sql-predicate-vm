//! Conditions PostgreSQL refuses while it parses them, before any row runs.

use crate::{CompileError, TableId};
use pg_diesel::PgDieselDatabase;
use sql_traits::prelude::{DatabaseLike, IdentifierCase};
use sql_traits::structs::{ExpressionScope, SemanticProofs};
use sqlparser::ast::Expr;
use sqlparser::dialect::PostgreSqlDialect;
use sqlparser_expr_eval::{evaluate, Guarantees};
use std::format;
use std::string::ToString;

/// Refuses `condition`, read against the table `table_id` of `database`, when
/// PostgreSQL 18 raises an error parsing it whatever the rows, as it raises
/// `42883` for `n > 0 OR 1 = TRUE`.
///
/// A condition sqlparser-expr-eval does not read over the catalog is left to
/// the rest of compilation.
pub fn postgres(
    condition: &Expr,
    table_id: TableId,
    database: &PgDieselDatabase,
) -> Result<(), CompileError> {
    let Some(table) = usize::try_from(table_id)
        .ok()
        .and_then(|table_id| database.table_by_id(table_id))
    else {
        return Ok(());
    };
    let Ok(mut proofs) = SemanticProofs::for_expression(
        condition,
        &ExpressionScope::Table(table),
        database,
        IdentifierCase::Folded,
    ) else {
        return Ok(());
    };
    let Some(raises) = evaluate(
        condition,
        &PostgreSqlDialect {},
        &mut proofs.view(),
        &Guarantees::new(),
    )
    .ok()
    .and_then(|evaluation| evaluation.parse_refusal()) else {
        return Ok(());
    };
    Err(CompileError::RefusedByEngine {
        engine: "PostgreSQL",
        reason: raises.sqlstate().map_or_else(
            || "it raises an error parsing the condition".to_string(),
            |sqlstate| format!("it raises SQLSTATE {sqlstate} parsing the condition"),
        ),
    })
}
