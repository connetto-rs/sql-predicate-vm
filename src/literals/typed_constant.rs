//! Typed constants, column-free expressions PostgreSQL folds to a value.
//!
//! A typed constant holds a cast, a typed literal, a call or an array, as
//! `CAST('1.5' AS numeric)`, `numeric '1.5'` or
//! `string_to_array('1,2', ',')::integer[]`. sqlparser-expr-eval folds them
//! over the catalog sql-traits reads.

use crate::backend::{chrono_bridge, PgVersion, Postgres, ScalarFamily, Value};
use crate::compile::shape::{plain_call_arguments, MAX_EXPR_DEPTH};
use crate::CompileError;
use alloc::format;
use alloc::string::ToString;
use alloc::vec::Vec;
use sql_traits::prelude::{DatabaseLike, IdentifierCase};
use sql_traits::structs::{CatalogType, ExpressionScope, SemanticProofs};
use sql_values::postgres::{BuiltinType, PgValue};
use sqlparser::ast::{
    CastKind, Expr, FunctionArg, FunctionArgExpr, TypedString, Value as SqlValue,
};
use sqlparser::dialect::PostgreSqlDialect;
use sqlparser_expr_eval::{evaluate, Evaluation, Guarantees, PostgreSqlOptions, Type};

/// Whether `expr` reads no column and holds a cast, a typed literal, a call
/// or an array constructor.
#[must_use]
pub fn is_typed_constant(expr: &Expr) -> bool {
    typed_within(expr, 0) == Some(true)
}

/// `None` when `expr` reads a column or holds a form [`is_typed_constant`]
/// does not read, and otherwise whether it holds a cast, a typed literal, a
/// call or an array constructor, at nesting `depth`.
fn typed_within(expr: &Expr, depth: usize) -> Option<bool> {
    if depth > MAX_EXPR_DEPTH {
        return None;
    }
    let typed = |inner: &Expr| typed_within(inner, depth + 1);
    match expr {
        Expr::Value(literal) => {
            (!matches!(literal.value, SqlValue::Placeholder(_))).then_some(false)
        }
        Expr::Nested(inner) | Expr::UnaryOp { expr: inner, .. } => typed(inner),
        Expr::BinaryOp { left, right, .. } => Some(typed(left)? | typed(right)?),
        Expr::Cast {
            kind: CastKind::Cast | CastKind::DoubleColon,
            expr: inner,
            format: None,
            ..
        } => typed(inner).map(|_| true),
        Expr::TypedString(TypedString {
            uses_odbc_syntax: false,
            ..
        }) => Some(true),
        Expr::Array(array) => array
            .elem
            .iter()
            .try_for_each(|element| typed(element).map(drop))
            .map(|()| true),
        Expr::Function(function) => plain_call_arguments(function)?
            .iter()
            .try_for_each(|argument| match argument {
                FunctionArg::Unnamed(FunctionArgExpr::Expr(inner)) => typed(inner).map(drop),
                _ => None,
            })
            .map(|()| true),
        _ => None,
    }
}

/// A typed constant PostgreSQL folds to one value or to `NULL`.
struct Folded {
    /// The constant's type, `None` for a type outside `pg_catalog`.
    data_type: Option<BuiltinType>,
    /// The type of the constant's elements when it is an array.
    element: Option<Type<CatalogType>>,
    /// What the evaluator folds the constant to.
    evaluation: Evaluation<CatalogType>,
}

/// `data_type` when it is a type of `pg_catalog`.
const fn builtin(data_type: Option<&Type<CatalogType>>) -> Option<BuiltinType> {
    match data_type {
        Some(Type::Builtin(builtin)) => Some(*builtin),
        _ => None,
    }
}

impl Folded {
    /// The value, `None` for `NULL`.
    fn value(&self) -> Option<&PgValue> {
        self.evaluation.constant()
    }
}

