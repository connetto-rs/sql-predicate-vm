//! Conditions PostgreSQL refuses while it parses them, before any row runs.

use crate::backend::{Backend, Postgres};
use crate::{CompileError, TableId};
use pg_diesel::PgDieselDatabase;
use sql_traits::prelude::DatabaseLike;
use sql_traits::structs::{ExpressionScope, SemanticProofs};
use sqlparser::ast::Expr;
use sqlparser::dialect::PostgreSqlDialect;
use sqlparser_expr_eval::{evaluate, Guarantees};
use sqlstate::SqlState;
use std::format;
use std::string::String;

/// Refuses `condition`, read against the table `table_id` of `database`, when
/// PostgreSQL 18 raises an error of one known SQLSTATE parsing it whatever
/// the rows, as it raises `42883` for `n > 0 OR 1 = TRUE`. The reason is
/// PostgreSQL's message and SQLSTATE.
///
/// A condition sqlparser-expr-eval does not read over the catalog, or whose
/// refusal it does not know the SQLSTATE of, is left to the rest of
/// compilation.
pub fn postgres(
    condition: &Expr,
    table_id: TableId,
    database: &PgDieselDatabase,
) -> Result<(), CompileError> {
    refusal(condition, table_id, database).map_or(Ok(()), |reason| {
        Err(CompileError::RefusedByEngine {
            engine: "PostgreSQL",
            reason,
        })
    })
}

/// Why PostgreSQL refuses `condition` while it parses it, `None` where it is
/// not known to.
fn refusal(condition: &Expr, table_id: TableId, database: &PgDieselDatabase) -> Option<String> {
    let table = usize::try_from(table_id)
        .ok()
        .and_then(|table_id| database.table_by_id(table_id))?;
    let mut proofs = SemanticProofs::for_expression(
        condition,
        &ExpressionScope::Table(table),
        database,
        <Postgres as Backend>::COLUMN_NAME_CASE,
    )
    .ok()?;
    evaluate(
        condition,
        &PostgreSqlDialect {},
        &mut proofs.view(),
        &Guarantees::new(),
    )
    .ok()
    .and_then(|evaluation| {
        let sqlstate = evaluation.parse_refusal()?.sqlstate()?;
        Some(reason(evaluation.parse_refusal_message(), sqlstate))
    })
}

/// `message` followed by `sqlstate`, or `sqlstate` alone where the message
/// is not known.
pub fn reason(message: Option<&str>, sqlstate: SqlState) -> String {
    message.map_or_else(
        || format!("SQLSTATE {sqlstate}"),
        |message| format!("{message} (SQLSTATE {sqlstate})"),
    )
}

#[cfg(test)]
mod tests {
    use super::reason;
    use sqlstate::pg;

    #[test]
    fn a_refusal_of_no_known_message_keeps_its_sqlstate() {
        assert_eq!(reason(None, pg::UNDEFINED_FUNCTION), "SQLSTATE 42883");
    }
}
