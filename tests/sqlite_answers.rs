//! Random conditions over random rows, each answered by the VM and by SQLite
//! itself, which must agree wherever the VM compiles the condition.

use proptest::prelude::*;
use rusqlite::types::Value as SqliteValue;
use sql_predicate_vm::backend::{SQLite, Value};
use sql_predicate_vm::{catalog, compile, Tri, Vm, VmError};
use sql_traits::structs::ParserDB;
use sqlparser::dialect::SQLiteDialect;
use sqlparser::parser::Parser;

const TABLE: &str = "CREATE TABLE t (i INTEGER, r REAL, s TEXT, bl BLOB) STRICT;";

#[derive(Clone, Debug)]
struct Cells {
    i: Option<i64>,
    r: Option<f64>,
    s: Option<String>,
    bl: Option<Vec<u8>>,
}

fn cells() -> impl Strategy<Value = Cells> {
    let integer = prop_oneof![-3_i64..=3, Just(i64::MAX), Just(i64::MIN), any::<i64>()];
    let real = prop_oneof![
        Just(-0.0_f64),
        Just(0.5),
        Just(2.0),
        Just(1e308),
        Just(-1e308),
        (-4_i32..=4).prop_map(f64::from),
    ];
    (
        proptest::option::of(integer),
        proptest::option::of(real),
        proptest::option::of("[aAbB5%_ ]{0,3}"),
        proptest::option::of(proptest::collection::vec(
            prop_oneof![Just(0_u8), Just(97), Just(255)],
            0..3,
        )),
    )
        .prop_map(|(i, r, s, bl)| Cells { i, r, s, bl })
}

fn integer_literal() -> impl Strategy<Value = String> {
    prop_oneof![
        4 => (-3_i64..=3).prop_map(|number| number.to_string()),
        1 => Just(i64::MAX.to_string()),
        1 => Just("NULL".to_string()),
    ]
}

fn real_literal() -> impl Strategy<Value = String> {
    prop_oneof![Just("0.5"), Just("2.0"), Just("-1.5"), Just("1e308")].prop_map(String::from)
}

fn text_literal() -> impl Strategy<Value = String> {
    "[aAbB5 ]{0,2}".prop_map(|text| format!("'{text}'"))
}

fn blob_literal() -> impl Strategy<Value = String> {
    prop_oneof![Just("x''"), Just("x'00'"), Just("x'61'"), Just("x'ff00'")].prop_map(String::from)
}

/// An arithmetic expression over `leaf`, which reads one numeric column.
fn arithmetic(
    leaf: BoxedStrategy<String>,
    operators: &'static [&'static str],
) -> BoxedStrategy<String> {
    leaf.prop_recursive(2, 6, 2, move |inner| {
        (inner.clone(), proptest::sample::select(operators), inner)
            .prop_map(|(left, operator, right)| format!("({left} {operator} {right})"))
    })
    .boxed()
}

fn integer_operand() -> BoxedStrategy<String> {
    arithmetic(
        prop_oneof![2 => Just("i".to_string()), 1 => integer_literal()].boxed(),
        &["+", "-", "*", "/", "%"],
    )
}

fn real_operand() -> BoxedStrategy<String> {
    arithmetic(
        prop_oneof![2 => Just("r".to_string()), 1 => real_literal()].boxed(),
        &["+", "-", "*", "/"],
    )
}

fn comparison_operator() -> impl Strategy<Value = &'static str> {
    proptest::sample::select(&["=", "<>", "<", "<=", ">", ">=", "IS", "IS NOT"][..])
}

/// A comparison of two operands of one type, or of a mixed pair SQLite
/// compares through its affinity rules.
fn comparison() -> impl Strategy<Value = String> {
    let pairs = prop_oneof![
        3 => (integer_operand(), integer_operand()),
        3 => (real_operand(), real_operand()),
        2 => (prop_oneof![Just("s".to_string()), text_literal()], text_literal()),
        1 => (Just("s".to_string()), Just("s".to_string())),
        2 => (Just("bl".to_string()), blob_literal()),
        1 => (integer_operand(), real_operand()),
        1 => (prop_oneof![Just("i"), Just("r")].prop_map(String::from), text_literal()),
        1 => (Just("s".to_string()), prop_oneof![integer_literal(), real_literal()]),
    ];
    (pairs, comparison_operator())
        .prop_map(|((left, right), operator)| format!("{left} {operator} {right}"))
}

