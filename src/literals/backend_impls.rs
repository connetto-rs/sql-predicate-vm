//! `SqlLiteralParse` implementations for the three shipped backends, which differ only in their
//! `BOOL`, `UUID`, `JSON`, `JSONB` and `INTERVAL` literals.

use super::parse_helpers::{
    err_shape, parse_date_literal, parse_decimal_literal, parse_f64_literal, parse_hex_bytes,
    parse_i64_literal, parse_interval_literal, parse_json, parse_time_literal,
    parse_timestamp_literal, parse_timestamp_tz_literal, parse_uuid_as_string, quoted_string,
};
use super::{parse_custom_literal, SqlLiteralParse};
use crate::backend::pg_text::{cell_value, CellValueError};
use crate::backend::{
    at_float4, declared_type_of, DeclaredType, FloatWidth, IntWidth, MySql, NumericWidth, Postgres,
    SQLite, ScalarFamily, SqliteJson, TextWidth, Value, ValueKind, ValueKindOf,
};
use crate::{CompileError, NotServed};
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use sql_values::postgres::PgJsonb;
use sqlparser::ast::Value as SqlValue;

/// Parse `sql` as `target` for a backend on the standard carriers, asking `specific` first for
/// the families whose literal the backend spells its own way, which include every date and time.
fn parse_standard_literal<B>(
    sql: &SqlValue,
    target: ValueKindOf<B>,
    specific: impl FnOnce(ScalarFamily) -> Option<Result<Value<B>, CompileError>>,
) -> Result<Value<B>, CompileError>
where
    B: SqlLiteralParse<Int = i64, Float = f64, String = String, Bytes = Vec<u8>>,
{
    if matches!(sql, SqlValue::Null) {
        return Ok(Value::Null);
    }
    let family = match target {
        ValueKind::Builtin(family) => family,
        ValueKind::Custom(custom) => return parse_custom_literal::<B>(sql, custom),
    };
    if let Some(parsed) = specific(family) {
        return parsed;
    }
    match (family, sql) {
        (ScalarFamily::Int, SqlValue::Number(n, _))
            if B::numeric_literal_family(n) != ScalarFamily::Int =>
        {
            B::parse_literal(sql, B::numeric_literal_family(n).into())
        }
        (ScalarFamily::Int, SqlValue::Number(n, _)) => Ok(Value::Int(parse_i64_literal(n, sql)?)),
        (ScalarFamily::Float, SqlValue::Number(n, _)) => {
            Ok(Value::Float(parse_f64_literal(n, sql)?))
        }
        (ScalarFamily::String, _) => quoted_string(sql)
            .map(|s| Value::String(s.to_string()))
            .ok_or_else(|| err_shape(sql, target)),
        (ScalarFamily::Bytes, SqlValue::HexStringLiteral(s)) => {
            Ok(Value::Bytes(parse_hex_bytes(s, sql)?))
        }
        (ScalarFamily::Decimal, SqlValue::Number(n, _)) => {
            Ok(Value::Decimal(parse_decimal_literal::<B::Decimal>(n, sql)?))
        }
        _ => Err(err_shape(sql, target)),
    }
}

/// A date or time literal for a backend carrying them as `chrono` values, `None` for any other
/// family.
fn chrono_datetime_literal<B>(
    sql: &SqlValue,
    target: ValueKindOf<B>,
    family: ScalarFamily,
) -> Option<Result<Value<B>, CompileError>>
where
    B: SqlLiteralParse<
        Timestamp = chrono::NaiveDateTime,
        TimestampTz = chrono::DateTime<chrono::Utc>,
        Date = chrono::NaiveDate,
        Time = chrono::NaiveTime,
    >,
{
    let text = || quoted_string(sql).ok_or_else(|| err_shape(sql, target));
    Some(match family {
        ScalarFamily::Timestamp => {
            text().and_then(|s| parse_timestamp_literal(s, sql).map(Value::Timestamp))
        }
        ScalarFamily::TimestampTz => {
            text().and_then(|s| parse_timestamp_tz_literal(s, sql).map(Value::TimestampTz))
        }
        ScalarFamily::Date => text().and_then(|s| parse_date_literal(s, sql).map(Value::Date)),
        ScalarFamily::Time => text().and_then(|s| parse_time_literal(s, sql).map(Value::Time)),
        _ => return None,
    })
}

