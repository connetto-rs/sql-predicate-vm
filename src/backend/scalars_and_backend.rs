//! The scalar traits and the [`Backend`] trait.

use super::{ColumnComparisonOf, CustomScalars, GroupKeyEncoder, Value};
use std::borrow::Cow;
use std::string::ToString;

/// Trait bounds every [`Backend`] associated scalar type must satisfy.
///
/// Baseline for the interpreter and dispatch layers: values are cloned into
/// the VM stack (`Clone`), compared for equality (`PartialEq`), formatted in
/// error messages (`Debug`), and serialised alongside their bytecode
/// programs (`Serialize` + `Deserialize`). `Send + Sync + 'static` keep the
/// dispatch surface usable from multi-threaded runtimes.
///
/// Individual scalars add further bounds (arithmetic on `Int` / `Float` /
/// `Decimal`, ordering on comparable scalars, `AsRef<str>` / `AsRef<[u8]>`
/// on string and byte scalars). See [`Backend`]'s associated type list for
/// the exact bounds per scalar.
pub trait ScalarCore:
    Clone
    + core::fmt::Debug
    + PartialEq
    + serde::Serialize
    + for<'de> serde::Deserialize<'de>
    + Send
    + Sync
    + 'static
{
}

impl<T> ScalarCore for T where
    T: Clone
        + core::fmt::Debug
        + PartialEq
        + serde::Serialize
        + for<'de> serde::Deserialize<'de>
        + Send
        + Sync
        + 'static
{
}

/// Extra bounds a scalar must satisfy to key a membership term's lookup table.
///
/// A term groups subscribers by the value a row carries, so the value has to be
/// usable as a map key, which [`ScalarCore`] alone does not give: it bounds
/// equality at `PartialEq`, because `Float` may be `f64` and `NaN` is not equal
/// to itself.
///
/// `Float`, `Json` and `Jsonb` deliberately do not carry this. A membership term
/// comparing such a column is refused at registration, which is what makes the
/// bound honest here rather than asserted.
pub trait ScalarKey: ScalarCore + Eq + core::hash::Hash {}

impl<T> ScalarKey for T where T: ScalarCore + Eq + core::hash::Hash {}

/// Text payload a row can hand to typed record rendering.
pub trait ScalarText: ScalarCore {
    /// Return the canonical payload text.
    fn scalar_text(&self) -> Cow<'_, str>;
}

// A blanket `impl<T: ScalarCore + Display> ScalarText for T` is E0119 against
// the `String` and `DateTime<Utc>` impls, and specialisation is unstable.
impl ScalarText for std::string::String {
    fn scalar_text(&self) -> Cow<'_, str> {
        Cow::Borrowed(self.as_str())
    }
}

impl ScalarText for i64 {
    fn scalar_text(&self) -> Cow<'_, str> {
        Cow::Owned(self.to_string())
    }
}

impl ScalarText for sql_values::postgres::PgUuid {
    fn scalar_text(&self) -> Cow<'_, str> {
        Cow::Owned(self.to_string())
    }
}

impl ScalarText for sql_values::postgres::PgTimestamp {
    fn scalar_text(&self) -> Cow<'_, str> {
        Cow::Owned(self.to_string())
    }
}

impl ScalarText for sql_values::postgres::PgTimestampTz {
    fn scalar_text(&self) -> Cow<'_, str> {
        Cow::Owned(self.to_string())
    }
}

impl ScalarText for sql_values::postgres::PgDate {
    fn scalar_text(&self) -> Cow<'_, str> {
        Cow::Owned(self.to_string())
    }
}

impl ScalarText for sql_values::postgres::PgTime {
    fn scalar_text(&self) -> Cow<'_, str> {
        Cow::Owned(self.to_string())
    }
}

/// A decimal carrier: exact arithmetic as the engine computes it, `None`
/// where it raises that the result is out of range, and the readings
/// between the carrier, text and [`bigdecimal::BigDecimal`].
pub trait ScalarDecimal: Sized {
    /// `self + other`.
    fn checked_sum(&self, other: &Self) -> Option<Self>;
    /// `self - other`.
    fn checked_difference(&self, other: &Self) -> Option<Self>;
    /// `self * other`.
    fn checked_product(&self, other: &Self) -> Option<Self>;
    /// The decimal `text` spells, or `None` when the engine reads no
    /// decimal there.
    fn parse_decimal(text: &str) -> Option<Self>;
    /// The value as a `BigDecimal`, or `None` for one a `BigDecimal` does
    /// not hold, such as `NaN` or an infinity.
    fn to_big_decimal(&self) -> Option<Cow<'_, bigdecimal::BigDecimal>>;
    /// A `BigDecimal` as this carrier, or `None` outside its range.
    fn from_big_decimal(value: bigdecimal::BigDecimal) -> Option<Self>;
}

