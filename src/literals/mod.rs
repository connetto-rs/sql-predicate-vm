//! SQL literal parsing: sqlparser AST -> typed [`Value`].
//!
//! [`SqlLiteralParse`] reads a literal at the carrier the compiled program
//! loads columns at, kept apart from `Backend` so paths that only read rows
//! need no sqlparser bound.

mod backend_impls;
mod column_ref;
mod parse_helpers;
pub mod typed_constant;

use crate::backend::{Backend, CustomScalars, Value, ValueKind, ValueKindOf};
use crate::CompileError;
use parse_helpers::err_shape;
use pg_diesel::PgDieselDatabase;
use sqlparser::ast::Value as SqlValue;
use std::format;
use std::vec::Vec;

pub use column_ref::resolve_column_ref;
pub(crate) use column_ref::{coalesce_arguments, value_column};

/// A typed constant's kind beside its value, as
/// [`SqlLiteralParse::typed_constant`] folds it.
pub type TypedConstant<B> = (ValueKindOf<B>, Value<B>);

/// The kind of an array constant's elements beside its elements, `None` for
/// a `NULL` array, as [`SqlLiteralParse::constant_elements`] folds it.
pub type ConstantElements<B> = (ValueKindOf<B>, Option<Vec<Value<B>>>);

/// Backend-aware parsing of sqlparser AST literals into typed [`Value`]s.
///
/// Implemented per shipped [`Backend`]. The compiler bounds its entry
/// points on `B: Backend + SqlLiteralParse` so the parser can turn any
/// sqlparser literal into a `Value<B>` targeting a known
/// [`ValueKind`].
///
/// # Contract
///
/// * `sqlparser::ast::Value::Null` maps to [`Value::Null`] regardless of
///   `target`.
/// * When the sqlparser value's shape does not fit `target` (e.g.
///   `Boolean(true)` targeting [`crate::backend::ScalarFamily::Timestamp`]) the result is
///   [`CompileError::TypeError`] naming the mismatch.
/// * When the shape fits but the payload cannot be parsed
///   (e.g. `SingleQuotedString("not-a-uuid")` targeting
///   [`crate::backend::ScalarFamily::Uuid`]) the result is [`CompileError::TypeError`]
///   with a message naming the underlying parse failure.
pub trait SqlLiteralParse: Backend + Sized {
    /// Whether this engine's typed constants are folded at compile time, as
    /// [`typed_constant::is_typed_constant`] recognises them.
    const FOLDS_CONSTANTS: bool = false;

    /// Coerce a sqlparser AST literal into a [`Value`] typed to `Self`,
    /// targeting scalar kind `target`.
    ///
    /// # Errors
    ///
    /// Returns [`CompileError::TypeError`] for shape / payload
    /// mismatches. Returns [`CompileError::UnsupportedSql`] for
    /// sqlparser variants outside the supported subset (currently
    /// `Placeholder`, `Interval`, `Time`, `Date`, `Boolean` in a
    /// non-boolean context, etc.). Returns
    /// [`CompileError::NotServedInProcess`] for a literal the engine reads by
    /// a session setting or the current time.
    fn parse_literal(
        sql: &SqlValue,
        target: ValueKindOf<Self>,
    ) -> Result<Value<Self>, CompileError>;

    /// [`SqlLiteralParse::parse_literal`] for a literal beside an expression
    /// of width `beside`, which an engine typing a quoted literal as its
    /// neighbour reads it at.
    ///
    /// Defaulted to ignore the width.
    ///
    /// # Errors
    ///
    /// As [`SqlLiteralParse::parse_literal`].
    fn parse_literal_beside(
        sql: &SqlValue,
        target: ValueKindOf<Self>,
        beside: crate::bytecode::ResultWidth,
    ) -> Result<Value<Self>, CompileError> {
        let _ = beside;
        Self::parse_literal(sql, target)
    }

