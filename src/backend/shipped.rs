//! The PostgreSQL backend.

use super::scalar_value::{
    encode_postgres_component, postgres_reproduces, single_column_rule, widen_i64_to_f64,
};
use super::{
    Backend, ColumnComparisonOf, GroupKeyEncoder, NoCustomScalars, NumericWidening, ScalarFamily,
    TextRule, Value,
};
use crate::vm::refusal::{ArithmeticOp, EvaluationRefusal};
use sql_values::postgres::{
    PgDate, PgFloat8, PgJsonb, PgNumeric, PgTime, PgTimestamp, PgTimestampTz, PgUuid,
};

/// How PostgreSQL reads trailing spaces for one text comparison.
///
/// Measured on 16.11, with a `char(5)` column holding `ab` (so stored as
/// `ab   `) and a `varchar`/`text` column holding `ab   `:
///
/// | left   | right             | answer for `=`               |
/// |--------|-------------------|------------------------------|
/// | `char` | `char`            | trailing spaces ignored      |
/// | `char` | literal           | trailing spaces ignored      |
/// | `char` | `varchar`         | trailing spaces ignored      |
/// | `char` | `text`            | `char` side stripped, then exact |
/// | other  | other             | exact                        |
///
/// The `text` row is not an inconsistency: converting `char` to `text`
/// strips the padding, and `text` comparison is then exact. So a `char`
/// against `text` answers `false` for `ab` versus `ab   `, while the same
/// pair as `char` against `varchar` answers `true`.
fn postgres_trailing_spaces<V: postgres_jsonb_canonical::PgVersion + 'static>(
    comparison: &super::scalar_value::ComparisonContext<'_, Postgres<V>>,
) -> super::TrailingSpaces {
    use super::TrailingSpaces;

    let declares_char = |side: Option<&ColumnComparisonOf<Postgres<V>>>| {
        side.is_some_and(ColumnComparisonOf::<Postgres<V>>::declares_char_type)
    };
    // `text` is the one partner that keeps its own trailing spaces while
    // stripping the `char` side. A literal carries no facts and resolves
    // to the `char` side's type, so it is not this case.
    let declares_text = |side: Option<&ColumnComparisonOf<Postgres<V>>>| {
        side.is_some_and(|facts| facts.declared_type.trim().eq_ignore_ascii_case("text"))
    };

    match (
        declares_char(comparison.left),
        declares_char(comparison.right),
    ) {
        (true, true) => TrailingSpaces::BothIgnored,
        (true, false) if declares_text(comparison.right) => TrailingSpaces::LeftStripped,
        (false, true) if declares_text(comparison.left) => TrailingSpaces::RightStripped,
        (true, false) | (false, true) => TrailingSpaces::BothIgnored,
        (false, false) => TrailingSpaces::BothSignificant,
    }
}

/// `left operation right` in `f64`, held at `width`.
///
/// One `f64` operation rounded to float4 is the float4 operation, since
/// `f64` carries more than twice float4's precision.
fn float_result(
    operation: ArithmeticOp,
    left: f64,
    right: f64,
    width: Option<super::scalar_value::FloatWidth>,
) -> f64 {
    let result = match operation {
        ArithmeticOp::Add => left + right,
        ArithmeticOp::Subtract => left - right,
        ArithmeticOp::Multiply => left * right,
        ArithmeticOp::Divide => left / right,
        ArithmeticOp::Negate => -left,
        ArithmeticOp::Modulo => left % right,
    };
    if width == Some(super::scalar_value::FloatWidth::Single) {
        super::scalar_value::at_float4(result)
    } else {
        result
    }
}

/// A double result where either operand is a float, the width of an engine
/// that narrows no arithmetic.
fn double_where_float(
    left: Option<super::scalar_value::NumericWidth>,
    right: Option<super::scalar_value::NumericWidth>,
) -> Option<super::scalar_value::NumericWidth> {
    use super::scalar_value::{FloatWidth, NumericWidth};

    [left, right]
        .into_iter()
        .any(|width| matches!(width, Some(NumericWidth::Float(_))))
        .then_some(NumericWidth::Float(FloatWidth::Double))
}

/// Postgres backend marker, parameterised by the server major it targets.
///
/// The default covers the newest supported server. Name another, as `Postgres<Pg14>`, to
/// hold `jsonb` to what an older major accepts. Only acceptance changes, never the bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Postgres<V = postgres_jsonb_canonical::Pg18>(core::marker::PhantomData<V>);