/// What PostgreSQL 18 folds `constant` to, a typed constant reading the
/// catalog of `database`.
fn fold<DB: DatabaseLike>(constant: &Expr, database: &DB) -> Result<Folded, CompileError> {
    let not_folded = |error: &dyn core::fmt::Display| {
        CompileError::UnsupportedSql(format!("the constant {constant} is not folded, {error}"))
    };
    let mut proofs = SemanticProofs::for_expression(
        constant,
        &ExpressionScope::Empty,
        database,
        IdentifierCase::Folded,
    )
    .map_err(|error| not_folded(&error))?;
    let mut view = proofs.view();
    let evaluation = evaluate(
        constant,
        &PostgreSqlDialect {},
        &PostgreSqlOptions::default(),
        &mut view,
        &Guarantees::new(),
    )
    .map_err(|error| not_folded(&error))?;
    if evaluation.always_raises() {
        return Err(evaluation.raises().sqlstate().map_or_else(
            || {
                CompileError::UnsupportedSql(format!(
                    "the constant {constant} raises an error whose SQLSTATE is not folded in process"
                ))
            },
            |sqlstate| CompileError::ConstantRaises {
                engine: "PostgreSQL",
                sqlstate,
                constant: constant.to_string(),
            },
        ));
    }
    if !evaluation.is_always_null() && evaluation.constant().is_none() {
        return Err(CompileError::UnsupportedSql(format!(
            "the constant {constant} is not folded to one value in process"
        )));
    }
    let element = evaluation
        .ty()
        .and_then(|data_type| data_type.element(&view));
    Ok(Folded {
        data_type: builtin(evaluation.ty()),
        element,
        evaluation,
    })
}

/// Whether PostgreSQL 18 folds `constant`, an expression reading no column,
/// to one value, to `NULL` or to an error, over the catalog of `database`.
pub(crate) fn folds<DB: DatabaseLike>(constant: &Expr, database: &DB) -> bool {
    !matches!(
        fold(constant, database),
        Err(CompileError::UnsupportedSql(_))
    )
}

/// The family the VM compares a value of `data_type` in, refusing a type it does
/// not compare.
fn compared_family(
    constant: &Expr,
    data_type: Option<BuiltinType>,
) -> Result<ScalarFamily, CompileError> {
    Ok(match data_type {
        Some(BuiltinType::Boolean) => ScalarFamily::Bool,
        Some(BuiltinType::Smallint | BuiltinType::Integer | BuiltinType::Bigint) => {
            ScalarFamily::Int
        }
        Some(BuiltinType::Numeric(_)) => ScalarFamily::Decimal,
        Some(BuiltinType::DoublePrecision) => ScalarFamily::Float,
        Some(BuiltinType::Text | BuiltinType::Varchar(_)) => ScalarFamily::String,
        Some(BuiltinType::Date) => ScalarFamily::Date,
        Some(BuiltinType::Timestamp(_)) => ScalarFamily::Timestamp,
        Some(BuiltinType::Time(_)) => ScalarFamily::Time,
        Some(BuiltinType::Interval(_)) => ScalarFamily::Interval,
        Some(BuiltinType::Jsonb) => ScalarFamily::Jsonb,
        Some(BuiltinType::Uuid) => ScalarFamily::Uuid,
        _ => {
            return Err(CompileError::UnsupportedSql(format!(
                "the constant {constant} is of a type not compared in process"
            )))
        }
    })
}

/// `value`, an element of `constant` or the constant itself, as the VM
/// carries it.
fn carried<V: PgVersion + 'static>(
    constant: &Expr,
    value: Option<&PgValue>,
) -> Result<Value<Postgres<V>>, CompileError> {
    use super::SqlLiteralParse;

    let Some(value) = value else {
        return Ok(Value::Null);
    };
    let carried = match value {
        PgValue::Boolean(truth) => Some(Value::Bool(*truth)),
        PgValue::Integer(integer) => Some(Value::Int(*integer)),
        PgValue::Numeric(numeric) => Some(Value::Decimal(numeric.clone())),
        PgValue::Float8(float) => Some(Value::Float(float.value())),
        PgValue::Text(text) => Some(Value::String(text.clone())),
        PgValue::Date(date) => chrono_bridge::date_from_pg(*date).map(Value::Date),
        PgValue::Timestamp(at) => chrono_bridge::timestamp_from_pg(*at).map(Value::Timestamp),
        PgValue::Time(time) => chrono_bridge::time_from_pg(*time).map(Value::Time),
        PgValue::Interval(span) => Some(Value::Interval((*span).into())),
        PgValue::Uuid(id) => Some(Value::Uuid(uuid::Uuid::from_bytes(*id.as_bytes()))),
        PgValue::Jsonb(document) => Some(Postgres::<V>::parse_literal(
            &SqlValue::SingleQuotedString(document.to_string()),
            ScalarFamily::Jsonb.into(),
        )?),
        _ => None,
    };
    carried.ok_or_else(|| {
        CompileError::UnsupportedSql(format!(
            "the constant {constant} has no value the VM carries"
        ))
    })
}