    /// The kind and value of `constant`, a typed constant as
    /// [`typed_constant::is_typed_constant`] recognises it, folded as this
    /// engine folds it over the catalog of `database`.
    ///
    /// # Errors
    ///
    /// [`CompileError::ConstantRaises`] with the SQLSTATE the engine raises
    /// folding it, and [`CompileError::UnsupportedSql`] for a constant this
    /// backend does not fold, which by default is every one.
    fn typed_constant(
        constant: &sqlparser::ast::Expr,
        database: &PgDieselDatabase,
    ) -> Result<TypedConstant<Self>, CompileError> {
        let _ = database;
        Err(CompileError::UnsupportedSql(format!(
            "the typed constant {constant} is folded on PostgreSQL only"
        )))
    }

    /// The kind of the elements of `constant`, a typed constant of an array
    /// type, beside its elements in the order the engine compares them,
    /// `None` for a `NULL` array.
    ///
    /// # Errors
    ///
    /// As [`SqlLiteralParse::typed_constant`].
    fn constant_elements(
        constant: &sqlparser::ast::Expr,
        database: &PgDieselDatabase,
    ) -> Result<ConstantElements<Self>, CompileError> {
        let _ = database;
        Err(CompileError::UnsupportedSql(format!(
            "the typed constant {constant} is folded on PostgreSQL only"
        )))
    }

    /// Whether `constant`, an expression reading no column, folds to one
    /// value, to `NULL` or to an error, which makes it a constant rather
    /// than a reading of the session.
    fn folds_constant(constant: &sqlparser::ast::Expr, database: &PgDieselDatabase) -> bool {
        let _ = (constant, database);
        false
    }

    /// Refuses `condition`, read against the table `table_id` of `database`,
    /// when this engine raises an error parsing it whatever the rows.
    ///
    /// # Errors
    ///
    /// [`CompileError::RefusedByEngine`] naming the error.
    fn refuse_while_parsing(
        condition: &sqlparser::ast::Expr,
        table_id: crate::TableId,
        database: &PgDieselDatabase,
    ) -> Result<(), CompileError>;
}

/// Parse a literal targeting a custom type: read it at the type's carrier
/// shape, then hand that to the type's own conversion.
///
/// The same conversion a change event's cell goes through, so a filter's
/// value and a row's value cannot disagree about what a spelling means. A
/// spelling the conversion declines is a registration error naming the
/// literal, never a silently ignored filter.
pub fn parse_custom_literal<B: SqlLiteralParse>(
    sql: &SqlValue,
    custom: <B::Custom as CustomScalars>::Kind,
) -> Result<Value<B>, CompileError> {
    let carrier = <B::Custom as CustomScalars>::carrier(custom);
    let raw = B::parse_literal(sql, carrier.into())?;
    let view = raw
        .as_carried()
        .ok_or_else(|| err_shape(sql, ValueKind::<()>::from(carrier)))?;
    <B::Custom as CustomScalars>::convert(custom, view)
        .map(Value::Custom)
        .ok_or_else(|| {
            CompileError::TypeError(format!(
                "the custom type {custom:?} refused SQL literal {sql:?}"
            ))
        })
}