impl<V: postgres_jsonb_canonical::PgVersion + 'static> Backend for Postgres<V> {
    fn hold_float_at_single(value: f64) -> f64 {
        super::scalar_value::at_float4(value)
    }

    /// Measured on 18.7, as `float8_mul` and its siblings check: an
    /// infinite result from finite operands raises, as does a zero product
    /// or quotient of nonzero operands, while `'Infinity' - 'Infinity'` is
    /// `NaN`.
    fn float_arithmetic(
        operation: ArithmeticOp,
        left: f64,
        right: f64,
        width: Option<super::scalar_value::FloatWidth>,
    ) -> Result<Value<Self>, EvaluationRefusal> {
        let result = float_result(operation, left, right, width);
        let overflow = result.is_infinite()
            && left.is_finite()
            && (operation == ArithmeticOp::Divide || right.is_finite());
        let underflow = result == 0.0
            && left != 0.0
            && match operation {
                ArithmeticOp::Multiply => right != 0.0,
                ArithmeticOp::Divide => right.is_finite(),
                ArithmeticOp::Add
                | ArithmeticOp::Subtract
                | ArithmeticOp::Negate
                | ArithmeticOp::Modulo => false,
            };
        if overflow || underflow {
            Err(EvaluationRefusal::FloatOutOfRange { operation })
        } else {
            Ok(Value::Float(result))
        }
    }

    /// Measured on 16.11: two float4 operands keep a float4 result, while
    /// any other pair with a float promotes. `real * 3` has no operator, so
    /// an integer operand lands in the promoting arm. Measured on 18: two
    /// integers compute at the wider one's width, `smallint + integer`
    /// raising past 2147483647.
    fn arithmetic_width(
        left: Option<super::scalar_value::NumericWidth>,
        right: Option<super::scalar_value::NumericWidth>,
    ) -> Option<super::scalar_value::NumericWidth> {
        use super::scalar_value::{FloatWidth, NumericWidth};

        match (left, right) {
            (Some(NumericWidth::Int(left)), Some(NumericWidth::Int(right))) => {
                Some(NumericWidth::Int(left.max(right)))
            }
            (
                Some(NumericWidth::Float(FloatWidth::Single)),
                Some(NumericWidth::Float(FloatWidth::Single)),
            ) => Some(NumericWidth::Float(FloatWidth::Single)),
            _ => double_where_float(left, right),
        }
    }

    /// Measured: `real` and `float4` are float4, `double precision` and
    /// `float8` are float8.
    fn refine_declared_type(
        family: super::scalar_value::ScalarFamily,
        declared_type: &str,
    ) -> super::scalar_value::DeclaredType {
        let declared = declared_type.trim();
        let float = if ["real", "float4"]
            .iter()
            .any(|name| declared.eq_ignore_ascii_case(name))
        {
            super::scalar_value::FloatWidth::Single
        } else {
            super::scalar_value::FloatWidth::Double
        };
        super::scalar_value::declared_type_of(
            family,
            super::scalar_value::declared_int_width(declared),
            float,
            super::scalar_value::declares_fixed_width_text(declared),
        )
    }

    /// Measured: `sum(smallint)` and `sum(int)` are `bigint`, `sum(bigint)`
    /// and `sum(numeric)` are `numeric`, and `sum(double precision)` is a
    /// double. `numeric` stops at 131072 integer digits.
    fn sum_rule(column: super::scalar_value::DeclaredType) -> super::scalar_value::SumRule {
        use super::scalar_value::{DeclaredType, IntWidth, SumRule};

        match column {
            DeclaredType::Int(IntWidth::Sixteen | IntWidth::ThirtyTwo) => SumRule::Integer,
            DeclaredType::Int(IntWidth::SixtyFour) | DeclaredType::Decimal => SumRule::Decimal {
                integer_digits: Some(131_072),
            },
            // `sum(real)` is a `real` aggregate, so the width the column
            // declares is the width the total accumulates in.
            DeclaredType::Float(super::scalar_value::FloatWidth::Single) => SumRule::Single,
            DeclaredType::Interval => SumRule::Interval,
            _ => SumRule::Double,
        }
    }

    /// `numeric_div`, whose scale the operands decide.
    fn decimal_quotient(
        dividend: PgNumeric,
        divisor: PgNumeric,
    ) -> Result<PgNumeric, super::DecimalQuotientError> {
        dividend.checked_div(&divisor).map_err(|error| match error {
            sql_values::postgres::NumericError::DivisionByZero => {
                super::DecimalQuotientError::DivisionByZero
            }
            _ => super::DecimalQuotientError::OutOfRange,
        })
    }

    type Custom = NoCustomScalars<Self>;

    const LIKE_DEFAULT_ESCAPE: Option<char> = Some('\\');

    /// Measured: one character escapes, and `ESCAPE ''` is no escape.
    fn like_escape_clause(written: &str) -> Result<Option<char>, &'static str> {
        if written.is_empty() {
            return Ok(None);
        }
        one_escape_character(written)
    }

    /// PostgreSQL reads a delimited column name exactly as written, which
    /// is what makes `"Owner"` and `owner` two columns.
    const COLUMN_NAME_CASE: sql_traits::structs::IdentifierCase =
        sql_traits::structs::IdentifierCase::AsWritten;

    /// PostgreSQL folds unquoted written names and preserves quoted names.
    const WRITTEN_TABLE_NAME_CASE: sql_traits::structs::IdentifierCase =
        sql_traits::structs::IdentifierCase::AsWritten;

    /// PostgreSQL reports the schema and relation spellings it stores, which
    /// an unquoted catalog name matches folded and a quoted one as written.
    const WIRE_TABLE_NAME_CASE: sql_traits::structs::IdentifierCase =
        sql_traits::structs::IdentifierCase::AsWritten;

    /// Measured on 16.11. Equality under a deterministic collation is byte
    /// equality, including for the database default, since `CREATE
    /// DATABASE` cannot select a nondeterministic collation. Ordering is
    /// the locale's and byte order does not reproduce it, so only `C` and
    /// `POSIX` are served. A `char(n)` column's padding is then handled on
    /// top, per operation: `=` and `<` ignore it, `LIKE` does not.
    fn text_rule(
        comparison: &super::scalar_value::ComparisonContext<'_, Self>,
        operation: crate::backend::TextOperation,
    ) -> crate::backend::TextResolution {
        use crate::backend::{TextOperation, TextResolution, TextRule};

        if let Some(resolution) =
            super::scalar_value::postgres_enumerated_rule(comparison, operation)
        {
            return resolution;
        }
        // Two columns naming different collations is a statement the
        // server will not run: measured, `c ("C") = p ("POSIX")` answers
        // `ERROR: could not determine which collation to use for string
        // comparison`, while `c = d` against the database default and
        // `c = 'ab'` both answer normally, because those sides yield.
        if super::scalar_value::named_collations_conflict(comparison) {
            return TextResolution::Refused {
                reason: "the operands name different collations, and PostgreSQL answers \
                         `could not determine which collation to use for string comparison`",
            };
        }
        for side in [comparison.left, comparison.right] {
            let Some(facts) = side else { continue };
            if !postgres_reproduces(facts, operation) {
                return TextResolution::NeedsRead;
            }
        }
        let rule = TextRule::EXACT;
        TextResolution::Rule(match operation {
            // `LIKE` reads the stored value, padding included: measured,
            // a `char(5)` holding `ab` does not match the pattern `ab`.
            TextOperation::Pattern => rule,
            // `ILIKE` folds, and `postgres_reproduces` has already
            // refused every collation whose folding is not ASCII-only.
            TextOperation::CaseInsensitivePattern => TextRule {
                case: crate::backend::TextCase::AsciiNoCase,
                ..rule
            },
            TextOperation::Equality | TextOperation::Ordering => {
                rule.with_spaces(postgres_trailing_spaces(comparison))
            }
        })
    }

    fn integer_binary(
        operation: crate::vm::refusal::ArithmeticOp,
        left: i64,
        right: i64,
        width: Option<super::scalar_value::IntWidth>,
    ) -> Result<Value<Self>, crate::vm::refusal::EvaluationRefusal> {
        crate::vm::arithmetic::checked_integer_binary(operation, left, right, width)
    }

    fn integer_negate(
        value: i64,
        width: Option<super::scalar_value::IntWidth>,
    ) -> Result<Value<Self>, crate::vm::refusal::EvaluationRefusal> {
        crate::vm::arithmetic::checked_integer_negate(value, width)
    }

    /// Measured: a float operand puts the comparison at `double precision`
    /// width, and an integer against a decimal is exact.
    fn numeric_widening(left: ScalarFamily, right: ScalarFamily) -> Option<NumericWidening> {
        super::scalar_value::standard_numeric_widening(left, right)
    }

    /// Measured on 18: `-9223372036854775808` is a `bigint`, while
    /// `9223372036854775808` and `- -9223372036854775808` are `numeric`.
    fn numeric_literal_family(text: &str) -> ScalarFamily {
        if sql_values::parse_i64(text).is_some() {
            ScalarFamily::Int
        } else {
            ScalarFamily::Decimal
        }
    }

    /// An integer against a `numeric` is exact, with `NaN` above every
    /// number, and a float operand puts the pair at `double precision`.
    fn compare_cross_kind_numeric(
        left: &Value<Self>,
        right: &Value<Self>,
    ) -> Result<Option<core::cmp::Ordering>, crate::vm::refusal::EvaluationRefusal> {
        let double = |value: &Value<Self>| match value {
            Value::Int(int) => Ok(Some(widen_i64_to_f64(*int))),
            Value::Float(float) => Ok(Some(*float)),
            Value::Decimal(decimal) => PgFloat8::from_numeric(decimal)
                .map(|double| Some(double.value()))
                .map_err(|_| EvaluationRefusal::DecimalOutsideFloatRange),
            _ => Ok(None),
        };
        Ok(match (left, right) {
            (Value::Int(int), Value::Decimal(decimal)) => Some(decimal.cmp_integer(*int).reverse()),
            (Value::Decimal(decimal), Value::Int(int)) => Some(decimal.cmp_integer(*int)),
            (Value::Float(_), Value::Int(_) | Value::Decimal(_))
            | (Value::Int(_) | Value::Decimal(_), Value::Float(_)) => {
                match (double(left)?, double(right)?) {
                    (Some(left), Some(right)) => Some(super::float_order(left, right)),
                    _ => None,
                }
            }
            _ => None,
        })
    }

    fn int_as_float(value: &i64) -> Option<f64> {
        Some(super::scalar_value::widen_i64_to_f64(*value))
    }

    /// PostgreSQL's own float rule: NaN equals NaN. IEEE, which is what
    /// `PartialOrd` on `f64` implements, says a NaN equals nothing, so
    /// `WHERE value = value` skipped the row the server returns. A
    /// `numeric` `NaN` already equals itself under [`PgNumeric`]'s own
    /// equality.
    fn scalars_equal(
        comparison: super::scalar_value::ComparisonContext<'_, Self>,
        left: &Value<Self>,
        right: &Value<Self>,
    ) -> Result<bool, crate::vm::refusal::EvaluationRefusal> {
        Ok(match (left, right) {
            (Value::Float(x), Value::Float(y)) if x.is_nan() || y.is_nan() => {
                x.is_nan() && y.is_nan()
            }
            // The rule was resolved at registration, so no collation is
            // consulted here. Its absence means the comparison came from a
            // path that carries no facts, such as extreme maintenance,
            // where byte comparison is the standing behaviour.
            (Value::String(x), Value::String(y)) => {
                comparison.text.unwrap_or(TextRule::EXACT).equal(x, y)
            }
            _ => crate::value_cmp::structural_equality(comparison, left, right)?,
        })
    }

    /// NaN is PostgreSQL's largest float: above every non-NaN value, and
    /// equal to another NaN. IEEE leaves every such pair unordered, which
    /// answered `Tri::Unknown` and dropped the row. Text ordering reads
    /// trailing spaces the same way equality does.
    fn compare_scalars(
        comparison: super::scalar_value::ComparisonContext<'_, Self>,
        left: &Value<Self>,
        right: &Value<Self>,
    ) -> Result<Option<core::cmp::Ordering>, crate::vm::refusal::EvaluationRefusal> {
        Ok(match (left, right) {
            (Value::Float(x), Value::Float(y)) => Some(super::float_order(*x, *y)),
            _ => crate::value_cmp::structural_ordering(comparison, left, right)?,
        })
    }

    fn group_key_encoder(
        columns: std::vec::Vec<ColumnComparisonOf<Self>>,
    ) -> Option<GroupKeyEncoder<Self>> {
        let supported = columns.iter().all(|column| match column.kind.family() {
            Some(
                ScalarFamily::Int
                | ScalarFamily::Bool
                | ScalarFamily::Bytes
                | ScalarFamily::Uuid
                | ScalarFamily::Timestamp
                | ScalarFamily::TimestampTz
                | ScalarFamily::Date
                | ScalarFamily::Time
                | ScalarFamily::Float
                | ScalarFamily::Jsonb,
            ) => true,
            Some(ScalarFamily::String) => single_column_rule::<Self>(column).is_some(),
            // PostgreSQL numeric waits on Diesel #5168 for infinity support.
            Some(ScalarFamily::Decimal | ScalarFamily::Json | ScalarFamily::Interval) | None => {
                false
            }
        });
        supported.then(|| GroupKeyEncoder::new(columns, encode_postgres_component))
    }

    fn decode_group_value(
        kind: super::scalar_value::ValueKindOf<Self>,
        value: Value<Self>,
    ) -> Option<Value<Self>> {
        super::scalar_value::decode_widening_group_value(kind, value)
    }
    type Dialect = sqlparser::dialect::PostgreSqlDialect;
    type Bool = bool;
    type Int = i64;
    type Float = f64;
    type String = std::string::String;
    type Bytes = std::vec::Vec<u8>;
    type Uuid = PgUuid;
    type Timestamp = PgTimestamp;
    type TimestampTz = PgTimestampTz;
    type Date = PgDate;
    type Time = PgTime;
    type Decimal = PgNumeric;
    type Json = serde_json::Value;
    type Jsonb = PgJsonb;
    type JsonbVersion = V;
}

/// The one character `written` spells.
fn one_escape_character(written: &str) -> Result<Option<char>, &'static str> {
    let mut characters = written.chars();
    match (characters.next(), characters.next()) {
        (Some(character), None) => Ok(Some(character)),
        _ => Err("an escape clause names exactly one character"),
    }
}
