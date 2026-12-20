#![allow(clippy::match_same_arms)]
//! PostgreSQL, the engine a program is compiled for, and the values it reads.
//!
//! [`Backend`] declares:
//!
//! * The [`sqlparser::dialect::Dialect`] SQL text is parsed with.
//! * A Rust type per SQL scalar (`Bool`, `Int`, `Float`, `String`, `Bytes`,
//!   `Uuid`, `Timestamp`, `TimestampTz`, `Date`, `Time`, `Decimal`, `Json`,
//!   `Jsonb`), spelling out how a value is carried.
//! * How PostgreSQL compares, orders, widens and computes over them.
//!
//! [`Postgres`] implements it once per PostgreSQL major.
//!
//! Cell state is three-valued through [`Value`]: [`Value::Missing`] for a
//! cell the row did not carry, [`Value::Null`] for SQL NULL, and a typed
//! variant for a present value.

/// The PostgreSQL majors [`Postgres`] can target, re-exported so callers naming one need
/// not depend on the canonical crate directly.
pub use postgres_jsonb_canonical::{Pg14, Pg15, Pg16, Pg17, Pg18, PgVersion};

pub mod chrono_bridge;
mod interval;
pub mod pg_text;
mod scalar_value;
mod scalars_and_backend;
mod shipped;

pub use interval::Interval;
pub(crate) use scalar_value::jsonb_payloads_equal;
pub use scalar_value::{
    at_float4, declared_int_width, declared_type_of, declares_fixed_width_text, float_order,
    single_column_rule, widen_i64_to_f64, Carried, ColumnCollation, ColumnComparison,
    ColumnComparisonOf, ComparisonContext, CustomScalars, DeclaredType, FloatWidth,
    GroupKeyEncoder, IntWidth, NamedColumnCollation, NoCustom, NoCustomScalars, NumericWidening,
    NumericWidth, ScalarFamily, ScalarKind, ScalarKindOf, SumRule, TextCase, TextOperation,
    TextResolution, TextRule, TextWidth, TrailingSpaces, Value, ValueKind, ValueKindOf,
};
pub use scalars_and_backend::{
    Backend, DecimalQuotientError, JsonDocument, ScalarCore, ScalarDecimal, ScalarKey, ScalarText,
    ScalarTruth,
};
pub use shipped::Postgres;
