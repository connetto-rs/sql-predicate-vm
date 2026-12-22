//! Conditions PostgreSQL refuses while it parses them, before any row runs.

use crate::backend::{Backend, Postgres};
use crate::{CompileError, TableId};
use pg_diesel::PgDieselDatabase;
use sql_traits::prelude::DatabaseLike;
use sql_traits::structs::{ExpressionScope, SemanticProofs};
use sqlparser::ast::Expr;
use sqlparser::dialect::PostgreSqlDialect;
use sqlparser_expr_eval::{evaluate, Guarantees, Raises};
use std::format;

/// Refuses `condition`, read against the table `table_id` of `database`, when
/// PostgreSQL 18 raises an error of one known SQLSTATE parsing it whatever
/// the rows, as it raises `42883` for `n > 0 OR 1 = TRUE`.
///
/// A condition sqlparser-expr-eval does not read over the catalog, or whose
/// refusal it does not know the SQLSTATE of, is left to the rest of
/// compilation.
pub fn postgres(
    condition: &Expr,
    table_id: TableId,
    database: &PgDieselDatabase,
) -> Result<(), CompileError> {
    let refusal = usize::try_from(table_id)
        .ok()
        .and_then(|table_id| database.table_by_id(table_id))
        .and_then(|table| {
            SemanticProofs::for_expression(
                condition,
                &ExpressionScope::Table(table),
                database,
                <Postgres as Backend>::COLUMN_NAME_CASE,
            )
            .ok()
        })
        .and_then(|mut proofs| {
            evaluate(
                condition,
                &PostgreSqlDialect {},
                &mut proofs.view(),
                &Guarantees::new(),
            )
            .ok()
            .and_then(|evaluation| evaluation.parse_refusal())
        })
        .and_then(Raises::sqlstate);
    refusal.map_or(Ok(()), |sqlstate| {
        Err(CompileError::RefusedByEngine {
            engine: "PostgreSQL",
            reason: format!("it raises SQLSTATE {sqlstate} parsing the condition"),
        })
    })
}