/// [`crate::literals::SqlLiteralParse::typed_constant`] for PostgreSQL.
pub(super) fn postgres<V: PgVersion + 'static, DB: DatabaseLike>(
    constant: &Expr,
    database: &DB,
) -> Result<super::TypedConstant<Postgres<V>>, CompileError> {
    let folded = fold(constant, database)?;
    let family = compared_family(constant, folded.data_type)?;
    Ok((family.into(), carried::<V>(constant, folded.value())?))
}

/// [`crate::literals::SqlLiteralParse::constant_elements`] for PostgreSQL.
pub(super) fn postgres_elements<V: PgVersion + 'static, DB: DatabaseLike>(
    constant: &Expr,
    database: &DB,
) -> Result<super::ConstantElements<Postgres<V>>, CompileError> {
    let folded = fold(constant, database)?;
    let (Some(element), None | Some(PgValue::Array(_))) = (&folded.element, folded.value()) else {
        return Err(CompileError::UnsupportedSql(format!(
            "the constant {constant} is no array"
        )));
    };
    let family = compared_family(constant, builtin(Some(element)))?;
    let Some(PgValue::Array(array)) = folded.value() else {
        return Ok((family.into(), None));
    };
    let elements = array
        .elements()
        .iter()
        .map(|element| carried::<V>(constant, element.as_ref()))
        .collect::<Result<Vec<_>, _>>()?;
    Ok((family.into(), Some(elements)))
}

#[cfg(test)]
mod tests {
    use crate::backend::{Postgres, SQLite, ScalarDecimal, Value};
    use crate::literals::SqlLiteralParse;
    use crate::{CompileError, Tri, Vm};
    use alloc::string::String;
    use sql_traits::structs::ParserDB;
    use sqlparser::dialect::{PostgreSqlDialect, SQLiteDialect};
    use sqlstate::pg;

    const DDL: &str = "CREATE TYPE mood AS ENUM ('happy', 'sad');
        CREATE TABLE t (
            id INT PRIMARY KEY, owner TEXT, qty INT, price NUMERIC, tenant UUID,
            active BOOLEAN, code CHAR(3), seen DATE, feeling mood
        );";

    const TENANT: &str = "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11";

    /// Compile `condition` over `t` of `ddl` for PostgreSQL.
    fn compile_over(ddl: &str, condition: &str) -> Result<crate::Compiled<Postgres>, CompileError> {
        let database = ParserDB::parse::<PostgreSqlDialect>(ddl).expect("the DDL parses");
        let table =
            crate::catalog::table_id::<Postgres, _>(&database, "t").expect("t is cataloged");
        let condition = sqlparser::parser::Parser::new(&PostgreSqlDialect {})
            .try_with_sql(condition)
            .and_then(|mut parser| parser.parse_expr())
            .expect("the condition parses");
        crate::compile::<Postgres, _>(&condition, table, &database, &PostgreSqlDialect {}, None)
    }

    /// Compile `condition` over `t` for PostgreSQL.
    fn compile(condition: &str) -> Result<crate::BytecodeProgram<Postgres>, CompileError> {
        compile_over(DDL, condition).map(|compiled| compiled.program)
    }

    /// Whether compiling `condition` is refused as not supported.
    fn unsupported(condition: &str) -> bool {
        matches!(compile(condition), Err(CompileError::UnsupportedSql(_)))
    }

    /// The row `(1, owner, qty, price, tenant, true, 'ab ', 2026-12-15, 'happy')`.
    fn row(owner: &str, qty: i64, price: &str) -> [Value<Postgres>; 9] {
        [
            Value::Int(1),
            Value::String(String::from(owner)),
            Value::Int(qty),
            Value::Decimal(ScalarDecimal::parse_decimal(price).expect("a numeric")),
            Value::Uuid(uuid::Uuid::parse_str(TENANT).expect("a uuid")),
            Value::Bool(true),
            Value::String(String::from("ab ")),
            Value::Date(chrono::NaiveDate::from_ymd_opt(2026, 12, 15).expect("a date")),
            Value::String(String::from("happy")),
        ]
    }

    /// The truth `condition` answers over `row`.
    fn truth(condition: &str, row: &[Value<Postgres>]) -> Tri {
        let program = compile(condition)
            .unwrap_or_else(|error| panic!("{condition} compiles, refused with {error}"));
        Vm::new()
            .eval(&program, row)
            .expect("the row evaluates")
            .tri()
    }