impl<V: postgres_jsonb_canonical::PgVersion + 'static> SqlLiteralParse for Postgres<V> {
    fn parse_literal(
        sql: &SqlValue,
        target: ValueKindOf<Self>,
    ) -> Result<Value<Self>, CompileError> {
        Self::parse_literal_beside(sql, target, None)
    }

    /// Measured on 18: a quoted literal is typed as the expression beside
    /// it, so `r = '0.1'` reads float4 and `i + '1'` computes in 32 bits.
    fn parse_literal_beside(
        sql: &SqlValue,
        target: ValueKindOf<Self>,
        beside: crate::bytecode::ResultWidth,
    ) -> Result<Value<Self>, CompileError> {
        parse_standard_literal(sql, target, |family| match (family, sql) {
            (ScalarFamily::Bool, SqlValue::Boolean(b)) => Some(Ok(Value::Bool(*b))),
            (ScalarFamily::Interval, _) => Some(
                quoted_string(sql)
                    .ok_or_else(|| err_shape(sql, target))
                    .and_then(|s| parse_interval_literal(s, sql).map(Value::Interval)),
            ),
            (ScalarFamily::Json, _) => Some(Err(CompileError::TypeError(
                "PostgreSQL json has no equality operator".to_string(),
            ))),
            (
                ScalarFamily::Uuid
                | ScalarFamily::Date
                | ScalarFamily::Time
                | ScalarFamily::Timestamp
                | ScalarFamily::TimestampTz,
                _,
            ) => Some(
                quoted_string(sql)
                    .ok_or_else(|| err_shape(sql, target))
                    .and_then(|text| postgres_quoted_literal::<V>(text, family, beside, sql)),
            ),
            (
                ScalarFamily::Int
                | ScalarFamily::Float
                | ScalarFamily::Decimal
                | ScalarFamily::Bytes,
                _,
            ) => quoted_string(sql)
                .map(|text| postgres_quoted_literal::<V>(text, family, beside, sql)),
            (ScalarFamily::Jsonb, _) => Some(
                quoted_string(sql)
                    .ok_or_else(|| err_shape(sql, target))
                    .and_then(|s| {
                        // The only path a `jsonb` value enters other than a row, so the refusal
                        // of the targeted major lives here.
                        postgres_jsonb_canonical::encode::<V>(&parse_json(s, sql)?)
                            .map_err(|error| super::parse_helpers::err_parse(sql, family, error))?;
                        PgJsonb::parse(s)
                            .map(Value::Jsonb)
                            .map_err(|error| super::parse_helpers::err_parse(sql, family, error))
                    }),
            ),
            _ => None,
        })
    }

    const FOLDS_CONSTANTS: bool = true;

    fn typed_constant<DB: sql_traits::prelude::DatabaseLike>(
        constant: &sqlparser::ast::Expr,
        database: &DB,
    ) -> Result<super::TypedConstant<Self>, CompileError> {
        super::typed_constant::postgres::<V, DB>(constant, database)
    }

    fn constant_elements<DB: sql_traits::prelude::DatabaseLike>(
        constant: &sqlparser::ast::Expr,
        database: &DB,
    ) -> Result<super::ConstantElements<Self>, CompileError> {
        super::typed_constant::postgres_elements::<V, DB>(constant, database)
    }

    fn folds_constant<DB: sql_traits::prelude::DatabaseLike>(
        constant: &sqlparser::ast::Expr,
        database: &DB,
    ) -> bool {
        super::typed_constant::folds(constant, database)
    }
}

