//! Decimal arithmetic and the temporal arithmetic around it, answered as
//! PostgreSQL 18 and MySQL 8.4 answer them over the same cells.

use sql_predicate_vm::backend::{
    Backend, DivisionPrecisionIncrement, MySql, Postgres, ScalarDecimal, ScalarFamily, Value,
    ValueKind,
};
use sql_predicate_vm::literals::SqlLiteralParse;
use sql_predicate_vm::vm::refusal::{ArithmeticOp, EvaluationRefusal};
use sql_predicate_vm::{catalog, compile, Tri, Vm, VmError};
use sql_traits::structs::ParserDB;
use sql_traits::traits::ParserDialect;
use sql_values::postgres::PgTimestamp;
use sqlparser::dialect::{MySqlDialect, PostgreSqlDialect};
use sqlparser::parser::Parser;

/// The VM's answer for `condition` over one row of table `t`, every cell
/// `cells` does not name being `NULL`.
fn answer<B: Backend + SqlLiteralParse>(
    dialect: &'static B::Dialect,
    columns: &[(&str, &str)],
    condition: &str,
    cells: &[(&str, Value<B>)],
) -> Result<Tri, EvaluationRefusal>
where
    B::Dialect: ParserDialect<ParserDB>,
{
    let declared = columns
        .iter()
        .map(|(name, declared)| format!("{name} {declared}"))
        .collect::<Vec<_>>()
        .join(", ");
    let database = ParserDB::parse(dialect, &format!("CREATE TABLE t ({declared});"))
        .expect("the table parses");
    let table = catalog::table_id::<B, _>(&database, "t").expect("table t");
    let expression = Parser::new(dialect)
        .try_with_sql(condition)
        .and_then(|mut parser| parser.parse_expr())
        .expect("the condition parses");
    let increment = DivisionPrecisionIncrement::new(4);
    let compiled = compile::<B, _>(&expression, table, &database, dialect, increment)
        .unwrap_or_else(|error| panic!("{condition}: {error:?}"));
    let mut row = vec![Value::Null; columns.len()];
    for (name, value) in cells {
        let column = catalog::column_id::<B, _>(&database, table, name).expect("a column");
        row[usize::from(column)] = value.clone();
    }
    match Vm::<B>::new().eval(&compiled.program, &row[..]) {
        Ok(possible) => Ok(possible.tri()),
        Err(VmError::Refused(refusal)) => Err(refusal),
        Err(error) => panic!("{condition}: {error:?}"),
    }
}

const POSTGRES_COLUMNS: [(&str, &str); 6] = [
    ("n", "numeric"),
    ("m", "numeric"),
    ("i", "integer"),
    ("d", "double precision"),
    ("ts", "timestamp"),
    ("later", "timestamp"),
];

fn postgres(condition: &str, cells: &[(&str, Value<Postgres>)]) -> Result<Tri, EvaluationRefusal> {
    answer::<Postgres>(&PostgreSqlDialect {}, &POSTGRES_COLUMNS, condition, cells)
}

fn numeric(text: &str) -> Value<Postgres> {
    Value::Decimal(ScalarDecimal::parse_decimal(text).expect("a numeric"))
}

fn timestamp(text: &str) -> Value<Postgres> {
    Value::Timestamp(sql_values::postgres::parse_timestamp(text).expect("a timestamp"))
}

#[test]
fn postgresql_numeric_arithmetic() {
    let cells = [("n", numeric("1.25")), ("m", numeric("2.25"))];
    for condition in [
        "n + m = 3.5",
        "n - m = -1",
        "n * m = 2.8125",
        "n / m = 0.55555555555555555556",
    ] {
        assert_eq!(postgres(condition, &cells), Ok(Tri::True), "{condition}");
    }
    let zero = [("n", numeric("1.25")), ("m", numeric("0"))];
    assert_eq!(
        postgres("n / m > 0", &zero),
        Err(EvaluationRefusal::DivisionByZero {
            operation: ArithmeticOp::Divide
        })
    );
}