/// Why an engine gives a decimal quotient no value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecimalQuotientError {
    /// The divisor is zero.
    DivisionByZero,
    /// The quotient leaves the engine's decimal range.
    OutOfRange,
}

/// Out of range where PostgreSQL's `numeric` raises `value overflows numeric
/// format`.
impl ScalarDecimal for sql_values::postgres::PgNumeric {
    fn checked_sum(&self, other: &Self) -> Option<Self> {
        self.checked_add(other).ok()
    }

    fn checked_difference(&self, other: &Self) -> Option<Self> {
        self.checked_sub(other).ok()
    }

    fn checked_product(&self, other: &Self) -> Option<Self> {
        self.checked_mul(other).ok()
    }

    fn parse_decimal(text: &str) -> Option<Self> {
        Self::parse(text).ok()
    }

    fn to_big_decimal(&self) -> Option<Cow<'_, bigdecimal::BigDecimal>> {
        bigdecimal::BigDecimal::try_from(self).ok().map(Cow::Owned)
    }

    fn from_big_decimal(value: bigdecimal::BigDecimal) -> Option<Self> {
        Self::parse(&value.to_string()).ok()
    }
}

impl ScalarText for sql_values::postgres::PgNumeric {
    fn scalar_text(&self) -> Cow<'_, str> {
        Cow::Owned(self.to_string())
    }
}

/// Payload that can answer a SQL boolean guard.
pub trait ScalarTruth: ScalarCore {
    /// Return the SQL truth value.
    fn scalar_truth(&self) -> bool;
}

impl ScalarTruth for bool {
    fn scalar_truth(&self) -> bool {
        *self
    }
}

/// Payload that may expose a parsed JSON document.
pub trait JsonDocument: ScalarCore {
    /// Borrows the parsed document when the stored value has one.
    fn json_document(&self) -> Option<&serde_json::Value>;
}

impl JsonDocument for serde_json::Value {
    fn json_document(&self) -> Option<&serde_json::Value> {
        Some(self)
    }
}