/// A quoted literal as PostgreSQL's input function for `family` reads it, at
/// the width of the expression beside it.
///
/// Beside no declared width, an integer is served only where `smallint`
/// reads it and a float only where float4 reads the same value, the values
/// every width agrees on.
///
/// # Errors
///
/// [`CompileError::TypeError`] for a text the input function refuses, and
/// [`NotServed::LiteralNotReproducible`] for one read by a session setting or
/// the current time, or into a value the VM does not hold.
fn postgres_quoted_literal<V: postgres_jsonb_canonical::PgVersion + 'static>(
    text: &str,
    family: ScalarFamily,
    beside: crate::bytecode::ResultWidth,
    sql: &SqlValue,
) -> Result<Value<Postgres<V>>, CompileError> {
    let not_served = || {
        CompileError::NotServedInProcess(NotServed::LiteralNotReproducible {
            literal: text.to_string(),
            kind: family,
        })
    };
    let at_width = match (family, beside) {
        (ScalarFamily::Int, Some(NumericWidth::Int(width))) => Some(DeclaredType::Int(width)),
        (ScalarFamily::Float, Some(NumericWidth::Float(width))) => Some(DeclaredType::Float(width)),
        _ => None,
    };
    let declared = at_width.unwrap_or_else(|| {
        declared_type_of(
            family,
            IntWidth::SixtyFour,
            FloatWidth::Double,
            TextWidth::Varying,
        )
    });
    let every_width_agrees = |value: &Value<Postgres<V>>| match (declared, value) {
        (DeclaredType::Int(IntWidth::SixtyFour), Value::Int(integer)) => {
            IntWidth::Sixteen.holds(*integer)
        }
        (DeclaredType::Float(FloatWidth::Double), Value::Float(float)) => {
            float.is_nan() || at_float4(*float).to_bits() == float.to_bits()
        }
        _ => true,
    };
    match cell_value::<V>(text, declared) {
        Ok(value) if at_width.is_none() && !every_width_agrees(&value) => Err(not_served()),
        Ok(value) => Ok(value),
        Err(CellValueError::Unmodelled(_)) => Err(not_served()),
        Err(CellValueError::Refused(sqlstate)) => Err(super::parse_helpers::err_parse(
            sql,
            family,
            format_args!("PostgreSQL raises {sqlstate}"),
        )),
    }
}

impl<C: crate::backend::MySqlTableNameCase> SqlLiteralParse for MySql<C> {
    fn parse_literal(
        sql: &SqlValue,
        target: ValueKindOf<Self>,
    ) -> Result<Value<Self>, CompileError> {
        parse_standard_literal(sql, target, |family| match (family, sql) {
            (ScalarFamily::Bool, SqlValue::Boolean(b)) => Some(Ok(Value::Bool(*b))),
            // MySQL has no UUID type, so the validated text is the value.
            (ScalarFamily::Uuid, _) => Some(
                quoted_string(sql)
                    .ok_or_else(|| err_shape(sql, target))
                    .and_then(|s| parse_uuid_as_string(s, sql).map(Value::Uuid)),
            ),
            (ScalarFamily::Json | ScalarFamily::Jsonb, _) => Some(
                quoted_string(sql)
                    .ok_or_else(|| err_shape(sql, target))
                    .and_then(|s| parse_json(s, sql))
                    .map(|value| {
                        if matches!(family, ScalarFamily::Json) {
                            Value::Json(value)
                        } else {
                            Value::Jsonb(value)
                        }
                    }),
            ),
            _ => chrono_datetime_literal(sql, target, family),
        })
    }
}

impl SqlLiteralParse for SQLite {
    fn parse_literal(
        sql: &SqlValue,
        target: ValueKindOf<Self>,
    ) -> Result<Value<Self>, CompileError> {
        parse_standard_literal(sql, target, |family| match (family, sql) {
            // SQLite has no BOOL, so a boolean column holds 0 or 1.
            (ScalarFamily::Bool, SqlValue::Boolean(b)) => Some(Ok(Value::Bool(i64::from(*b)))),
            // SQLite has no UUID type, so the validated text is the value.
            (ScalarFamily::Uuid, _) => Some(
                quoted_string(sql)
                    .ok_or_else(|| err_shape(sql, target))
                    .and_then(|s| parse_uuid_as_string(s, sql).map(Value::Uuid)),
            ),
            (ScalarFamily::Json | ScalarFamily::Jsonb, _) => Some(
                quoted_string(sql)
                    .ok_or_else(|| err_shape(sql, target))
                    .and_then(|s| parse_json(s, sql).map(|_| SqliteJson::text(s.to_string())))
                    .map(|value| {
                        if matches!(family, ScalarFamily::Json) {
                            Value::Json(value)
                        } else {
                            Value::Jsonb(value)
                        }
                    }),
            ),
            _ => chrono_datetime_literal(sql, target, family),
        })
    }
}