    /// The SQLSTATE `condition` is refused with at compile time.
    fn raised(condition: &str) -> sqlstate::SqlState {
        match compile(condition) {
            Err(CompileError::ConstantRaises { sqlstate, .. }) => sqlstate,
            other => panic!("{condition} raises, compiled to {other:?}"),
        }
    }

    #[test]
    fn each_spelling_of_a_text_constant_compares_with_a_text_column() {
        let alice = row("alice", 1, "0");
        let bob = row("bob", 1, "0");
        for condition in [
            "owner = CAST('alice' AS TEXT)",
            "owner = 'alice'::text",
            "owner = TEXT 'alice'",
            "owner = ('alice')::text",
            "CAST('alice' AS varchar(10)) = owner",
        ] {
            assert_eq!(truth(condition, &alice), Tri::True, "{condition}");
            assert_eq!(truth(condition, &bob), Tri::False, "{condition}");
        }
    }

    /// `qty = '1.5'` raises `22P02` on PostgreSQL, which reads the untyped
    /// literal as an integer, while a `numeric` constant keeps its type and
    /// compares the column as a `numeric`.
    #[test]
    fn an_integer_column_compares_with_a_numeric_constant_as_a_numeric() {
        let one = row("alice", 1, "0");
        assert_eq!(truth("qty = CAST('1.5' AS numeric)", &one), Tri::False);
        assert_eq!(truth("qty < CAST('1.5' AS numeric)", &one), Tri::True);
        assert_eq!(truth("qty = 1.0::numeric", &one), Tri::True);
        assert_eq!(truth("qty < 1.5::double precision", &one), Tri::True);
    }

    #[test]
    fn a_numeric_constant_takes_its_modifier() {
        assert_eq!(
            truth(
                "price = CAST('1.555' AS numeric(4, 2))",
                &row("alice", 1, "1.56")
            ),
            Tri::True
        );
        assert_eq!(
            raised("price = CAST('123.4' AS numeric(3, 1))"),
            pg::NUMERIC_VALUE_OUT_OF_RANGE
        );
    }

    #[test]
    fn text_the_type_refuses_raises_the_sqlstate_postgresql_raises() {
        assert_eq!(
            raised("qty = CAST('abc' AS integer)"),
            pg::INVALID_TEXT_REPRESENTATION
        );
        assert_eq!(
            raised("qty = '1.5'::integer"),
            pg::INVALID_TEXT_REPRESENTATION
        );
        assert_eq!(
            raised("qty = CAST('99999999999' AS integer)"),
            pg::NUMERIC_VALUE_OUT_OF_RANGE
        );
        assert_eq!(
            raised("tenant = 'nope'::uuid"),
            pg::INVALID_TEXT_REPRESENTATION
        );
        assert_eq!(
            raised("seen = DATE 'yesterday-ish'"),
            pg::INVALID_DATETIME_FORMAT
        );
        assert_eq!(
            raised("seen = DATE '2026-13-01'"),
            pg::DATETIME_FIELD_OVERFLOW
        );
        assert_eq!(
            raised("active = CAST('maybe' AS boolean)"),
            pg::INVALID_TEXT_REPRESENTATION
        );
    }

    /// `current_setting('app.tenant')::uuid` with the setting read reaches
    /// the compiler as a `text` constant cast again to `uuid`.
    #[test]
    fn a_cast_of_a_typed_constant_folds_through_both_casts() {
        let tenant = row("alice", 1, "0");
        assert_eq!(
            truth(
                &format!("tenant = CAST(CAST('{TENANT}' AS text) AS uuid)"),
                &tenant
            ),
            Tri::True
        );
        assert_eq!(truth("qty = '1'::text::integer", &tenant), Tri::True);
        assert_eq!(truth("CAST(-1 AS integer) < qty", &tenant), Tri::True);
        assert_eq!(
            raised("qty = 'x'::text::integer"),
            pg::INVALID_TEXT_REPRESENTATION
        );
    }

    #[test]
    fn a_typed_null_compares_to_unknown() {
        let one = row("alice", 1, "0");
        assert_eq!(truth("qty = CAST(NULL AS integer)", &one), Tri::Unknown);
        assert_eq!(truth("CAST(NULL AS boolean)", &one), Tri::Unknown);
    }

    #[test]
    fn a_boolean_constant_reads_as_a_condition() {
        let one = row("alice", 1, "0");
        assert_eq!(truth("CAST('true' AS boolean)", &one), Tri::True);
        assert_eq!(truth("'f'::boolean OR qty = 1", &one), Tri::True);
        assert_eq!(truth("'f'::boolean AND qty = 1", &one), Tri::False);
    }