fn predicate() -> impl Strategy<Value = String> {
    let column = prop_oneof![Just("i"), Just("r"), Just("s"), Just("bl")];
    let leaf = prop_oneof![
        6 => comparison(),
        1 => column.prop_map(|tested| format!("{tested} IS NULL")),
        1 => (integer_literal(), integer_literal())
            .prop_map(|(low, high)| format!("i BETWEEN {low} AND {high}")),
        1 => (text_literal(), text_literal())
            .prop_map(|(low, high)| format!("s NOT BETWEEN {low} AND {high}")),
        1 => (integer_literal(), integer_literal())
            .prop_map(|(first, second)| format!("i IN ({first}, {second})")),
        1 => (text_literal(), text_literal())
            .prop_map(|(first, second)| format!("s NOT IN ({first}, {second})")),
        2 => "[aAbB%_ ]{0,3}".prop_map(|pattern| format!("s LIKE '{pattern}'")),
    ];
    leaf.prop_recursive(3, 12, 2, |inner| {
        prop_oneof![
            (inner.clone(), inner.clone())
                .prop_map(|(left, right)| format!("({left} AND {right})")),
            (inner.clone(), inner.clone()).prop_map(|(left, right)| format!("({left} OR {right})")),
            inner.prop_map(|negated| format!("NOT ({negated})")),
        ]
    })
}

#[derive(Debug, PartialEq, Eq)]
enum Answer {
    True,
    False,
    Null,
    Raises,
}

fn sqlite_answer(connection: &rusqlite::Connection, condition: &str) -> Answer {
    match connection.query_row(&format!("SELECT ({condition}) FROM t"), [], |row| {
        row.get(0)
    }) {
        Ok(SqliteValue::Null) => Answer::Null,
        Ok(SqliteValue::Integer(0)) => Answer::False,
        Ok(SqliteValue::Integer(1)) => Answer::True,
        Ok(other) => panic!("{condition} answers {other:?}"),
        Err(_) => Answer::Raises,
    }
}

fn vm_row(cells: &Cells) -> [Value<SQLite>; 4] {
    [
        cells.i.map_or(Value::Null, Value::Int),
        cells.r.map_or(Value::Null, Value::Float),
        cells.s.clone().map_or(Value::Null, Value::String),
        cells.bl.clone().map_or(Value::Null, Value::Bytes),
    ]
}

/// The VM's answer and SQLite's for `condition` over `cells`, or `None` when
/// the VM does not compile the condition.
fn answers(condition: &str, cells: &Cells) -> Option<(Answer, Answer)> {
    let database = ParserDB::parse(&SQLiteDialect {}, TABLE).expect("the table parses");
    let table = catalog::table_id::<SQLite, _>(&database, "t").expect("table t");
    let expression = Parser::new(&SQLiteDialect {})
        .try_with_sql(condition)
        .and_then(|mut parser| parser.parse_expr())
        .expect("the condition parses");
    let compiled =
        compile::<SQLite, _>(&expression, table, &database, &SQLiteDialect {}, None).ok()?;
    let connection = rusqlite::Connection::open_in_memory().expect("an in-memory database");
    connection
        .execute_batch(TABLE)
        .expect("the table is created");
    connection
        .execute(
            "INSERT INTO t VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![cells.i, cells.r, cells.s, cells.bl],
        )
        .expect("the row is inserted");
    let answer = match Vm::<SQLite>::new().eval(&compiled.program, &vm_row(cells)[..]) {
        Ok(possible) => match possible.tri() {
            Tri::True => Answer::True,
            Tri::False => Answer::False,
            Tri::Unknown => Answer::Null,
        },
        Err(VmError::Refused(_)) => Answer::Raises,
        Err(error) => panic!("{condition}: {error:?}"),
    };
    Some((answer, sqlite_answer(&connection, condition)))
}

#[test]
fn a_float_result_at_the_edge_of_the_range_is_answered_as_sqlite_answers() {
    let real = |r| Cells {
        i: None,
        r: Some(r),
        s: None,
        bl: None,
    };
    for (condition, cells) in [
        ("r = r * r - (r + r)", real(1e308)),
        ("r * 10.0 > 0", real(1e308)),
        ("r * r = 0", real(1e-308)),
        ("r / 1e-10 > 0", real(1e308)),
        ("(r * r) / (r * r) IS NULL", real(1e308)),
    ] {
        let (answer, expected) = answers(condition, &cells).expect("the VM compiles it");
        assert_eq!(answer, expected, "{condition} over {cells:?}");
    }
}

#[test]
fn a_negated_literal_is_answered_as_sqlite_reads_it() {
    let empty = Cells {
        i: None,
        r: None,
        s: None,
        bl: None,
    };
    for condition in [
        "-9223372036854775808 + 1 = -9223372036854775807",
        "-(9223372036854775808) + 1 = -9223372036854775807",
        "-9223372036854775808 / -1 > 0",
    ] {
        let (answer, expected) =
            answers(condition, &empty).unwrap_or_else(|| panic!("{condition} is not compiled"));
        assert_eq!(answer, expected, "{condition}");
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 4096,
        rng_seed: proptest::test_runner::RngSeed::Fixed(0),
        ..ProptestConfig::default()
    })]

    #[test]
    fn the_vm_gives_sqlite_answers(condition in predicate(), cells in cells()) {
        if let Some((answer, expected)) = answers(&condition, &cells) {
            prop_assert_eq!(answer, expected, "{} over {:?}", condition, cells);
        }
    }
}