/// PostgreSQL as a program is compiled for it and evaluates its rows.
///
/// [`crate::backend::Postgres`] implements it once per server major. Each
/// associated type is the Rust type a value of that SQL scalar is carried
/// in, and each method is a rule PostgreSQL applies to them.
pub trait Backend: 'static {
    /// Selects a canonical encoder for resolved group columns.
    #[must_use]
    fn group_key_encoder(
        columns: std::vec::Vec<ColumnComparisonOf<Self>>,
    ) -> Option<GroupKeyEncoder<Self>>
    where
        Self: Sized;

    /// Reinterprets a database row field using the planned group-column kind.
    #[must_use]
    fn decode_group_value(
        kind: super::scalar_value::ValueKindOf<Self>,
        value: Value<Self>,
    ) -> Option<Value<Self>>
    where
        Self: Sized;

    /// The `LIKE` escape when no `ESCAPE` clause is written.
    ///
    /// An `ESCAPE` clause replaces it, as [`Backend::like_escape_clause`]
    /// reads the clause.
    const LIKE_DEFAULT_ESCAPE: Option<char>;

    /// The escape a written `ESCAPE 'x'` names, `None` for no escape.
    ///
    /// # Errors
    ///
    /// Why `written` is no escape the language reproduces, which the
    /// refusal routing it to the server names.
    fn like_escape_clause(written: &str) -> Result<Option<char>, &'static str>;

    /// Column-name comparison for a written identifier against the catalog.
    const COLUMN_NAME_CASE: sql_traits::structs::IdentifierCase;

    /// Table-name comparison for SQL identifiers with quote metadata.
    const WRITTEN_TABLE_NAME_CASE: sql_traits::structs::IdentifierCase;

    /// Table-name comparison for identifier values the server reports.
    const WIRE_TABLE_NAME_CASE: sql_traits::structs::IdentifierCase;

    /// The width an arithmetic result is computed at, given each operand's
    /// width, or `None` for no declared width.
    #[must_use]
    fn arithmetic_width(
        left: Option<super::scalar_value::NumericWidth>,
        right: Option<super::scalar_value::NumericWidth>,
    ) -> Option<super::scalar_value::NumericWidth>
    where
        Self: Sized;

    /// One float value put on the float4 grid, for a result held at single
    /// width.
    #[must_use]
    fn hold_float_at_single(value: Self::Float) -> Self::Float
    where
        Self: Sized;

    /// The value one float `operation` answers for `left` and `right`, the
    /// result held at `width`.
    ///
    /// # Errors
    ///
    /// [`EvaluationRefusal::FloatOutOfRange`](crate::vm::refusal::EvaluationRefusal::FloatOutOfRange)
    /// where PostgreSQL raises.
    fn float_arithmetic(
        operation: crate::vm::refusal::ArithmeticOp,
        left: Self::Float,
        right: Self::Float,
        width: Option<super::scalar_value::FloatWidth>,
    ) -> Result<Value<Self>, crate::vm::refusal::EvaluationRefusal>
    where
        Self: Sized;

    /// The exact type a declaration of `family` names.
    #[must_use]
    fn refine_declared_type(
        family: super::scalar_value::ScalarFamily,
        declared_type: &str,
    ) -> super::scalar_value::DeclaredType
    where
        Self: Sized;

    /// How one text comparison is answered: in process, by a database read,
    /// or not at all, per
    /// [`TextResolution`](super::scalar_value::TextResolution).
    ///
    /// Asked per operation because reproducibility does not factor per
    /// column: PostgreSQL's default collation has byte equality and locale
    /// ordering at once. Resolved once per comparison at registration and
    /// carried in the compiled program, so no row consults a collation.
    #[must_use]
    fn text_rule(
        comparison: &super::scalar_value::ComparisonContext<'_, Self>,
        operation: crate::backend::TextOperation,
    ) -> crate::backend::TextResolution
    where
        Self: Sized;

    /// How a numeric pair whose operands are two different scalars is read,
    /// or `None` when it is not compared at all, which classifies the
    /// comparison as a database read.
    ///
    /// The compiler asks this at registration to decide whether to serve
    /// the comparison, and the comparator asks it to answer one, so the
    /// two cannot disagree.
    #[must_use]
    fn numeric_widening(
        left: super::scalar_value::ScalarFamily,
        right: super::scalar_value::ScalarFamily,
    ) -> Option<super::scalar_value::NumericWidening>
    where
        Self: Sized;

    /// The numeric family of an untyped SQL number token, spelled with the
    /// leading minus of the unary minus chain over it folded in, as
    /// `-9223372036854775808`.
    #[must_use]
    fn numeric_literal_family(text: &str) -> super::scalar_value::ScalarFamily
    where
        Self: Sized;

    /// How a numeric pair of two different scalars orders under
    /// [`Backend::numeric_widening`], or `None` when there is none.
    ///
    /// # Errors
    ///
    /// [`crate::vm::refusal::EvaluationRefusal`] when PostgreSQL raises
    /// rather than answering, as when an exact operand has no `double
    /// precision` to be cast to.
    fn compare_cross_kind_numeric(
        left: &Value<Self>,
        right: &Value<Self>,
    ) -> Result<Option<core::cmp::Ordering>, crate::vm::refusal::EvaluationRefusal>
    where
        Self: Sized;

    /// An integer operand of arithmetic beside a float, read as a float,
    /// or `None` when there is no such reading.
    fn int_as_float(value: &Self::Int) -> Option<Self::Float>
    where
        Self: Sized;

    /// What `SUM` over a column of this type accumulates in, and answers.
    /// See [`SumRule`](super::scalar_value::SumRule).
    #[must_use]
    fn sum_rule(column: super::scalar_value::DeclaredType) -> super::scalar_value::SumRule;

    /// Two decimals divided at the scale PostgreSQL computes.
    ///
    /// # Errors
    ///
    /// [`DecimalQuotientError`] where PostgreSQL gives the quotient no value.
    fn decimal_quotient(
        dividend: Self::Decimal,
        divisor: Self::Decimal,
    ) -> Result<Self::Decimal, DecimalQuotientError>
    where
        Self: Sized;

    /// Integer `+`, `-` or `*`, raising when the result does not fit
    /// `width`, or the 64-bit integer when `width` is `None`.
    ///
    /// # Errors
    ///
    /// The failure PostgreSQL raises, which the caller reports per
    /// subscription rather than folding into `Value::Null`.
    fn integer_binary(
        operation: crate::vm::refusal::ArithmeticOp,
        left: Self::Int,
        right: Self::Int,
        width: Option<super::scalar_value::IntWidth>,
    ) -> Result<Value<Self>, crate::vm::refusal::EvaluationRefusal>
    where
        Self: Sized;

    /// Integer unary `-`, same contract as [`Backend::integer_binary`].
    ///
    /// # Errors
    ///
    /// The failure PostgreSQL raises.
    fn integer_negate(
        value: Self::Int,
        width: Option<super::scalar_value::IntWidth>,
    ) -> Result<Value<Self>, crate::vm::refusal::EvaluationRefusal>
    where
        Self: Sized;

    /// Whether two scalars are equal, given both operands' catalog facts.
    ///
    /// # Errors
    ///
    /// [`crate::vm::refusal::EvaluationRefusal`] when PostgreSQL raises for
    /// this pair rather than answering it.
    fn scalars_equal(
        comparison: super::scalar_value::ComparisonContext<'_, Self>,
        left: &Value<Self>,
        right: &Value<Self>,
    ) -> Result<bool, crate::vm::refusal::EvaluationRefusal>
    where
        Self: Sized;

    /// How two scalars order, or `None` when the pair has no defined
    /// order, which the caller lifts to `Tri::Unknown`.
    ///
    /// # Errors
    ///
    /// Same as [`Backend::scalars_equal`].
    fn compare_scalars(
        comparison: super::scalar_value::ComparisonContext<'_, Self>,
        left: &Value<Self>,
        right: &Value<Self>,
    ) -> Result<Option<core::cmp::Ordering>, crate::vm::refusal::EvaluationRefusal>
    where
        Self: Sized;

    /// SQL parser dialect.
    type Dialect: sqlparser::dialect::Dialect;

    /// SQL `BOOL` representation.
    type Bool: ScalarKey + ScalarTruth + PartialOrd;
    /// The embedder's own scalar types, or [`crate::backend::NoCustomScalars`]
    /// for none. One rule classifies a declared type name into this set and
    /// both the read and the write side consult it, so a column cannot bind
    /// as one type and read back as another.
    type Custom: CustomScalars<Carrier = Self>;
    /// SQL integer representation (all integer widths roll up to this type).
    type Int: ScalarKey
        + ScalarText
        + PartialOrd
        + core::ops::Add<Output = Self::Int>
        + core::ops::Sub<Output = Self::Int>
        + core::ops::Mul<Output = Self::Int>
        + core::ops::Div<Output = Self::Int>
        + core::ops::Rem<Output = Self::Int>
        + core::ops::Neg<Output = Self::Int>;
    /// SQL floating-point representation.
    ///
    /// Not a [`ScalarKey`]: `NaN` is not equal to itself, so a float cannot key
    /// a membership term's lookup table.
    type Float: ScalarCore
        + PartialOrd
        + core::ops::Add<Output = Self::Float>
        + core::ops::Sub<Output = Self::Float>
        + core::ops::Mul<Output = Self::Float>
        + core::ops::Div<Output = Self::Float>
        + core::ops::Neg<Output = Self::Float>;
    /// SQL text representation (`TEXT`, `VARCHAR`, `CHAR`, ...).
    type String: ScalarKey + ScalarText + PartialOrd + AsRef<str>;
    /// SQL binary representation (`BYTEA`).
    type Bytes: ScalarKey + PartialOrd + AsRef<[u8]>;
    /// SQL UUID representation.
    type Uuid: ScalarKey + ScalarText + PartialOrd;
    /// SQL `TIMESTAMP` (no time zone).
    type Timestamp: ScalarKey + ScalarText + PartialOrd;
    /// SQL `TIMESTAMP WITH TIME ZONE`.
    type TimestampTz: ScalarKey + ScalarText + PartialOrd;
    /// SQL `DATE`.
    type Date: ScalarKey + ScalarText + PartialOrd;
    /// SQL `TIME` (no time zone).
    type Time: ScalarKey + ScalarText + PartialOrd;
    /// SQL arbitrary-precision `NUMERIC`.
    type Decimal: ScalarKey
        + ScalarText
        + ScalarDecimal
        + PartialOrd
        + core::ops::Neg<Output = Self::Decimal>;
    /// SQL `JSON`. Comparison beyond equality is undefined, so no ordering
    /// bound.
    type Json: ScalarCore + JsonDocument;
    /// SQL `JSONB`. No ordering bound (see `Json`).
    type Jsonb: ScalarCore;
    /// PostgreSQL major whose `jsonb` acceptance rules apply.
    type JsonbVersion: postgres_jsonb_canonical::PgVersion;
}