    /// PostgreSQL resolves the untyped literal to the constant's type.
    #[test]
    fn an_untyped_literal_takes_the_type_of_the_constant_beside_it() {
        let one = row("alice", 1, "0");
        assert_eq!(truth("CAST('admin' AS text) = 'admin'", &one), Tri::True);
        assert_eq!(truth("'2'::integer > 1", &one), Tri::True);
    }

    #[test]
    fn typed_constants_serve_in_and_between() {
        let one = row("alice", 1, "0");
        assert_eq!(
            truth("qty IN (CAST('1' AS integer), 2::integer)", &one),
            Tri::True
        );
        assert_eq!(
            truth("owner IN ('bob'::text, 'carol'::text)", &one),
            Tri::False
        );
        assert_eq!(
            truth(
                "qty BETWEEN CAST('0.5' AS numeric) AND CAST('1.5' AS numeric)",
                &one
            ),
            Tri::True
        );
    }

    /// Each is refused at compile time rather than compiled to an answer
    /// PostgreSQL does not give. `text = integer` and `mood = text` have no
    /// operator, `bpchar = text` casts the column to `text` and drops its
    /// padding, and a `timestamptz` constant reads its text under the session
    /// `TimeZone`.
    #[test]
    fn a_constant_postgresql_compares_otherwise_is_refused() {
        for condition in [
            "owner = CAST(1 AS integer)",
            "tenant = CAST('x' AS text)",
            "feeling = 'happy'::text",
            "code = 'ab '::text",
            "seen = CAST('2026-12-15 00:00:00+00' AS timestamptz)",
            "qty + CAST(1 AS integer) > 1",
            "qty IN (CAST('1' AS numeric))",
        ] {
            assert!(
                matches!(compile(condition), Err(CompileError::UnsupportedSql(_))),
                "{condition} compiled to {:?}",
                compile(condition)
            );
        }
    }

    /// A type that is no built-in, a cast sql-values does not model, a
    /// literal that is no quoted text, a type the VM does not compare, a
    /// value it does not carry, a cast of no constant, a call with a clause
    /// or a named argument and a name the catalog cannot resolve are each
    /// left to PostgreSQL.
    #[test]
    fn a_constant_the_vm_does_not_carry_is_refused() {
        for condition in [
            "owner = CAST('happy' AS mood)",
            "owner = CAST('(1,2)' AS point)",
            "owner = CAST(X'61' AS text)",
            "owner = CAST('1.5' AS real)",
            "seen = DATE 'infinity'",
            "qty = CAST(-qty AS integer)",
            "qty = CAST(-'1' AS integer)",
            "owner = lower(DISTINCT 'A')",
            "seen = make_interval(days => 1)",
            "qty IN (a.b.c.f(1))",
        ] {
            assert!(unsupported(condition), "{condition} compiled");
        }
    }

    /// `ANY` and `ALL` over a constant that is no array raise `42809` on
    /// PostgreSQL, and elements the VM does not compare or carry are left to
    /// PostgreSQL, which compares them.
    #[test]
    fn a_constant_set_the_vm_does_not_carry_is_refused() {
        for condition in [
            "qty = ANY(CAST(1 AS integer))",
            "qty = ANY(CAST(NULL AS integer))",
            "price = ANY(ARRAY[CAST('1.5' AS real)])",
            "seen = ANY(ARRAY[DATE '5874897-12-31'])",
            "qty = ANY(ARRAY[CAST('x' AS integer), CAST('99999999999' AS integer)])",
        ] {
            assert!(unsupported(condition), "{condition} compiled");
        }
    }

    /// Each is refused as the same comparison written with `=` is.
    #[test]
    fn a_constant_set_is_refused_beside_what_equality_refuses() {
        for condition in [
            "(qty = 1) = ANY(ARRAY[true])",
            "1 = ANY(ARRAY[1])",
            "code = ANY(ARRAY['ab '::text])",
            "(qty + CAST(1 AS integer)) = ANY(ARRAY[2])",
        ] {
            assert!(unsupported(condition), "{condition} compiled");
        }
        assert!(matches!(
            compile_over(
                "CREATE COLLATION ci (provider = icu, locale = 'und-u-ks-level2', \
                 deterministic = false); CREATE TABLE t (name TEXT COLLATE ci);",
                "name = ANY(ARRAY['a'::text])",
            ),
            Err(CompileError::NotServedInProcess(
                crate::compile::NotServed::CollationNotReproducible { .. }
            ))
        ));
    }