/// Read PostgreSQL's typed literal `interval '…' [fields] [(precision)]`,
/// which reads its text under the fields it names, so `interval '90' minute`
/// is an hour and a half.
///
/// # Errors
///
/// [`CompileError::TypeError`] for text PostgreSQL refuses, for a field
/// list its grammar has no production for, or for a value that is not a
/// quoted string.
pub fn interval_literal(
    interval: &sqlparser::ast::Interval,
) -> Result<crate::backend::Interval, CompileError> {
    use sql_values::postgres::{IntervalFields, IntervalTypmod};
    use sqlparser::ast::DateTimeField as Field;

    let refused = || CompileError::TypeError(format!("cannot read {interval} as an interval"));
    let sqlparser::ast::Expr::Value(value) = interval.value.as_ref() else {
        return Err(refused());
    };
    let text = parse_helpers::quoted_string(&value.value).ok_or_else(refused)?;
    let fields = match (&interval.leading_field, &interval.last_field) {
        (None, None) => None,
        (Some(Field::Year), None) => Some(IntervalFields::Year),
        (Some(Field::Month), None) => Some(IntervalFields::Month),
        (Some(Field::Day), None) => Some(IntervalFields::Day),
        (Some(Field::Hour), None) => Some(IntervalFields::Hour),
        (Some(Field::Minute), None) => Some(IntervalFields::Minute),
        (Some(Field::Second), None) => Some(IntervalFields::Second),
        (Some(Field::Year), Some(Field::Month)) => Some(IntervalFields::YearToMonth),
        (Some(Field::Day), Some(Field::Hour)) => Some(IntervalFields::DayToHour),
        (Some(Field::Day), Some(Field::Minute)) => Some(IntervalFields::DayToMinute),
        (Some(Field::Day), Some(Field::Second)) => Some(IntervalFields::DayToSecond),
        (Some(Field::Hour), Some(Field::Minute)) => Some(IntervalFields::HourToMinute),
        (Some(Field::Hour), Some(Field::Second)) => Some(IntervalFields::HourToSecond),
        (Some(Field::Minute), Some(Field::Second)) => Some(IntervalFields::MinuteToSecond),
        _ => return Err(refused()),
    };
    // `SECOND(p)` alone carries its precision as the leading one.
    let precision = match (fields, interval.leading_precision) {
        (Some(IntervalFields::Second), Some(precision))
            if interval.fractional_seconds_precision.is_none() =>
        {
            Some(precision)
        }
        (_, None) => interval.fractional_seconds_precision,
        (_, Some(_)) => return Err(refused()),
    };
    // PostgreSQL's grammar takes a precision only after `SECOND`.
    if precision.is_some()
        && !matches!(
            fields,
            None | Some(
                IntervalFields::Second
                    | IntervalFields::DayToSecond
                    | IntervalFields::HourToSecond
                    | IntervalFields::MinuteToSecond
            )
        )
    {
        return Err(refused());
    }
    // PostgreSQL clamps a precision above six, so any wider one reads as six.
    let precision = precision.map(|precision| u8::try_from(precision).unwrap_or(u8::MAX));
    let typmod = IntervalTypmod::new(fields, precision).ok_or_else(refused)?;
    sql_values::postgres::parse_interval_typmod(text, typmod)
        .map(crate::backend::Interval::from)
        .map_err(|_| refused())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::SqlLiteralParse;
    use crate::backend::{Pg18, Postgres, ScalarFamily, Value};
    use crate::CompileError;
    use sqlparser::ast::Value as SqlValue;
    use std::string::{String, ToString};

    #[test]
    fn postgres_uuid_from_quoted() {
        let sql = SqlValue::SingleQuotedString("550e8400-e29b-41d4-a716-446655440000".to_string());
        let v = Postgres::<Pg18>::parse_literal(&sql, ScalarFamily::Uuid.into()).unwrap();
        assert!(matches!(v, Value::Uuid(_)));
    }

    #[test]
    fn postgres_json_equality_is_refused() {
        let sql = SqlValue::SingleQuotedString("{\"k\":1}".to_string());
        assert!(matches!(
            Postgres::<Pg18>::parse_literal(&sql, ScalarFamily::Json.into()),
            Err(CompileError::TypeError(_))
        ));
    }

    #[test]
    fn postgres_type_mismatch_returns_type_error() {
        let sql = SqlValue::Boolean(true);
        let err = Postgres::<Pg18>::parse_literal(&sql, ScalarFamily::Int.into()).unwrap_err();
        assert!(matches!(err, CompileError::TypeError(_)));
    }

    /// `X'00'` is a bit string constant, which PostgreSQL has no cast from to
    /// `bytea`.
    #[test]
    fn a_bit_string_constant_is_no_bytea_literal() {
        let sql = SqlValue::HexStringLiteral("00".to_string());
        assert!(matches!(
            Postgres::<Pg18>::parse_literal(&sql, ScalarFamily::Bytes.into()),
            Err(CompileError::TypeError(_))
        ));
    }

    #[test]
    fn postgres_uuid_invalid_string_errors() {
        let sql = SqlValue::SingleQuotedString("not-a-uuid".to_string());
        let err = Postgres::<Pg18>::parse_literal(&sql, ScalarFamily::Uuid.into()).unwrap_err();
        assert!(matches!(err, CompileError::TypeError(_)));
    }

    /// Measured on PostgreSQL 18: `iv = 1`, `u = 1`, `dt = 1` and `j = 1`
    /// each raise `operator does not exist`.
    #[test]
    fn an_unquoted_literal_beside_a_postgres_quoted_type_is_a_type_error() {
        let number = SqlValue::Number("1".to_string(), false);
        for family in [
            ScalarFamily::Interval,
            ScalarFamily::Uuid,
            ScalarFamily::Date,
            ScalarFamily::Jsonb,
        ] {
            assert!(
                matches!(
                    Postgres::<Pg18>::parse_literal(&number, family.into()),
                    Err(CompileError::TypeError(_))
                ),
                "{family:?}"
            );
        }
    }

    /// Measured on PostgreSQL 18: `j = '"\u0000"'` raises 22P05, although the
    /// text is JSON.
    #[test]
    fn a_jsonb_literal_postgresql_refuses_is_a_type_error() {
        let zero = SqlValue::SingleQuotedString("\"\\u0000\"".to_string());
        assert!(matches!(
            Postgres::<Pg18>::parse_literal(&zero, ScalarFamily::Jsonb.into()),
            Err(CompileError::TypeError(_))
        ));
    }

    /// Measured on PostgreSQL 18: `sm = '70000'` raises `smallint out of
    /// range`, while the same text beside an `integer` is read.
    #[test]
    fn quoted_integer_reads_at_the_width_beside_it() {
        use crate::backend::{IntWidth, NumericWidth};

        let text = SqlValue::SingleQuotedString("70000".to_string());
        let beside = |width: Option<IntWidth>| {
            Postgres::<Pg18>::parse_literal_beside(
                &text,
                ScalarFamily::Int.into(),
                width.map(NumericWidth::Int),
            )
        };
        assert!(matches!(
            beside(Some(IntWidth::Sixteen)),
            Err(CompileError::TypeError(_))
        ));
        assert_eq!(beside(Some(IntWidth::ThirtyTwo)), Ok(Value::Int(70_000)));
        assert!(matches!(
            beside(None),
            Err(CompileError::NotServedInProcess(_))
        ));
    }

    /// Measured on PostgreSQL 18: `timestamptz` text without an offset is
    /// read in the session's `TimeZone`, and `timestamp` text drops an offset.
    #[test]
    fn temporal_literal_offsets_read_as_postgresql_reads_them() {
        let no_offset = SqlValue::SingleQuotedString("2026-01-01 00:00:00".to_string());
        assert!(matches!(
            Postgres::<Pg18>::parse_literal(&no_offset, ScalarFamily::TimestampTz.into()),
            Err(CompileError::NotServedInProcess(_))
        ));
        let with_offset = SqlValue::SingleQuotedString("2026-01-01 00:00:00+05".to_string());
        assert_eq!(
            Postgres::<Pg18>::parse_literal(&with_offset, ScalarFamily::Timestamp.into()),
            Ok(Value::Timestamp(
                sql_values::postgres::parse_timestamp("2026-01-01 00:00:00").expect("a timestamp")
            ))
        );
    }

    fn typed_interval(sql: &str) -> Result<std::string::String, CompileError> {
        use std::string::ToString;
        let dialect = sqlparser::dialect::PostgreSqlDialect {};
        let expr = sqlparser::parser::Parser::new(&dialect)
            .try_with_sql(sql)
            .unwrap()
            .parse_expr()
            .unwrap();
        let interval = match expr {
            sqlparser::ast::Expr::Interval(interval) => interval,
            other => {
                return Err(CompileError::TypeError(format!(
                    "{sql} is not an interval literal, it reads as {other}"
                )))
            }
        };
        super::interval_literal(&interval).map(|value| value.to_string())
    }

    /// Each field list PostgreSQL's grammar has reads its text as
    /// `interval_in` does under that typmod, as PostgreSQL 16 answers it.
    #[test]
    fn a_typed_interval_reads_under_the_fields_it_names() {
        for (sql, printed) in [
            ("interval '1 day 02:03:04.5'", "1 day 02:03:04.5"),
            ("interval '3' year", "3 years"),
            ("interval '1-2' year", "1 year"),
            ("interval '14' month", "1 year 2 mons"),
            ("interval '3' day", "3 days"),
            ("interval '90' hour", "90:00:00"),
            ("interval '90' minute", "01:30:00"),
            ("interval '1.5' second", "00:00:01.5"),
            ("interval '1.2345' second(2)", "00:00:01.23"),
            ("interval '1-2' year to month", "1 year 2 mons"),
            ("interval '1 2' day to hour", "1 day 02:00:00"),
            ("interval '1 2:03' day to minute", "1 day 02:03:00"),
            ("interval '1 2:03:04.5' day to second(0)", "1 day 02:03:05"),
            ("interval '2:03:04' hour to minute", "02:03:00"),
            ("interval '2:03:04.5' hour to second", "02:03:04.5"),
            ("interval '3:04.5' minute to second(0)", "00:03:05"),
        ] {
            assert_eq!(typed_interval(sql).unwrap(), printed, "{sql}");
        }
    }

    /// What PostgreSQL's grammar or `interval_in` refuses is refused,
    /// including a value that is not a literal at all and an expression
    /// that is not an interval, and what it reads is read rather than
    /// refused with it.
    #[test]
    fn a_typed_interval_postgres_refuses_is_refused() {
        for (sql, refused) in [
            ("interval '1' hour(2)", true),
            ("interval '1 fortnight'", true),
            ("interval 5 hour", true),
            ("interval x hour", true),
            ("interval '1' year to day", true),
            ("1 + 1", true),
            ("interval '1 day 02:03:04.5'", false),
        ] {
            assert_eq!(
                matches!(typed_interval(sql), Err(CompileError::TypeError(_))),
                refused,
                "{sql}"
            );
        }
    }

    /// A fractional precision on a field list that does not end in `SECOND`
    /// is refused, whatever shape the parser hands over.
    #[test]
    fn a_precision_without_seconds_is_refused() {
        let interval = |field| sqlparser::ast::Interval {
            value: std::boxed::Box::new(sqlparser::ast::Expr::value(SqlValue::SingleQuotedString(
                "1".into(),
            ))),
            leading_field: Some(field),
            leading_precision: None,
            last_field: None,
            fractional_seconds_precision: Some(3),
        };
        for (field, refused) in [
            (sqlparser::ast::DateTimeField::Day, true),
            (sqlparser::ast::DateTimeField::Second, false),
        ] {
            assert_eq!(
                matches!(
                    super::interval_literal(&interval(field.clone())),
                    Err(CompileError::TypeError(_))
                ),
                refused,
                "{field:?}"
            );
        }
    }

    /// A hand-built number token the parsers reject is a type error, whatever the target.
    #[test]
    fn a_malformed_number_token_is_a_type_error() {
        let sql = SqlValue::Number("1.2.3".to_string(), false);
        let type_error = core::mem::discriminant(&CompileError::TypeError(String::default()));
        for family in [
            ScalarFamily::Int,
            ScalarFamily::Float,
            ScalarFamily::Decimal,
        ] {
            let refused = Postgres::<Pg18>::parse_literal(&sql, family.into())
                .map_err(|error| core::mem::discriminant(&error));
            assert_eq!(refused, Err(type_error), "{family:?}");
        }
    }
}