/// PostgreSQL raises `value overflows numeric format` past 131072 digits
/// before the decimal point.
#[test]
fn postgresql_numeric_past_its_range_is_refused() {
    let huge = [("n", numeric("1e100000")), ("m", numeric("1e100000"))];
    assert_eq!(
        postgres("n * m > 0", &huge),
        Err(EvaluationRefusal::DecimalOutOfRange {
            operation: ArithmeticOp::Multiply
        })
    );
    let widest = [("n", numeric("9e131071")), ("m", numeric("0.1"))];
    assert_eq!(
        postgres("n / m > 0", &widest),
        Err(EvaluationRefusal::DecimalOutOfRange {
            operation: ArithmeticOp::Divide
        })
    );
}

#[test]
fn postgresql_numeric_against_integers_and_doubles() {
    let cells = [
        ("n", numeric("1.5")),
        ("m", numeric("2.0")),
        ("i", Value::Int(1)),
        ("d", Value::Float(1.0)),
    ];
    for condition in ["i < n", "n > i", "i + 1 = m", "d < n", "n > d"] {
        assert_eq!(postgres(condition, &cells), Ok(Tri::True), "{condition}");
    }
    let beyond_double = [("n", numeric("1e400")), ("d", Value::Float(1.0))];
    assert_eq!(
        postgres("d < n", &beyond_double),
        Err(EvaluationRefusal::DecimalOutsideFloatRange)
    );
}

#[test]
fn postgresql_interval_scaled_by_a_numeric() {
    let cells = [
        ("n", numeric("1.5")),
        ("ts", timestamp("2026-01-01 00:00:00")),
        ("later", timestamp("2026-01-01 01:30:00")),
    ];
    assert_eq!(
        postgres("ts + INTERVAL '1 hour' * n = later", &cells),
        Ok(Tri::True)
    );
}

/// A result past PostgreSQL's range is one its server raises on, and every
/// timestamp inside it is computed, the infinities included.
#[test]
fn a_timestamp_result_outside_postgresql_range_is_refused() {
    let at_the_ends = [
        ("ts", timestamp("4714-11-24 00:00:00 BC")),
        ("later", timestamp("294000-01-01 00:00:00")),
    ];
    let out_of_range = |operation| Err(EvaluationRefusal::DatetimeOutOfRange { operation });
    assert_eq!(
        postgres("ts - INTERVAL '1 day' < later", &at_the_ends),
        out_of_range(ArithmeticOp::Subtract)
    );
    assert_eq!(
        postgres("later - ts > INTERVAL '1 day'", &at_the_ends),
        out_of_range(ArithmeticOp::Subtract)
    );
    let late = [
        ("ts", timestamp("262000-01-01 00:00:00")),
        ("later", Value::Timestamp(PgTimestamp::INFINITY)),
    ];
    assert_eq!(
        postgres("ts + INTERVAL '1000 years' > ts", &late),
        Ok(Tri::True)
    );
    assert_eq!(
        postgres("later + INTERVAL '1 day' > ts", &late),
        Ok(Tri::True)
    );
}

const MYSQL_COLUMNS: [(&str, &str); 4] = [
    ("n", "DECIMAL(10,2)"),
    ("m", "DECIMAL(10,2)"),
    ("i", "INT"),
    ("j", "INT"),
];

/// At the default `div_precision_increment` of 4.
fn mysql(condition: &str, cells: &[(&str, Value<MySql>)]) -> Result<Tri, EvaluationRefusal> {
    answer::<MySql>(&MySqlDialect {}, &MYSQL_COLUMNS, condition, cells)
}

fn decimal(text: &str) -> Value<MySql> {
    Value::Decimal(ScalarDecimal::parse_decimal(text).expect("a decimal"))
}

#[test]
fn mysql_decimal_arithmetic() {
    let cells = [("n", decimal("1.25")), ("m", decimal("2.25"))];
    for condition in ["n + m = 3.50", "n - m = -1", "n * m = 2.8125"] {
        assert_eq!(mysql(condition, &cells), Ok(Tri::True), "{condition}");
    }
    let exact = [("n", decimal("7.50")), ("m", decimal("2.50"))];
    assert_eq!(mysql("n / m = 3", &exact), Ok(Tri::True));
    let zero = [("n", decimal("1.25")), ("m", decimal("0"))];
    assert_eq!(mysql("n / m IS NULL", &zero), Ok(Tri::True));
}