    #[test]
    fn a_constant_raises_wherever_it_stands() {
        for condition in [
            "CAST('maybe' AS boolean)",
            "qty IN (1, CAST('x' AS integer))",
            "qty <> ALL(CAST('{x}' AS integer[]))",
            "CAST('x' AS integer) IS NULL",
            "CAST('x' AS integer) IS DISTINCT FROM 2",
        ] {
            assert_eq!(
                raised(condition),
                pg::INVALID_TEXT_REPRESENTATION,
                "{condition}"
            );
        }
        assert_eq!(
            truth(
                "CAST(1 AS integer) IS DISTINCT FROM 2",
                &row("alice", 1, "0")
            ),
            Tri::True
        );
    }

    /// A comparison to the caller is a term SubQL answers per caller, so no
    /// truth test, null test or null-safe equality reads it as a value.
    #[test]
    fn a_comparison_to_the_caller_is_no_operand() {
        let caller = "(owner = current_setting('app.user', true))";
        for condition in [
            format!("{caller} IS TRUE"),
            format!("{caller} IS NULL"),
            format!("{caller} IS DISTINCT FROM true"),
            format!("true IS DISTINCT FROM {caller}"),
        ] {
            assert!(unsupported(&condition), "{condition} compiled");
        }
        let terms = compile_over(DDL, "owner = current_user")
            .expect("a comparison to the caller compiles")
            .terms;
        assert_eq!(terms.len(), 1);
    }

    #[test]
    fn a_filter_names_at_most_four_caller_sets() {
        let condition = (1..=5)
            .map(|setting| {
                format!(
                    "qty = ANY(string_to_array(current_setting('app.s{setting}'), ',')::integer[])"
                )
            })
            .collect::<alloc::vec::Vec<_>>()
            .join(" OR ");
        assert!(matches!(
            compile(&condition),
            Err(CompileError::MembershipTermRefused(_))
        ));
    }

    /// Nesting past the compiler's ceiling is no typed constant, so it never
    /// reaches the evaluator.
    #[test]
    fn a_constant_nested_past_the_ceiling_is_not_typed() {
        let mut nested = sqlparser::parser::Parser::new(&PostgreSqlDialect {})
            .try_with_sql("CAST(1 AS integer)")
            .and_then(|mut parser| parser.parse_expr())
            .expect("the constant parses");
        assert!(super::is_typed_constant(&nested));
        for _ in 0..=super::MAX_EXPR_DEPTH {
            nested = sqlparser::ast::Expr::Nested(alloc::boxed::Box::new(nested));
        }
        assert!(!super::is_typed_constant(&nested));
    }

    #[test]
    fn a_backend_that_does_not_fold_typed_constants_refuses_them() {
        let database =
            ParserDB::parse::<SQLiteDialect>("CREATE TABLE t (id INT PRIMARY KEY, owner TEXT)")
                .expect("the DDL parses");
        let table = crate::catalog::table_id::<SQLite, _>(&database, "t").expect("t is cataloged");
        let condition = sqlparser::parser::Parser::new(&SQLiteDialect {})
            .try_with_sql("owner = CAST('alice' AS TEXT)")
            .and_then(|mut parser| parser.parse_expr())
            .expect("the condition parses");
        assert!(matches!(
            crate::compile::<SQLite, _>(&condition, table, &database, &SQLiteDialect {}, None),
            Err(CompileError::UnsupportedSql(_))
        ));
        let sqlparser::ast::Expr::BinaryOp { right: cast, .. } = &condition else {
            panic!("the condition is a comparison");
        };
        assert!(matches!(
            SQLite::typed_constant(cast, &database),
            Err(CompileError::UnsupportedSql(_))
        ));
        assert!(matches!(
            SQLite::constant_elements(cast, &database),
            Err(CompileError::UnsupportedSql(_))
        ));
        let caller = sqlparser::parser::Parser::new(&SQLiteDialect {})
            .try_with_sql("owner = app_user()")
            .and_then(|mut parser| parser.parse_expr())
            .expect("the condition parses");
        let compiled =
            crate::compile::<SQLite, _>(&caller, table, &database, &SQLiteDialect {}, None)
                .expect("a comparison to the caller compiles");
        assert_eq!(compiled.terms.len(), 1);
    }
}
