//! Shared SQL literal parsing helpers used by all backend impls.

use crate::backend::{NoCustom, ScalarFamily, ValueKind};
use crate::CompileError;
use sqlparser::ast::Value as SqlValue;

pub(super) fn err_shape<C: core::fmt::Debug + Copy>(
    sql: &SqlValue,
    target: ValueKind<C>,
) -> CompileError {
    // Binds are substituted before literals are read, so a placeholder here had none.
    if let SqlValue::Placeholder(placeholder) = sql {
        return CompileError::UnboundPlaceholder {
            placeholder: placeholder.clone(),
        };
    }
    CompileError::TypeError(format!("cannot use SQL literal {sql:?} as {target:?}"))
}

pub(super) fn err_parse(
    sql: &SqlValue,
    family: ScalarFamily,
    msg: impl core::fmt::Display,
) -> CompileError {
    err_parse_kind(sql, ValueKind::<NoCustom>::from(family), msg)
}

pub(super) fn err_parse_kind<C: core::fmt::Debug + Copy>(
    sql: &SqlValue,
    target: ValueKind<C>,
    msg: impl core::fmt::Display,
) -> CompileError {
    CompileError::TypeError(format!(
        "cannot parse SQL literal {sql:?} as {target:?}: {msg}"
    ))
}

pub(super) fn parse_i64_literal(n: &str, sql: &SqlValue) -> Result<i64, CompileError> {
    sql_values::parse_i64(n).ok_or_else(|| match n.parse::<i64>() {
        Err(e) => err_parse(sql, ScalarFamily::Int, e),
        Ok(_) => err_parse(sql, ScalarFamily::Int, "not an integer"),
    })
}

pub(super) fn parse_f64_literal(n: &str, sql: &SqlValue) -> Result<f64, CompileError> {
    sql_values::parse_f64(n).ok_or_else(|| match n.parse::<f64>() {
        Err(e) => err_parse(sql, ScalarFamily::Float, e),
        Ok(_) => err_parse(sql, ScalarFamily::Float, "not a float"),
    })
}

pub(super) fn parse_decimal_literal<D: crate::backend::ScalarDecimal>(
    n: &str,
    sql: &SqlValue,
) -> Result<D, CompileError> {
    D::parse_decimal(n).ok_or_else(|| match n.parse::<bigdecimal::BigDecimal>() {
        Err(e) => err_parse(sql, ScalarFamily::Decimal, e),
        Ok(_) => err_parse(sql, ScalarFamily::Decimal, "not a decimal"),
    })
}

pub(super) fn parse_interval_literal(
    s: &str,
    sql: &SqlValue,
) -> Result<crate::backend::Interval, CompileError> {
    crate::backend::Interval::parse(s)
        .ok_or_else(|| err_parse(sql, ScalarFamily::Interval, "not an interval"))
}

pub(super) fn parse_json(s: &str, sql: &SqlValue) -> Result<serde_json::Value, CompileError> {
    serde_json::from_str(s).map_err(|e| err_parse(sql, ScalarFamily::Json, e))
}

/// Extract a string payload from a sqlparser quoted-string variant.
///
/// `SingleQuotedString`, `DoubleQuotedString`, `NationalStringLiteral`,
/// and `EscapedStringLiteral` all carry a plain `String`.
pub(super) fn quoted_string(sql: &SqlValue) -> Option<&str> {
    match sql {
        SqlValue::SingleQuotedString(s)
        | SqlValue::DoubleQuotedString(s)
        | SqlValue::NationalStringLiteral(s)
        | SqlValue::EscapedStringLiteral(s) => Some(s),
        _ => None,
    }
}