/// MySQL's `/` answers a decimal for two integers, kept to whole nine-digit
/// words past the four digits it prints.
#[test]
fn mysql_integer_quotient_is_a_decimal() {
    let halves = [("i", Value::Int(5)), ("j", Value::Int(2))];
    assert_eq!(mysql("i / j = 2.5", &halves), Ok(Tri::True));
    let thirds = [("i", Value::Int(1)), ("j", Value::Int(3))];
    assert_eq!(mysql("i / j = 0.3333", &thirds), Ok(Tri::False));
    assert_eq!(mysql("i / j = 0.333333333", &thirds), Ok(Tri::True));
    let zero = [("i", Value::Int(1)), ("j", Value::Int(0))];
    assert_eq!(mysql("i / j IS NULL", &zero), Ok(Tri::True));
}

/// Measured on MySQL 26.10, `-9223372036854775808` is a `BIGINT` whose
/// subtraction overflows, while `/` answers a decimal.
#[test]
fn mysql_negated_literal_is_one_bigint() {
    assert_eq!(
        mysql("-9223372036854775808 - 1 < 0", &[]),
        Err(EvaluationRefusal::IntegerOverflow {
            operation: ArithmeticOp::Subtract
        })
    );
    assert_eq!(
        mysql("-9223372036854775808 / -1 = 9223372036854775808", &[]),
        Ok(Tri::True)
    );
    assert_eq!(mysql("-9223372036854775809 - 1 < 0", &[]), Ok(Tri::True));
}

/// Neither engine keys a float group, so a decimal key read back into a
/// float column is that float.
#[test]
fn a_decimal_group_key_reads_back_into_a_float_column_as_a_float() {
    let float = || ValueKind::from(ScalarFamily::Float);
    assert_eq!(
        Postgres::decode_group_value(float(), numeric("1.5")),
        Some(Value::Float(1.5))
    );
    assert_eq!(
        MySql::decode_group_value(float(), decimal("1.5")),
        Some(Value::Float(1.5))
    );
}

/// Every carrier reads into a `BigDecimal` and back, except a PostgreSQL
/// `NaN` or infinity, a fraction in an `i64` decimal and a value past the
/// carrier's range.
#[test]
fn a_decimal_reads_into_a_big_decimal_and_back() {
    fn round_trip<D: ScalarDecimal + PartialEq + core::fmt::Debug>(text: &str) {
        let value = D::parse_decimal(text).expect("a decimal");
        let big = value.to_big_decimal().expect("a BigDecimal").into_owned();
        assert_eq!(D::from_big_decimal(big), Some(value), "{text}");
    }
    round_trip::<<Postgres as Backend>::Decimal>("-1.25");
    round_trip::<<MySql as Backend>::Decimal>("-1.25");
    round_trip::<i64>("-125");
    for unheld in ["NaN", "Infinity", "-Infinity"] {
        let numeric = <Postgres as Backend>::Decimal::parse_decimal(unheld).expect("a numeric");
        assert_eq!(numeric.to_big_decimal(), None, "{unheld}");
    }
    let big = |text: &str| {
        text.parse::<bigdecimal::BigDecimal>()
            .expect("a BigDecimal")
    };
    assert_eq!(<i64 as ScalarDecimal>::from_big_decimal(big("1.5")), None);
    assert_eq!(<i64 as ScalarDecimal>::from_big_decimal(big("1e19")), None);
    assert_eq!(
        <Postgres as Backend>::Decimal::from_big_decimal(big("1e200000")),
        None
    );
}

/// An embedder's `i64` decimal leaves its range where the `i64` does, which
/// the VM refuses rather than wrapping.
#[test]
fn an_i64_decimal_is_out_of_range_past_the_i64() {
    assert_eq!(2_i64.checked_sum(&3), Some(5));
    assert_eq!(i64::MAX.checked_sum(&1), None);
    assert_eq!(2_i64.checked_difference(&3), Some(-1));
    assert_eq!(i64::MIN.checked_difference(&1), None);
    assert_eq!(2_i64.checked_product(&3), Some(6));
    assert_eq!(i64::MAX.checked_product(&2), None);
    assert_eq!(<i64 as ScalarDecimal>::parse_decimal("-12"), Some(-12));
    assert_eq!(<i64 as ScalarDecimal>::parse_decimal("1.5"), None);
}
