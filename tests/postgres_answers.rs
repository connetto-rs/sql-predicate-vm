//! Conditions the VM answers as PostgreSQL 18 answers them, each over one row
//! read from the text PostgreSQL prints for its cells.
//!
//! `recorded_answers_are_postgresql_answers` asks PostgreSQL itself for every
//! answer recorded here.

use diesel::connection::SimpleConnection;
use diesel::RunQueryDsl;
use pg_diesel::test_support::{Lease, Pool, TestDatabase};
use pg_diesel::PgDieselDatabase;
use sql_predicate_vm::backend::pg_text::cell_value;
use sql_predicate_vm::backend::{Postgres, Value};
use sql_predicate_vm::vm::refusal::EvaluationRefusal;
use sql_predicate_vm::{catalog, compile, CompileError, Tri, Vm, VmError};
use sqlparser::dialect::PostgreSqlDialect;
use sqlparser::parser::Parser;
use std::sync::LazyLock;

/// The enumerated type column `e` declares, its labels in declaration order.
const MOOD: &str = "mood AS ENUM ('sad', 'ok', 'happy')";

/// The columns of table `t`, in declaration order.
const COLUMNS: [(&str, &str); 26] = [
    ("i", "integer"),
    ("b", "bigint"),
    ("sm", "smallint"),
    ("n", "numeric"),
    ("r", "real"),
    ("d", "double precision"),
    ("s", "text COLLATE \"C\""),
    ("t", "text"),
    ("v", "varchar(8) COLLATE \"C\""),
    ("c", "char(4) COLLATE \"C\""),
    ("bo", "boolean"),
    ("dt", "date"),
    ("tm", "time"),
    ("ts", "timestamp"),
    ("tz", "timestamptz"),
    ("iv", "interval"),
    ("u", "uuid"),
    ("by", "bytea"),
    ("j", "jsonb"),
    ("m", "numeric"),
    ("later", "timestamp"),
    ("p", "point"),
    ("e", "mood"),
    ("a", "bigint[][]"),
    ("\"Amount\"", "text"),
    ("amount", "integer"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Answer {
    True,
    False,
    Null,
    /// PostgreSQL raises this SQLSTATE.
    Raises(&'static str),
}

use Answer::{False, Null, Raises, True};

struct Case {
    condition: &'static str,
    /// The text PostgreSQL prints for each cell the row holds, every other
    /// cell being `NULL`.
    cells: &'static [(&'static str, &'static str)],
    answer: Answer,
}

const fn case(
    condition: &'static str,
    cells: &'static [(&'static str, &'static str)],
    answer: Answer,
) -> Case {
    Case {
        condition,
        cells,
        answer,
    }
}

const CASES: &[Case] = &[
    // Two columns whose names differ in case alone.
    case("amount > 1", &[("amount", "2")], True),
    case("amount = 1", &[("amount", "2")], False),
    case("amount + amount > 1", &[("amount", "1")], True),
    case("AMOUNT = 1", &[("amount", "1")], True),
    case("\"amount\" = 1", &[("amount", "1")], True),
    case("\"Amount\" = 'a'", &[("amount", "1")], Null),
    // Integers.
    case("i = 1", &[("i", "1")], True),
    case("i = 1", &[("i", "2")], False),
    case("i = 1", &[], Null),
    case("i <> 1", &[("i", "2")], True),
    case("i >= 2 AND i <= 2", &[("i", "2")], True),
    case("i * 2 = 4", &[("i", "2")], True),
    case("i / 2 = 2", &[("i", "5")], True),
    case("i / 2 = -2", &[("i", "-5")], True),
    case("i % 3 = -2", &[("i", "-5")], True),
    case("-i = 5", &[("i", "-5")], True),
    case("+i = 5", &[("i", "5")], True),
    case("i / 0 = 1", &[("i", "5")], Raises("22012")),
    case("i % 0 = 1", &[("i", "5")], Raises("22012")),
    case("i / 0 = 1", &[], Null),
    case(
        "b + 1 > b",
        &[("b", "9223372036854775807")],
        Raises("22003"),
    ),
    case("b * b > 0", &[("b", "4294967296")], Raises("22003")),
    case(
        "i + b = 2147483648",
        &[("i", "2147483647"), ("b", "1")],
        True,
    ),
    case("i / b = 0", &[("i", "1"), ("b", "2")], True),
    case("i + 1 > i", &[("i", "2147483647")], Raises("22003")),
    case("i - 1 < i", &[("i", "-2147483648")], Raises("22003")),
    case("i * i > 0", &[("i", "65536")], Raises("22003")),
    case("-i > 0", &[("i", "-2147483648")], Raises("22003")),
    case("i / -1 > 0", &[("i", "-2147483648")], Raises("22003")),
    case("i % -1 = 0", &[("i", "-2147483648")], True),
    case("i * 2 / 2 = i", &[("i", "1073741824")], Raises("22003")),
    case("i + 2147483648 > i", &[("i", "2147483647")], True),
    case("i + -2147483648 < 0", &[("i", "0")], True),
    case("i + -2147483648 < 0", &[("i", "-1")], Raises("22003")),
    case("i - -2147483648 > 0", &[("i", "0")], Raises("22003")),
    case("-2147483648 - 1 < 0", &[], Raises("22003")),
    case("-(2147483648) - 1 < 0", &[], Raises("22003")),
    case("- -2147483648 = 2147483648", &[], True),
    case("-9223372036854775808 - 1 < 0", &[], Raises("22003")),
    case(
        "-9223372036854775808 / -1 = 9223372036854775808",
        &[],
        Raises("22003"),
    ),
    case("-9223372036854775809 - 1 < 0", &[], True),
    case("i * i = 4294967296", &[("i", "65536")], Raises("22003")),
    case("i * b > 0", &[("i", "65536"), ("b", "65536")], True),
    case("i = 1.5", &[("i", "1")], False),
    case("i < 1.5", &[("i", "1")], True),
    case("i = 1e2", &[("i", "100")], True),
    case("b IN (1, 1.5)", &[("b", "1")], True),
    case("sm + sm > 0", &[("sm", "32767")], Raises("22003")),
    case("-sm > 0", &[("sm", "-32768")], Raises("22003")),
    case("sm + 1 > sm", &[("sm", "32767")], True),
    case("sm * i > 0", &[("sm", "32767"), ("i", "65536")], True),
    case(
        "sm * i > 0",
        &[("sm", "-32768"), ("i", "-65536")],
        Raises("22003"),
    ),
    case("2147483647 + 1 > 0", &[], Raises("22003")),
    case("2147483647 + 1 > i", &[("i", "0")], Raises("22003")),
    case(
        "b = 9223372036854775807",
        &[("b", "9223372036854775807")],
        True,
    ),
    case("i BETWEEN 1 AND 3", &[("i", "2")], True),
    case("i NOT BETWEEN 1 AND 3", &[("i", "2")], False),
    case("i BETWEEN 3 AND 1", &[("i", "2")], False),
    case("i BETWEEN 1 AND b", &[("i", "2")], Null),
    case("i IN (1, 2, 3)", &[("i", "2")], True),
    case("i IN (1, NULL)", &[("i", "2")], Null),
    case("i IN (1, NULL)", &[("i", "1")], True),
    case("i NOT IN (1, NULL)", &[("i", "2")], Null),
    case("i NOT IN (1, 3)", &[("i", "2")], True),
    case("i IS NULL", &[], True),
    case("i IS NOT NULL", &[("i", "0")], True),
    case("i IS DISTINCT FROM NULL", &[], False),
    case("i IS DISTINCT FROM 1", &[], True),
    case("i IS NOT DISTINCT FROM b", &[("i", "1"), ("b", "1")], True),
    case("i IS NOT DISTINCT FROM b", &[], True),
    case("COALESCE(i, 0) = 0", &[], True),
    // Numeric.
    case("n + 0.1 = 0.3", &[("n", "0.2")], True),
    case("n = 1.50", &[("n", "1.5")], True),
    case("n / 3 = 0.33333333333333333333", &[("n", "1")], True),
    case("n * 3 = 1", &[("n", "0.3333333333333333333333333")], False),
    case("n / 0 = 1", &[("n", "1")], Raises("22012")),
    case("n > 1e20", &[("n", "100000000000000000001")], True),
    case("n > 1e300", &[("n", "NaN")], True),
    case("n + 1 = n", &[("n", "NaN")], True),
    case("n = i", &[("n", "2.000"), ("i", "2")], True),
    case("n < d", &[("n", "0.1"), ("d", "0.1")], False),
    case("-n = 0", &[("n", "0")], True),
    case("n - n = 0", &[("n", "Infinity")], False),
    case("n = d", &[("n", "1e-1000"), ("d", "0")], Raises("22003")),
    case("d < n", &[("n", "-1e-1000"), ("d", "0")], Raises("22003")),
    case("n = d", &[("n", "1e400"), ("d", "0")], Raises("22003")),
    case("d < n", &[("n", "-1e400"), ("d", "0")], Raises("22003")),
    // Floating point.
    case("d + 0.2 = 0.30000000000000004", &[("d", "0.1")], True),
    case("d > 1e308", &[("d", "NaN")], True),
    case("d / 0 = 1", &[("d", "1")], Raises("22012")),
    case("d = 0", &[("d", "-0")], True),
    case("d < 0", &[("d", "-0")], False),
    case("r = 0.1", &[("r", "0.1")], False),
    case("r = d", &[("r", "0.1"), ("d", "0.1")], False),
    case("r < d", &[("r", "1"), ("d", "1.5")], True),
    case("d > n", &[("d", "1e+300"), ("n", "1")], True),
    case("n = 'NaN'", &[("n", "NaN")], True),
    case("n = 'Infinity'", &[("n", "Infinity")], True),
    case("n < '-Infinity'", &[("n", "1")], False),
    case("d = 'NaN'", &[("d", "NaN")], True),
    case("d = 'Infinity'", &[("d", "Infinity")], True),
    case("d > '-inf'", &[("d", "1")], True),
    case("r = 'NaN'", &[("r", "NaN")], True),
    case("r = '0.1'", &[("r", "0.1")], True),
    case("d = '0.1'", &[("d", "0.1")], True),
    case("r = '0.1'", &[("r", "0.10000000149011612")], True),
    case("d = '0.1'", &[("d", "0.10000000149011612")], False),
    case("r * 3 = '0.3'", &[("r", "0.1")], False),
    case("r * 2 = '0.2'", &[("r", "0.1")], False),
    case("r IN ('0.1', '0.2')", &[("r", "0.2")], True),
    case("r BETWEEN '0.1' AND '0.2'", &[("r", "0.1")], True),
    case("i = '5'", &[("i", "5")], True),
    case("b = '3000000000'", &[("b", "3000000000")], True),
    case("d = 0.1 + 0.2", &[("d", "0.30000000000000004")], False),
    case("d = 0.1 + 0.2", &[("d", "0.3")], True),
    case("d > 0.1 + 0.2", &[("d", "0.30000000000000004")], True),
    case("n = 0.1 + 0.2", &[("n", "0.3")], True),
    case("d = 1 / 2", &[("d", "0")], True),
    case("d = 1.0 / 3", &[("d", "0.3333333333333333")], True),
    case("n = 1 / 2", &[("n", "0")], True),
    case("n = 1.0 / 3", &[("n", "0.33333333333333333333")], True),
    case("i = 0.5 + 0.5", &[("i", "1")], True),
    case("i < 0.5 + 0.75", &[("i", "1")], True),
    case("r = 0.1 + 0.2", &[("r", "0.3")], False),
    case("r = 0.5 + 0.25", &[("r", "0.75")], True),
    case("1 < 2.5", &[], True),
    case("1 = 1.0", &[], True),
    case("d + 0.1 = 0.1 + 0.2", &[("d", "0.2")], False),
    case("d * 10 > 0", &[("d", "1e+308")], Raises("22003")),
    case("d + d > 0", &[("d", "1e+308")], Raises("22003")),
    case("d - -d > 0", &[("d", "1e+308")], Raises("22003")),
    case("d * d = 0", &[("d", "1e-308")], Raises("22003")),
    case("d / 1e-10 > 0", &[("d", "1e+308")], Raises("22003")),
    case("d / 1e300 = 0", &[("d", "1e-308")], Raises("22003")),
    case("d / d > 0", &[("d", "Infinity")], True),
    case("d - d > 1e308", &[("d", "Infinity")], True),
    case("d * 0 > 1e308", &[("d", "Infinity")], True),
    case("-d < 0", &[("d", "1e+308")], True),
    case("r * r > 0", &[("r", "1e+30")], Raises("22003")),
    case("r + r > 0", &[("r", "3e+38")], Raises("22003")),
    case("r * r = 0", &[("r", "1e-30")], Raises("22003")),
    case("r * d > 0", &[("r", "1e+30"), ("d", "1e+30")], True),
    // Text under the C collation.
    case("s = 'abc'", &[("s", "abc")], True),
    case("s < 'abd'", &[("s", "abc")], True),
    case("s < 'B'", &[("s", "a")], False),
    case("s > ''", &[("s", " ")], True),
    case("s LIKE 'a%'", &[("s", "abc")], True),
    case("s LIKE 'A%'", &[("s", "abc")], False),
    case("s ILIKE 'A%'", &[("s", "abc")], True),
    case("s LIKE 'a_c'", &[("s", "abc")], True),
    case("s LIKE 'a\\%'", &[("s", "a%")], True),
    case("s LIKE 'a\\%'", &[("s", "ab")], False),
    case("s LIKE 'ab\\'", &[("s", "abc")], Raises("22025")),
    case("s LIKE 'ab\\'", &[("s", "ab")], False),
    case("s LIKE 'a#%' ESCAPE '#'", &[("s", "a%")], True),
    case("s NOT LIKE '%b%'", &[("s", "abc")], False),
    case("s NOT ILIKE '%B%'", &[("s", "abc")], False),
    case("s LIKE '%'", &[], Null),
    case("s IN ('a', 'b')", &[("s", "b")], True),
    case("t = 'Abc'", &[("t", "Abc")], True),
    case("t <> 'abc'", &[("t", "Abc")], True),
    case("v = 'ab'", &[("v", "ab")], True),
    case("v = 'ab '", &[("v", "ab")], False),
    case("c = 'ab'", &[("c", "ab  ")], True),
    case("c = 'ab '", &[("c", "ab  ")], True),
    case("c < 'ab!'", &[("c", "ab  ")], True),
    case("c LIKE 'ab'", &[("c", "ab  ")], False),
    case("s = c", &[("s", "ab"), ("c", "ab  ")], True),
    case("s = v", &[("s", "ab"), ("v", "ab")], True),
    // Booleans.
    case("bo", &[("bo", "t")], True),
    case("NOT bo", &[("bo", "f")], True),
    case("NOT bo", &[], Null),
    case("bo = true", &[("bo", "f")], False),
    case("bo IS TRUE", &[], False),
    case("bo IS NOT TRUE", &[], True),
    case("bo IS FALSE", &[("bo", "f")], True),
    case("bo IS NOT FALSE", &[], True),
    case("bo IS UNKNOWN", &[], True),
    case("bo AND i > 0", &[("bo", "f")], False),
    case("bo AND i > 0", &[("bo", "t")], Null),
    case("bo OR i > 0", &[("bo", "t")], True),
    case("bo OR i > 0", &[("bo", "f")], Null),
    case("NOT (bo OR i > 0)", &[("bo", "f"), ("i", "0")], True),
    case("bo < true", &[("bo", "f")], True),
    case("bo IS NOT UNKNOWN", &[("bo", "t")], True),
    case("(i = 1) IS NULL", &[], True),
    case("(i = 1) IS NOT NULL", &[("i", "1")], True),
    // Arithmetic over literals and NULL.
    case("i = 1 + NULL", &[("i", "1")], Null),
    case("i = NULL + 1", &[("i", "1")], Null),
    case("i + NULL = 1", &[("i", "1")], Null),
    case("i = (1) + (2)", &[("i", "3")], True),
    case("i = -(1) + 2", &[("i", "1")], True),
    case("t.i = 1", &[("i", "1")], True),
    case(
        "(i, b) IN ((1, 2), (3, 4))",
        &[("i", "1"), ("b", "2")],
        True,
    ),
    case("(i, b) NOT IN ((1, 2))", &[("i", "1"), ("b", "2")], False),
    case("'a' = 'a'", &[], True),
    // Dates, times and intervals.
    case("dt = '2026-12-15'", &[("dt", "2026-12-15")], True),
    case("dt > '2026-12-14'", &[("dt", "2026-12-15")], True),
    case(
        "dt + INTERVAL '1 month' = '2027-01-31'",
        &[("dt", "2026-12-31")],
        True,
    ),
    case(
        "dt + INTERVAL '2 months' = '2027-02-28'",
        &[("dt", "2026-12-31")],
        True,
    ),
    case("ts > '2026-12-15'", &[("ts", "2026-12-15 00:00:01")], True),
    case(
        "ts = '2026-12-15T13:45'",
        &[("ts", "2026-12-15 13:45:00")],
        True,
    ),
    case(
        "ts + INTERVAL '1 day' = '2026-12-16 13:45'",
        &[("ts", "2026-12-15 13:45:00")],
        True,
    ),
    case(
        "ts + iv = '2027-01-15 13:45'",
        &[("ts", "2026-12-15 13:45:00"), ("iv", "1 mon")],
        True,
    ),
    case(
        "tz = '2026-12-15 13:45+01'",
        &[("tz", "2026-12-15 12:45:00+00")],
        True,
    ),
    case("tm < '12:00'", &[("tm", "11:59:59.999999")], True),
    case("tm = '1:02:03 PM'", &[("tm", "13:02:03")], True),
    case(
        "tm + INTERVAL '1 hour' = '00:30'",
        &[("tm", "23:30:00")],
        True,
    ),
    case(
        "ts - INTERVAL '1 hour' < ts",
        &[("ts", "2026-12-15 13:45:00")],
        True,
    ),
    case(
        "ts + INTERVAL '300000 years' > ts",
        &[("ts", "2026-12-15 13:45:00")],
        Raises("22008"),
    ),
    case(
        "tz + INTERVAL '1 hour' > tz",
        &[("tz", "2026-12-15 12:45:00+00")],
        True,
    ),
    case("iv = INTERVAL '1 day'", &[("iv", "24:00:00")], True),
    case("iv > INTERVAL '1 month'", &[("iv", "31 days")], True),
    case("iv = INTERVAL '30 days'", &[("iv", "1 mon")], True),
    case("iv < INTERVAL '0'", &[("iv", "-00:00:01")], True),
    case("iv / 2 = INTERVAL '12 hours'", &[("iv", "1 day")], True),
    case("iv * 2 = INTERVAL '2 days'", &[("iv", "1 day")], True),
    case("2 * iv = INTERVAL '2 days'", &[("iv", "1 day")], True),
    case("iv / 0 = iv", &[("iv", "1 day")], Raises("22012")),
    case("-iv = INTERVAL '-1 day'", &[("iv", "1 day")], True),
    case(
        "iv = INTERVAL '1 day' + INTERVAL '1 hour'",
        &[("iv", "1 day 01:00:00")],
        True,
    ),
    case("iv IN (INTERVAL '1 day')", &[("iv", "1 day")], True),
    case("ts + NULL > ts", &[("ts", "2026-01-01 00:00:00")], Null),
    // Uuid, bytea and jsonb.
    case(
        "u = '0b8ea0c1-7a5e-4b1f-9c2d-3e4f5a6b7c8d'",
        &[("u", "0b8ea0c1-7a5e-4b1f-9c2d-3e4f5a6b7c8d")],
        True,
    ),
    case(
        "u < 'ffffffff-ffff-ffff-ffff-ffffffffffff'",
        &[("u", "0b8ea0c1-7a5e-4b1f-9c2d-3e4f5a6b7c8d")],
        True,
    ),
    case("by = '\\x00ff'", &[("by", "\\x00ff")], True),
    case("by < '\\x01'", &[("by", "\\x00ff")], True),
    case("by > '\\x00'", &[("by", "\\x00ff")], True),
    case("by = 'ab'", &[("by", "\\x6162")], True),
    case("by = '\\xDEADBEEF'", &[("by", "\\xdeadbeef")], True),
    case("by = '\\x'", &[("by", "\\x")], True),
    case("by = 'a\\000\\\\'", &[("by", "\\x61005c")], True),
    case("j IS NOT NULL", &[("j", "{\"a\": 1}")], True),
    // Typed constants.
    case("n = CAST('1.5' AS numeric)", &[("n", "1.50")], True),
    case("i = CAST('1.5' AS numeric)", &[("i", "1")], False),
    case("i < '1.5'::numeric", &[("i", "1")], True),
    case("CAST(1 AS integer) = CAST(1 AS numeric)", &[], True),
    case("s = text 'x'", &[("s", "x")], True),
    case("s = CAST('x' AS text)", &[("s", "y")], False),
    case("dt = DATE '2026-01-02'", &[("dt", "2026-01-02")], True),
    case("n = CAST(NULL AS numeric)", &[("n", "1")], Null),
    case("CAST('t' AS boolean)", &[], True),
    case("i IN (CAST(1 AS integer), 2)", &[("i", "1")], True),
    case("sm = CAST(-3 AS smallint)", &[("sm", "-3")], True),
    case("i = CAST(-(2) AS integer)", &[("i", "-2")], True),
    case("b = 9000000000::bigint", &[("b", "9000000000")], True),
    case("d = CAST('1.5' AS double precision)", &[("d", "1.5")], True),
    case("s = CAST('ab' AS varchar(8))", &[("s", "ab")], True),
    case(
        "ts = TIMESTAMP '2026-01-02 03:04:05'",
        &[("ts", "2026-01-02 03:04:05")],
        True,
    ),
    case("tm = TIME '03:04:05'", &[("tm", "03:04:05")], True),
    case("iv = CAST('1 day' AS interval)", &[("iv", "1 day")], True),
    case(
        "u = UUID '0b8ea0c1-7a5e-4b1f-9c2d-3e4f5a6b7c8d'",
        &[("u", "0b8ea0c1-7a5e-4b1f-9c2d-3e4f5a6b7c8d")],
        True,
    ),
    case("j = '{\"a\": 1}'::jsonb", &[("j", "{\"a\": 1}")], True),
    case(
        "i = CAST(CAST('7' AS text) AS integer)",
        &[("i", "7")],
        True,
    ),
    case("bo = CAST(true AS boolean)", &[("bo", "false")], False),
    // Constant arrays.
    case(
        "i = ANY(string_to_array(CAST('1,2' AS text), ',')::integer[])",
        &[("i", "2")],
        True,
    ),
    case(
        "i = ANY(string_to_array(CAST('1,2' AS text), ',')::integer[])",
        &[("i", "3")],
        False,
    ),
    case(
        "i = ANY(string_to_array(CAST('1,2' AS text), ',')::integer[])",
        &[],
        Null,
    ),
    case(
        "i = ANY(string_to_array(CAST('1' AS text), ',')::integer[])",
        &[("i", "1")],
        True,
    ),
    case(
        "i = ANY(string_to_array(CAST('' AS text), ',')::integer[])",
        &[("i", "1")],
        False,
    ),
    case(
        "i = ANY(string_to_array(CAST('' AS text), ',')::integer[])",
        &[],
        False,
    ),
    case(
        "i <> ALL(string_to_array(CAST('' AS text), ',')::integer[])",
        &[],
        True,
    ),
    case(
        "i = ANY(string_to_array(CAST(NULL AS text), ',')::integer[])",
        &[("i", "1")],
        Null,
    ),
    case(
        "i <> ALL(string_to_array(CAST(NULL AS text), ',')::integer[])",
        &[("i", "1")],
        Null,
    ),
    case(
        "i <> ALL(string_to_array(CAST('1,2' AS text), ',')::integer[])",
        &[("i", "3")],
        True,
    ),
    case(
        "i <> ALL(string_to_array(CAST('1,2' AS text), ',')::integer[])",
        &[("i", "1")],
        False,
    ),
    case(
        "NOT (i = ANY(string_to_array(CAST('1,2' AS text), ',')::integer[]))",
        &[("i", "3")],
        True,
    ),
    case("i = ANY(ARRAY[1, NULL]::integer[])", &[("i", "1")], True),
    case("i = ANY(ARRAY[1, NULL]::integer[])", &[("i", "2")], Null),
    case("i <> ALL(ARRAY[1, NULL]::integer[])", &[("i", "2")], Null),
    case("i <> ALL(ARRAY[1, NULL]::integer[])", &[("i", "1")], False),
    case(
        "b = ANY('{1,9000000000}'::bigint[])",
        &[("b", "9000000000")],
        True,
    ),
    case(
        "s = ANY(string_to_array(CAST('1,,2' AS text), ','))",
        &[("s", "")],
        True,
    ),
    case(
        "s = ANY(string_to_array(CAST('1,,2' AS text), ','))",
        &[("s", "3")],
        False,
    ),
    case("(CAST('admin' AS text) = 'admin') IS TRUE", &[], True),
    case("(CAST('admin' AS text) = 'user') IS NOT FALSE", &[], False),
    case("NOT (CAST('admin' AS text) = 'user')", &[], True),
    case("(CAST('a' AS text) = 'a') IS NOT NULL", &[], True),
    case("CAST(NULL AS integer) IS NULL", &[], True),
    case(
        "u = 'a0ee-bc99-9c0b4ef8-bb6d-6bb9-bd38-0a11'",
        &[("u", "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11")],
        True,
    ),
    case("ts = 'infinity'", &[("ts", "infinity")], True),
    case("dt > DATE '2026-01-01'", &[("dt", "infinity")], True),
    case(
        "dt = ANY(ARRAY[DATE '5874897-12-31'])",
        &[("dt", "5874897-12-31")],
        True,
    ),
    case(
        "tz < '2026-01-01 00:00:00+00'",
        &[("tz", "-infinity")],
        True,
    ),
    case("ts + INTERVAL '1 day' > ts", &[("ts", "infinity")], False),
    case(
        "tz - tz = INTERVAL '0'",
        &[("tz", "2026-01-01 12:00:00+00")],
        True,
    ),
    case(
        "tm - INTERVAL '1 hour' = '23:30:00'",
        &[("tm", "00:30:00")],
        True,
    ),
    case(
        "dt + INTERVAL '1 day' IS NOT NULL",
        &[("dt", "5874897-01-01")],
        Raises("22008"),
    ),
    // Numerics.
    case("n + m = 3.5", &[("n", "1.25"), ("m", "2.25")], True),
    case("n - m = -1", &[("n", "1.25"), ("m", "2.25")], True),
    case("n * m = 2.8125", &[("n", "1.25"), ("m", "2.25")], True),
    case(
        "n / m = 0.55555555555555555556",
        &[("n", "1.25"), ("m", "2.25")],
        True,
    ),
    case("n / m > 0", &[("n", "1.25"), ("m", "0")], Raises("22012")),
    case(
        "n * m > 0",
        &[("n", "1e100000"), ("m", "1e100000")],
        Raises("22003"),
    ),
    case(
        "n / m > 0",
        &[("n", "9e131071"), ("m", "0.1")],
        Raises("22003"),
    ),
    case("i < n", &[("n", "1.5"), ("i", "1")], True),
    case("n > i", &[("n", "1.5"), ("i", "1")], True),
    case("i + 1 = m", &[("m", "2.0"), ("i", "1")], True),
    case("d < n", &[("n", "1.5"), ("d", "1")], True),
    case("n > d", &[("n", "1.5"), ("d", "1")], True),
    case("d < n", &[("n", "1e400"), ("d", "1")], Raises("22003")),
    case(
        "ts + INTERVAL '1 hour' * n = later",
        &[
            ("n", "1.5"),
            ("ts", "2026-01-01 00:00:00"),
            ("later", "2026-01-01 01:30:00"),
        ],
        True,
    ),
    // Timestamps at the ends of the range.
    case(
        "ts - INTERVAL '1 day' < later",
        &[
            ("ts", "4714-11-24 00:00:00 BC"),
            ("later", "294000-01-01 00:00:00"),
        ],
        Raises("22008"),
    ),
    case(
        "later - ts > INTERVAL '1 day'",
        &[
            ("ts", "4714-11-24 00:00:00 BC"),
            ("later", "294000-01-01 00:00:00"),
        ],
        Raises("22008"),
    ),
    case(
        "ts + INTERVAL '1000 years' > ts",
        &[("ts", "262000-01-01 00:00:00"), ("later", "infinity")],
        True,
    ),
    case(
        "later + INTERVAL '1 day' > ts",
        &[("ts", "262000-01-01 00:00:00"), ("later", "infinity")],
        True,
    ),
    // Enumerated labels, ordered as the type declares them.
    case("e = 'ok'", &[("e", "ok")], True),
    case("e = 'ok'", &[], Null),
    case("e < 'ok'", &[("e", "happy")], False),
    case("e > 'ok'", &[("e", "happy")], True),
    case("e < 'ok'", &[("e", "sad")], True),
    case("e IN ('sad', 'happy')", &[("e", "happy")], True),
];

/// Typed constants whose cast PostgreSQL raises on, each with the SQLSTATE it
/// raises.
const RAISING: &[Case] = &[
    case("sm = CAST(40000 AS smallint)", &[], Raises("22003")),
    case("n = CAST(123.45 AS numeric(3,1))", &[], Raises("22003")),
    case(
        "i = CAST(CAST('NaN' AS numeric) AS integer)",
        &[],
        Raises("0A000"),
    ),
    case(
        "i = CAST(CAST('Infinity' AS numeric) AS integer)",
        &[],
        Raises("0A000"),
    ),
    case(
        "tm = CAST(CAST('infinity' AS interval) AS time)",
        &[],
        Raises("22008"),
    ),
    case(
        "ts = CAST(DATE '5874897-01-01' AS timestamp)",
        &[],
        Raises("22008"),
    ),
    case("i = CAST('\"a\"'::jsonb AS integer)", &[], Raises("22023")),
    case(
        "i = ANY(string_to_array(CAST('1,x' AS text), ',')::integer[])",
        &[],
        Raises("22P02"),
    ),
    case(
        "i = ANY(string_to_array(CAST('1,,2' AS text), ',')::integer[])",
        &[],
        Raises("22P02"),
    ),
];

/// Conditions the VM may leave to PostgreSQL by refusing to compile them, and
/// otherwise answers as PostgreSQL does.
const ROUTED: &[Case] = &[
    case(
        "tz = CAST('2026-01-01 00:00:00+00' AS timestamptz)",
        &[("tz", "2026-01-01 00:00:00+00")],
        True,
    ),
    case("by = CAST('\\x01' AS bytea)", &[("by", "\\x01")], True),
    case("COALESCE(by, X'00') = '\\x00'", &[], Raises("42804")),
    case(
        "CASE WHEN bo THEN by ELSE X'00' END = by",
        &[],
        Raises("42804"),
    ),
    case("dt < DATE 'infinity'", &[("dt", "2026-01-01")], True),
    case("c = 'ab'::text", &[("c", "ab")], True),
    case("i + CAST(1 AS integer) = 2", &[("i", "1")], True),
    case("COALESCE(i, b) = 2", &[("b", "2")], True),
    case("COALESCE(i, b, 7) = 7", &[], True),
    case("n % 0.3 = 0.1", &[("n", "1")], True),
    case("n % 0 = 1", &[("n", "1")], Raises("22012")),
    case("n + i = 2.5", &[("n", "0.5"), ("i", "2")], True),
    case("i + d = 1.5", &[("i", "1"), ("d", "0.5")], True),
    case("i + 0.5 > i", &[("i", "2147483647")], True),
    case("r * '3' = '0.3'", &[("r", "0.1")], True),
    case("i + '1' > i", &[("i", "2147483647")], Raises("22003")),
    case("sm + '1' > sm", &[("sm", "32767")], Raises("22003")),
    case("dt + 1 = '2026-12-16'", &[("dt", "2026-12-15")], True),
    case("dt - 1 < dt", &[("dt", "2026-12-15")], True),
    case("dt - dt = 0", &[("dt", "2026-12-15")], True),
    case(
        "dt + 2147483647 > dt",
        &[("dt", "2026-12-15")],
        Raises("22008"),
    ),
    case(
        "ts = dt",
        &[("ts", "2026-12-15 00:00:00"), ("dt", "2026-12-15")],
        True,
    ),
    case("t < 'b'", &[("t", "a")], True),
    case("j < '{}'", &[("j", "{\"a\": 1}")], False),
    case("lower(s) = 'a'", &[("s", "A")], True),
    case("s || 'x' = 'ax'", &[("s", "a")], True),
    case("i IN (SELECT 1)", &[("i", "1")], True),
    case("(i = 1) = bo", &[("i", "1"), ("bo", "t")], True),
    case("bo = (i = 1)", &[("i", "1"), ("bo", "t")], True),
    case("(i = 1) IN (true)", &[("i", "1")], True),
    case(
        "(i = 1) BETWEEN bo AND bo",
        &[("i", "1"), ("bo", "t")],
        True,
    ),
    case(
        "(i = 1) IS DISTINCT FROM bo",
        &[("i", "1"), ("bo", "t")],
        False,
    ),
    case(
        "bo IS DISTINCT FROM (i = 1)",
        &[("i", "1"), ("bo", "t")],
        False,
    ),
    case("1 IN (1, 2)", &[], True),
    case("1 BETWEEN 0 AND 2", &[], True),
    case("i + 1 IN (SELECT 1)", &[("i", "0")], True),
    case("EXISTS (SELECT 1)", &[], True),
    case("NOT EXISTS (SELECT 1)", &[], False),
    case("i = ANY(ARRAY[b])", &[("i", "1"), ("b", "1")], True),
    case("p IS NULL", &[], True),
    case("COALESCE(i) = 1", &[("i", "1")], True),
    case("COALESCE(i, b) = i", &[("i", "1")], True),
    case("COALESCE(p, p) IS NULL", &[], True),
    case("COALESCE(by, by) = '\\x01'", &[("by", "\\x01")], True),
    case("'a' < 'b'", &[], True),
    case("n % 2 = 1", &[("n", "3")], True),
];

const REFUSED_WHILE_PARSING: &[Case] = &[
    case("\"Amount\" > 1", &[], Raises("42883")),
    case("i = \"ABS\"(-1)", &[("i", "1")], Raises("42883")),
    case("i <=> 1", &[("i", "1")], Raises("42883")),
    case("e LIKE 'o%'", &[("e", "ok")], Raises("42883")),
    case("e = s", &[("e", "ok"), ("s", "ok")], Raises("42883")),
    case("e = 'nope'", &[("e", "ok")], Raises("22P02")),
    case("e IN ('sad', 'nope')", &[("e", "ok")], Raises("22P02")),
    case("i AND bo", &[("i", "1"), ("bo", "t")], Raises("42804")),
    case("bo AND i", &[("i", "1"), ("bo", "t")], Raises("42804")),
    case("i OR bo", &[("i", "1"), ("bo", "t")], Raises("42804")),
    case("bo OR i", &[("i", "1"), ("bo", "f")], Raises("42804")),
    case("NOT i", &[("i", "1")], Raises("42804")),
    case("i IS TRUE", &[("i", "1")], Raises("42804")),
    case("CAST(1 AS integer) IS TRUE", &[], Raises("42804")),
    case(
        "i = 'x' AND bo",
        &[("i", "1"), ("bo", "t")],
        Raises("22P02"),
    ),
    case("i = 'x' OR bo", &[("i", "1"), ("bo", "t")], Raises("22P02")),
    case("i = 1 + 'a'", &[("i", "1")], Raises("22P02")),
    case("i BETWEEN 'x' AND 2", &[("i", "1")], Raises("22P02")),
    case("i BETWEEN 1 AND 'x'", &[("i", "1")], Raises("22P02")),
    case("s = 1 + 2", &[("s", "3")], Raises("42883")),
    case("s + 1 = 2", &[("s", "1")], Raises("42883")),
    case("1 + s = 2", &[("s", "1")], Raises("42883")),
    case("+s = 'a'", &[("s", "a")], Raises("42883")),
    case("-s = 'a'", &[("s", "a")], Raises("42883")),
    case("d % 2 = 1", &[("d", "3")], Raises("42883")),
    case("NULL + NULL = i", &[("i", "1")], Raises("42725")),
    case("-NULL = i", &[("i", "1")], Raises("42725")),
    case("i = INTERVAL '1 day'", &[("i", "1")], Raises("42883")),
    case("iv = INTERVAL 'bogus'", &[("iv", "1 day")], Raises("22007")),
    case(
        "INTERVAL 'bogus' + ts > ts",
        &[("ts", "2026-01-01 00:00:00")],
        Raises("22007"),
    ),
    case(
        "ts + INTERVAL 'bogus' > ts",
        &[("ts", "2026-01-01 00:00:00")],
        Raises("22007"),
    ),
    case(
        "ts - NULL > ts",
        &[("ts", "2026-01-01 00:00:00")],
        Raises("42883"),
    ),
    case("CAST('1' AS text) = i", &[("i", "1")], Raises("42883")),
    case("i IN (CAST('1' AS text))", &[("i", "1")], Raises("42883")),
    case(
        "i BETWEEN CAST('1' AS text) AND 2",
        &[("i", "1")],
        Raises("42883"),
    ),
    case(
        "CAST('1' AS text) IS NOT DISTINCT FROM i",
        &[("i", "1")],
        Raises("42883"),
    ),
    case(
        "i IS NOT DISTINCT FROM CAST('1' AS text)",
        &[("i", "1")],
        Raises("42883"),
    ),
    case("COALESCE(i, b) = 'x'", &[("i", "1")], Raises("22P02")),
    case("COALESCE(i, b) IN ('x')", &[("i", "1")], Raises("22P02")),
    case(
        "COALESCE(i, b) BETWEEN 'a' AND 'b'",
        &[("i", "1")],
        Raises("22P02"),
    ),
    case(
        "COALESCE(i, b) IS DISTINCT FROM 'x'",
        &[("i", "1")],
        Raises("22P02"),
    ),
    case("(i = 1) LIKE 'a'", &[("i", "1")], Raises("42883")),
    case("i LIKE 'a'", &[("i", "1")], Raises("42883")),
    case(
        "s = ANY(CAST(NULL AS integer[]))",
        &[("s", "1")],
        Raises("42883"),
    ),
    case("i = CAST('abc' AS integer)", &[], Raises("22P02")),
    case("dt = DATE 'nope'", &[], Raises("22007")),
    case("j = '\"\\u0000\"'::jsonb", &[], Raises("22P05")),
    case("j = '{'::jsonb", &[], Raises("22P02")),
    case(
        "d = CAST('1e400' AS double precision)",
        &[],
        Raises("22003"),
    ),
    case("n = CAST('1e131072' AS numeric)", &[], Raises("22003")),
    case("dt = DATE '2026-13-01'", &[], Raises("22008")),
    case(
        "ts = TIMESTAMP '294277-01-01 00:00:00'",
        &[],
        Raises("22008"),
    ),
    case(
        "iv = CAST('178956971 years' AS interval)",
        &[],
        Raises("22008"),
    ),
    case(
        "iv = CAST('2147483648 days' AS interval)",
        &[],
        Raises("22015"),
    ),
    case(
        "b = CAST(CAST('t' AS boolean) AS bigint)",
        &[],
        Raises("42846"),
    ),
    case("b > 0 OR ('1' + '2') = 3", &[], Raises("42725")),
    case("b > 0 OR 1 = TRUE", &[], Raises("42883")),
    case("b > 0 OR dt + b > dt", &[], Raises("42883")),
    case(
        "s = 'a' OR (tz > '2024-01-01' AND (NULL + NULL) IS NULL)",
        &[],
        Raises("42725"),
    ),
    case(
        "(timestamptz '2024-01-31 23:00:00+00' IS NOT NULL) OR ((NULL + NULL) IS NULL)",
        &[],
        Raises("42725"),
    ),
    case(
        "(timestamptz '2024-01-31 23:00:00+00' IS NOT NULL) OR (1 = TRUE)",
        &[],
        Raises("42883"),
    ),
    case(
        "(timestamptz '2024-01-31 23:00:00+00' IS NOT NULL) OR (b = 'abc')",
        &[],
        Raises("22P02"),
    ),
    case("b > 0 OR length(b) = 1", &[], Raises("42883")),
    case("b > 0 OR upper(b) = 'A'", &[], Raises("42883")),
    case("b > 0 OR nonexistent_function(b) = 1", &[], Raises("42883")),
    case("b > 0 OR s LIKE 1", &[], Raises("42883")),
    case("b > 0 OR -s = 'a'", &[], Raises("42883")),
    case("b > 0 OR (b, s) = (1, 2)", &[], Raises("42883")),
    case("b > 0 OR b::date IS NULL", &[], Raises("42846")),
    case("b > 0 OR tz + INTERVAL 'x' > tz", &[], Raises("22007")),
    case(
        "CASE WHEN b > 0 THEN 1 ELSE 'x' END = 1",
        &[],
        Raises("22P02"),
    ),
    case("COALESCE(b, 'x') = 1", &[], Raises("22P02")),
    case("COALESCE(b, TRUE) = 1", &[], Raises("42804")),
    case("bo OR b", &[], Raises("42804")),
    case("b > 0 OR b", &[], Raises("42804")),
    case("by = X'DEADBEEF'", &[], Raises("42883")),
    case("by = X''", &[], Raises("42883")),
    case("by > X'00'", &[], Raises("42883")),
    case("X'00' = by", &[], Raises("42883")),
    case("by IN (X'00')", &[], Raises("42883")),
    case("by IN ('\\x00', X'00')", &[], Raises("42883")),
    case("by BETWEEN X'00' AND X'01'", &[], Raises("42883")),
    case("by IS DISTINCT FROM X'00'", &[], Raises("42883")),
    case("COALESCE(by, by) = X'00'", &[], Raises("42883")),
    case("by = ANY(ARRAY[X'00'])", &[], Raises("42883")),
    case("by = CAST(X'00' AS bytea)", &[], Raises("42846")),
    case("i = ANY(CAST(1 AS integer))", &[], Raises("42809")),
    case("i = ALL(CAST(NULL AS integer))", &[], Raises("42809")),
];

/// Conditions PostgreSQL raises on for every row, which the VM does not
/// compile.
const REFUSED: &[Case] = &[
    case("COALESCE(zz, i) = 1", &[("i", "1")], Raises("42703")),
    case("zz = 1", &[], Raises("42703")),
    case("t.zz = 1", &[], Raises("42703")),
    case("x.zz = 1", &[], Raises("42P01")),
    case("zz IN (1)", &[], Raises("42703")),
    case("zz BETWEEN 1 AND 2", &[], Raises("42703")),
    case("zz IS NULL", &[], Raises("42703")),
    case("zz IS NOT NULL", &[], Raises("42703")),
    case("zz IS TRUE", &[], Raises("42703")),
    case("NOT zz", &[], Raises("42703")),
    case("zz = current_setting('app.a')", &[], Raises("42703")),
    case("(b, s) = (1, 2, 3) OR s = 1", &[], Raises("42601")),
    case("s LIKE 'a' ESCAPE s", &[("s", "a")], Raises("22025")),
    case("s LIKE 'a' ESCAPE 'ab'", &[("s", "a")], Raises("22025")),
];

static POOL: LazyLock<Pool> =
    LazyLock::new(|| Pool::from_env(std::env::temp_dir()).expect("the test pool configures"));

/// A fresh database on `lease` holding table `t`.
fn table_t(lease: &Lease) -> TestDatabase<'_> {
    let columns = COLUMNS
        .iter()
        .map(|(name, declared)| format!("{name} {declared}"))
        .collect::<Vec<_>>()
        .join(", ");
    let database = lease.create_database().expect("the database is created");
    database
        .apply(&format!("CREATE TYPE {MOOD}; CREATE TABLE t ({columns});"))
        .expect("table t is created");
    database
}

/// The catalog of a fresh database holding table `t`.
fn database() -> PgDieselDatabase {
    let lease = POOL.lease().expect("a cluster comes free");
    table_t(&lease).read(["public"]).expect("the catalog reads")
}

fn compiled(
    condition: &str,
    database: &PgDieselDatabase,
) -> Result<sql_predicate_vm::Compiled<Postgres>, CompileError> {
    let table = catalog::table_id::<Postgres>(database, "t").expect("table t");
    let expression = Parser::new(&PostgreSqlDialect {})
        .try_with_sql(condition)
        .and_then(|mut parser| parser.parse_expr())
        .expect("the condition parses");
    compile::<Postgres>(&expression, table, database, &PostgreSqlDialect {})
}

fn row(case: &Case, database: &PgDieselDatabase) -> Vec<Value<Postgres>> {
    let table = catalog::table_id::<Postgres>(database, "t").expect("table t");
    let mut row = vec![Value::Null; COLUMNS.len()];
    for (name, text) in case.cells {
        let column = catalog::column_id::<Postgres>(database, table, name).expect("a column");
        let declared = catalog::column_scalar_kind::<Postgres>(database, table, column)
            .and_then(|kind| kind.declared_type())
            .expect("a builtin column");
        row[usize::from(column)] =
            cell_value(text, declared).unwrap_or_else(|error| panic!("{name} = {text}: {error:?}"));
    }
    row
}

/// The SQLSTATE PostgreSQL raises where the VM refuses.
fn sqlstate(refusal: EvaluationRefusal) -> &'static str {
    match refusal {
        EvaluationRefusal::IntegerOverflow { .. }
        | EvaluationRefusal::DecimalOutOfRange { .. }
        | EvaluationRefusal::DecimalOutsideFloatRange
        | EvaluationRefusal::FloatOutOfRange { .. } => "22003",
        EvaluationRefusal::DivisionByZero { .. } => "22012",
        EvaluationRefusal::LikePatternEndsWithEscape => "22025",
        EvaluationRefusal::DatetimeOutOfRange { .. } => "22008",
        other => panic!("no SQLSTATE for {other:?}"),
    }
}

/// What the VM answers for `case`, or the error compiling its condition.
fn vm_answer(
    case: &Case,
    database: &PgDieselDatabase,
    vm: &mut Vm<Postgres>,
) -> Result<Answer, CompileError> {
    let compiled = compiled(case.condition, database)?;
    Ok(match vm.eval(&compiled.program, &row(case, database)[..]) {
        Ok(possible) if possible.is_open() => panic!("{} is open", case.condition),
        Ok(possible) => match possible.tri() {
            Tri::True => True,
            Tri::False => False,
            Tri::Unknown => Null,
        },
        Err(VmError::Refused(refusal)) => Raises(sqlstate(refusal)),
        Err(error) => panic!("{}: {error:?}", case.condition),
    })
}

#[test]
fn a_constant_postgresql_raises_on_fails_compilation_with_its_sqlstate() {
    let database = database();
    let wrong = RAISING
        .iter()
        .filter_map(|case| {
            let Raises(expected) = case.answer else {
                panic!("{} records no SQLSTATE", case.condition);
            };
            match compiled(case.condition, &database) {
                Err(CompileError::ConstantRaises { sqlstate, .. })
                    if sqlstate.as_str() == expected =>
                {
                    None
                }
                Err(error) => Some(format!("{}: {error:?}", case.condition)),
                Ok(_) => Some(format!("{}: compiled", case.condition)),
            }
        })
        .collect::<Vec<_>>();
    assert!(
        wrong.is_empty(),
        "constants raising otherwise than PostgreSQL:\n{}",
        wrong.join("\n")
    );
}

/// A set the condition folds to constants compiles in the program, while a
/// set still reading the session is a caller term.
#[test]
fn only_a_set_reading_the_session_is_a_caller_term() {
    let database = database();
    let folded = compiled(
        "i = ANY(string_to_array(CAST('1,2' AS text), ',')::integer[])",
        &database,
    )
    .expect("a constant set compiles");
    assert_eq!(folded.terms.len(), 0);
    let session = compiled(
        "i = ANY(string_to_array(current_setting('app.orgs'), ',')::integer[])",
        &database,
    )
    .expect("a set read from the session compiles to a term");
    assert_eq!(session.terms.len(), 1);
    assert!(session.terms[0].compares_the_caller());
}

/// The rows a request carries as JSON, read through `jsonb_to_recordset`.
const LINK_ROWS: &str = "jsonb_to_recordset(current_setting('app.link_ids', true)::jsonb) \
                         AS link(namespace_id uuid, id integer)";

/// A column or a row of columns compared with a set of rows the request
/// carries is one caller term over those columns, in the order the row
/// writes them.
#[test]
fn a_comparison_with_a_set_of_rows_is_one_caller_term() {
    let database = database();
    let table = catalog::table_id::<Postgres>(&database, "t").expect("table t");
    let column = |name| catalog::column_id::<Postgres>(&database, table, name).expect(name);
    for (condition, columns) in [
        (
            format!("(u, i) IN (SELECT link.namespace_id, link.id FROM {LINK_ROWS})"),
            vec![column("u"), column("i")],
        ),
        (
            format!("(i, u) IN (SELECT id, namespace_id FROM {LINK_ROWS})"),
            vec![column("i"), column("u")],
        ),
        (
            format!("(u, i) IN (SELECT * FROM {LINK_ROWS})"),
            vec![column("u"), column("i")],
        ),
        (
            "i IN (SELECT link.id FROM \
             jsonb_to_recordset(current_setting('app.link_ids', true)::jsonb) \
             AS link(id integer))"
                .to_string(),
            vec![column("i")],
        ),
    ] {
        let compiled = compiled(&condition, &database).expect(&condition);
        let [term] = compiled.terms.as_slice() else {
            panic!("{condition}: one term");
        };
        assert!(term.compares_the_caller(), "{condition}");
        assert_eq!(term.columns, columns, "{condition}");
    }
}

/// Asserts `condition` is refused or compiles to no term comparing the caller.
fn assert_no_caller_term(condition: &str, database: &PgDieselDatabase) {
    if let Ok(compiled) = compiled(condition, database) {
        assert!(
            compiled
                .terms
                .iter()
                .all(|term| !term.compares_the_caller()),
            "{condition}"
        );
    }
}

/// A subquery whose fields reach past the rows of its call reads the row
/// being matched, so it is no set the request carries.
#[test]
fn a_row_set_reading_the_outer_row_is_no_caller_term() {
    let database = database();
    for condition in [
        format!("(u, i) IN (SELECT link.namespace_id, b FROM {LINK_ROWS})"),
        format!("(u, i) IN (SELECT link.namespace_id, link.id FROM {LINK_ROWS} WHERE link.id = i)"),
        "(u, i) IN (SELECT link.namespace_id, link.id \
         FROM jsonb_to_recordset(j) AS link(namespace_id uuid, id integer))"
            .to_string(),
        format!("(u, i) IN (SELECT link.namespace_id FROM {LINK_ROWS})"),
        format!("(u, i) NOT IN (SELECT link.namespace_id, link.id FROM {LINK_ROWS})"),
    ] {
        assert_no_caller_term(&condition, &database);
    }
}

/// A row set written as more than one plain read of the call's columns, or
/// passing the call a named argument, is no set the request carries.
#[test]
fn a_row_set_beyond_the_plain_read_is_no_caller_term() {
    let database = database();
    for condition in [
        format!(
            "(u, i) IN (SELECT link.namespace_id, link.id FROM {LINK_ROWS} \
             UNION SELECT link.namespace_id, link.id FROM {LINK_ROWS})"
        ),
        format!("(u, i) IN (SELECT link.namespace_id, t.link.id FROM {LINK_ROWS})"),
        format!("(u, i) IN (SELECT link.namespace_id, link.id + 1 FROM {LINK_ROWS})"),
        "(u, i) IN (SELECT link.namespace_id, link.id \
         FROM jsonb_to_recordset(from_json => current_setting('app.link_ids', true)::jsonb) \
         AS link(namespace_id uuid, id integer))"
            .to_string(),
    ] {
        assert_no_caller_term(&condition, &database);
    }
}

/// A row-valued caller comparison or membership subquery takes a term slot
/// like any other, so a fifth term is refused.
#[test]
fn a_row_valued_term_counts_against_the_term_cap() {
    let database = database();
    for fifth in [
        format!("(u, b) IN (SELECT link.namespace_id, link.id FROM {LINK_ROWS})"),
        "(u, b) IN (SELECT resource_namespace_id, resource_id FROM grants \
         WHERE grantee = current_setting('app.user_id', true))"
            .to_string(),
    ] {
        let refused = compiled(
            &format!(
                "i = current_setting('app.a')::integer AND s = current_setting('app.b') \
                 AND t = current_setting('app.c') AND v = current_setting('app.d') \
                 AND {fifth}"
            ),
            &database,
        );
        assert!(
            matches!(&refused, Err(CompileError::MembershipTermRefused(message))
                if message.contains("at most 4 membership terms")),
            "{fifth}: {:?}",
            refused.map(|compiled| compiled.terms)
        );
    }
}

/// A membership subquery comparing its own columns with a set of rows the
/// request carries tracks one relationship, while one reading a second
/// table there tracks two.
#[test]
fn a_membership_subquery_may_compare_the_caller_with_a_set_of_rows() {
    let database = database();
    let served = compiled(
        &format!(
            "i IN (SELECT resource_id FROM grants \
             WHERE resource_namespace_id = 'a18f0000-0000-4000-8000-000000000000' \
             AND (grantee_namespace_id, grantee_id) IN \
             (SELECT link.namespace_id, link.id FROM {LINK_ROWS}))"
        ),
        &database,
    )
    .expect("the caller's rows name no second relationship");
    let [term] = served.terms.as_slice() else {
        panic!("one term");
    };
    assert!(!term.compares_the_caller());

    let refused = compiled(
        "i IN (SELECT resource_id FROM grants \
         WHERE (grantee_namespace_id, grantee_id) IN (SELECT namespace_id, id FROM links))",
        &database,
    );
    assert!(
        matches!(&refused, Err(CompileError::UnsupportedSql(message))
            if message.contains("cannot contain another subquery")),
        "{:?}",
        refused.map(|compiled| compiled.terms)
    );
}

/// A row of columns tested against a membership subquery is one term over
/// those columns, in the order the row writes them, whatever the subquery's
/// condition compares with the caller.
#[test]
fn a_row_valued_membership_subquery_is_one_term_over_its_columns() {
    let database = database();
    let table = catalog::table_id::<Postgres>(&database, "t").expect("table t");
    let column = |name| catalog::column_id::<Postgres>(&database, table, name).expect(name);
    for (condition, columns) in [
        (
            format!(
                "(u, i) IN (SELECT resource_namespace_id, resource_id FROM grants \
                 WHERE (grantee_namespace_id, grantee_id) IN \
                 (SELECT link.namespace_id, link.id FROM {LINK_ROWS}))"
            ),
            vec![column("u"), column("i")],
        ),
        (
            "(i, u) IN (SELECT g.resource_id, g.resource_namespace_id AS namespace FROM grants g \
             WHERE g.grantee = current_setting('app.user_id', true))"
                .to_string(),
            vec![column("i"), column("u")],
        ),
        (
            "(u, i, s) IN (SELECT resource_namespace_id, resource_id, kind FROM grants \
             WHERE grantee = ANY(string_to_array(current_setting('app.subjects', true), ',')))"
                .to_string(),
            vec![column("u"), column("i"), column("s")],
        ),
    ] {
        let compiled = compiled(&condition, &database).expect(&condition);
        let [term] = compiled.terms.as_slice() else {
            panic!("{condition}: one term");
        };
        assert!(!term.compares_the_caller(), "{condition}");
        assert_eq!(term.columns, columns, "{condition}");
    }
}

/// A row-valued membership subquery is bounded as the one-column form is,
/// its projection as wide as the tested row.
#[test]
fn a_row_valued_membership_subquery_keeps_the_membership_bound() {
    let database = database();
    for (condition, refusal) in [
        (
            "i IN (SELECT resource_namespace_id, resource_id FROM grants \
             WHERE grantee = current_setting('app.user_id', true))",
            "exactly one column",
        ),
        (
            "(u, i) IN (SELECT resource_id FROM grants \
             WHERE grantee = current_setting('app.user_id', true))",
            "as many columns as the tested row",
        ),
        (
            "(u, i) IN (SELECT resource_namespace_id, resource_id, kind FROM grants \
             WHERE grantee = current_setting('app.user_id', true))",
            "as many columns as the tested row",
        ),
        (
            "(u, i) IN (SELECT * FROM grants \
             WHERE grantee = current_setting('app.user_id', true))",
            "as many columns as the tested row",
        ),
        (
            "(u, i + 1) IN (SELECT resource_namespace_id, resource_id FROM grants \
             WHERE grantee = current_setting('app.user_id', true))",
            "must test a column of the subscribed table",
        ),
        (
            "(u, i) IN (SELECT resource_namespace_id, resource_id FROM grants \
             WHERE (grantee_namespace_id, grantee_id) IN (SELECT namespace_id, id FROM links))",
            "cannot contain another subquery",
        ),
        (
            "(u, i) NOT IN (SELECT resource_namespace_id, resource_id FROM grants \
             WHERE grantee = current_setting('app.user_id', true))",
            "negated membership subquery",
        ),
    ] {
        let refused = compiled(condition, &database);
        assert!(
            matches!(&refused, Err(CompileError::UnsupportedSql(message))
                if message.contains(refusal)),
            "{condition}: {:?}",
            refused.map(|compiled| compiled.terms)
        );
    }
}

#[test]
fn the_vm_gives_postgresql_answers() {
    let database = database();
    let mut vm = Vm::<Postgres>::new();
    let wrong = CASES
        .iter()
        .filter_map(|case| {
            let answer = vm_answer(case, &database, &mut vm);
            (answer.as_ref() != Ok(&case.answer))
                .then(|| format!("{} over {:?}: {answer:?}", case.condition, case.cells))
        })
        .collect::<Vec<_>>();
    assert!(
        wrong.is_empty(),
        "answers other than PostgreSQL's:\n{}",
        wrong.join("\n")
    );
}

/// A literal PostgreSQL reads by the session's `TimeZone` or `DateStyle`, by
/// the current time, or into a value the VM does not hold, is left to
/// PostgreSQL.
#[test]
fn a_literal_read_by_the_session_or_the_clock_is_left_to_postgresql() {
    let database = database();
    let answered = [
        "dt = 'today'",
        "ts < 'now'",
        "ts > 'tomorrow'",
        "tz = '2026-12-15 12:45:00'",
        "dt = '01/02/2026'",
    ]
    .into_iter()
    .filter_map(|condition| match compiled(condition, &database) {
        Err(CompileError::NotServedInProcess(_)) => None,
        Err(error) => Some(format!("{condition}: {error:?}")),
        Ok(_) => Some(format!("{condition}: compiled")),
    })
    .collect::<Vec<_>>();
    assert!(
        answered.is_empty(),
        "served in process:\n{}",
        answered.join("\n")
    );
}

#[test]
fn a_condition_postgresql_raises_on_for_every_row_is_not_compiled() {
    let database = database();
    let served = REFUSED
        .iter()
        .filter(|case| compiled(case.condition, &database).is_ok())
        .map(|case| case.condition)
        .collect::<Vec<_>>();
    assert!(served.is_empty(), "compiled:\n{}", served.join("\n"));
}

#[test]
fn a_condition_postgresql_refuses_while_parsing_is_refused_with_its_sqlstate() {
    let database = database();
    let wrong = REFUSED_WHILE_PARSING
        .iter()
        .filter_map(|case| {
            let Raises(expected) = case.answer else {
                panic!("{} records no SQLSTATE", case.condition);
            };
            match compiled(case.condition, &database) {
                Err(CompileError::RefusedByEngine {
                    engine: "PostgreSQL",
                    reason,
                }) if reason == format!("SQLSTATE {expected}")
                    || reason.ends_with(&format!(" (SQLSTATE {expected})")) =>
                {
                    None
                }
                Err(error) => Some(format!("{}: {error:?}", case.condition)),
                Ok(_) => Some(format!("{}: compiled", case.condition)),
            }
        })
        .collect::<Vec<_>>();
    assert!(
        wrong.is_empty(),
        "refused otherwise than PostgreSQL:\n{}",
        wrong.join("\n")
    );
}

/// The reason `condition` over `t` of `ddl` is refused with.
fn refusal_reason(ddl: &str, condition: &str) -> String {
    let lease = POOL.lease().expect("a cluster comes free");
    let database = lease.create_database().expect("the database is created");
    database.apply(ddl).expect("the DDL applies");
    let database = database.read(["public"]).expect("the catalog reads");
    match compiled(condition, &database) {
        Err(CompileError::RefusedByEngine {
            engine: "PostgreSQL",
            reason,
        }) => reason,
        Err(error) => panic!("{condition}: {error:?}"),
        Ok(_) => panic!("{condition}: compiled"),
    }
}

#[test]
fn a_table_the_catalog_lacks_is_refused_by_its_column() {
    let condition = Parser::new(&PostgreSqlDialect {})
        .try_with_sql("b > 0")
        .and_then(|mut parser| parser.parse_expr())
        .expect("the condition parses");
    let refused = compile::<Postgres>(&condition, 99, &database(), &PostgreSqlDialect {});
    assert!(matches!(
        refused,
        Err(CompileError::UnknownColumn { table_id: 99, column }) if column == "b"
    ));
}

#[test]
fn a_parse_refusal_names_what_postgresql_rejects() {
    let numbers = "CREATE TABLE t (id INT PRIMARY KEY, n BIGINT, s SMALLINT);";
    let payloads = "CREATE TABLE t (id INT PRIMARY KEY, payload JSON, bin JSONB);";
    for (ddl, condition, reason) in [
        (
            numbers,
            "n = CAST('abc' AS bigint)",
            "invalid input syntax for type bigint: \"abc\" (SQLSTATE 22P02)",
        ),
        (
            numbers,
            "(NULL + NULL) IS NULL",
            "operator is not unique: unknown + unknown (SQLSTATE 42725)",
        ),
        (
            numbers,
            "(- NULL) IS NULL",
            "operator is not unique: - unknown (SQLSTATE 42725)",
        ),
        (
            payloads,
            "payload > '{}'",
            "operator does not exist: json > unknown (SQLSTATE 42883)",
        ),
        (
            payloads,
            "payload = '{}'",
            "operator does not exist: json = unknown (SQLSTATE 42883)",
        ),
        (
            payloads,
            "payload IS NOT DISTINCT FROM '{}'",
            "operator does not exist: json = unknown (SQLSTATE 42883)",
        ),
    ] {
        assert_eq!(refusal_reason(ddl, condition), reason, "{condition}");
    }
}

/// Each reason is the message and SQLSTATE PostgreSQL 18 reports.
#[test]
fn a_raising_constant_carries_the_message_postgresql_reports() {
    let lease = POOL.lease().expect("a cluster comes free");
    let database = table_t(&lease);
    let catalog = database.read(["public"]).expect("the catalog reads");
    let mut connection = database.connect().expect("connects");
    for case in RAISING {
        let Raises(sqlstate) = case.answer else {
            panic!("{} records no SQLSTATE", case.condition);
        };
        let Err(diesel::result::Error::DatabaseError(_, report)) =
            connection.batch_execute(&format!("SELECT ({})::text FROM t", case.condition))
        else {
            panic!("PostgreSQL runs {}", case.condition);
        };
        let Err(CompileError::ConstantRaises { reason, .. }) = compiled(case.condition, &catalog)
        else {
            panic!("{} raises folding no constant", case.condition);
        };
        assert_eq!(
            reason,
            format!("{} (SQLSTATE {sqlstate})", report.message()),
            "{}",
            case.condition
        );
    }
}

/// A reason giving a message gives the one PostgreSQL 18 reports.
#[test]
fn a_parse_refusal_words_its_message_as_postgresql_does() {
    let lease = POOL.lease().expect("a cluster comes free");
    let database = table_t(&lease);
    let catalog = database.read(["public"]).expect("the catalog reads");
    let mut connection = database.connect().expect("connects");
    let wrong = REFUSED_WHILE_PARSING
        .iter()
        .filter_map(|case| {
            let Raises(sqlstate) = case.answer else {
                panic!("{} records no SQLSTATE", case.condition);
            };
            let message = match connection
                .batch_execute(&format!("SELECT ({})::text FROM t", case.condition))
            {
                Err(diesel::result::Error::DatabaseError(_, report)) => {
                    report.message().to_string()
                }
                other => panic!("{}: {other:?}", case.condition),
            };
            let reported = format!("{message} (SQLSTATE {sqlstate})");
            match compiled(case.condition, &catalog) {
                Err(CompileError::RefusedByEngine { reason, .. })
                    if reason == reported || reason == format!("SQLSTATE {sqlstate}") =>
                {
                    None
                }
                Err(error) => Some(format!("{}: {reported}: {error:?}", case.condition)),
                Ok(_) => Some(format!("{}: compiled", case.condition)),
            }
        })
        .collect::<Vec<_>>();
    assert!(
        wrong.is_empty(),
        "worded otherwise than PostgreSQL:\n{}",
        wrong.join("\n")
    );
}

#[test]
fn a_condition_the_vm_leaves_to_postgresql_is_refused_or_answered_alike() {
    let database = database();
    let mut vm = Vm::<Postgres>::new();
    let wrong = ROUTED
        .iter()
        .filter_map(|case| match vm_answer(case, &database, &mut vm) {
            Err(CompileError::UnsupportedSql(_) | CompileError::NotServedInProcess(_)) => None,
            Ok(answer) if answer == case.answer => None,
            other => Some(format!(
                "{} over {:?}: {other:?}",
                case.condition, case.cells
            )),
        })
        .collect::<Vec<_>>();
    assert!(
        wrong.is_empty(),
        "answers other than PostgreSQL's:\n{}",
        wrong.join("\n")
    );
}

/// Measured on PostgreSQL 18: `GROUP BY j` over `1.0`, `1.00`, `2`, `[1.0]`
/// and `[1]` gives three groups.
#[test]
fn a_jsonb_group_key_groups_as_postgresql_groups() {
    use sql_predicate_vm::backend::Backend;
    use sql_values::postgres::PgJsonb;

    let database = database();
    let table = catalog::table_id::<Postgres>(&database, "t").expect("table t");
    let column = catalog::column_id::<Postgres>(&database, table, "j").expect("column j");
    let facts =
        catalog::column_comparison::<Postgres>(&database, table, column).expect("jsonb facts");
    let encoder = <Postgres as Backend>::group_key_encoder(vec![facts]).expect("jsonb groups");
    let key = |text: &str| {
        let document = PgJsonb::parse(text).expect("jsonb");
        encoder
            .encode(&[Value::Jsonb(document)])
            .expect("a group key")
    };
    assert_eq!(key("1.0"), key("1.00"));
    assert_eq!(key("[1.0]"), key("[1]"));
    assert_ne!(key("1.0"), key("2"));
    assert_ne!(key("1"), key("[1]"));
}

#[test]
fn an_array_column_reads_its_innermost_element_kind() {
    let database = database();
    let table = catalog::table_id::<Postgres>(&database, "t").expect("table t");
    let column = |name| catalog::column_id::<Postgres>(&database, table, name).expect("a column");
    assert_eq!(
        catalog::column_array_element_kind::<Postgres>(&database, table, column("a")),
        catalog::column_scalar_kind::<Postgres>(&database, table, column("b")),
    );
    assert!(
        catalog::column_array_element_kind::<Postgres>(&database, table, column("a")).is_some()
    );
    assert_eq!(
        catalog::column_array_element_kind::<Postgres>(&database, table, column("b")),
        None
    );
}

#[test]
fn a_cell_the_row_lacks_leaves_the_answer_open_until_the_rest_decides() {
    let database = database();
    let mut vm = Vm::<Postgres>::new();
    let program = compiled("i = 1 OR bo", &database)
        .expect("compiles")
        .program;
    let without_bo = [Value::Int(2)];
    assert!(vm
        .eval(&program, &without_bo[..])
        .expect("evaluates")
        .is_open());
    let decided = [Value::Int(1)];
    assert_eq!(
        vm.eval(&program, &decided[..]).expect("evaluates").tri(),
        Tri::True
    );
}

/// Caller terms take their slots in the order of their normalized text, so
/// both spellings of one filter compare the same column in each slot.
#[test]
fn caller_terms_take_their_slots_whichever_order_they_are_written() {
    let database = database();
    let slots = |condition: &str| {
        compiled(condition, &database)
            .expect("two caller terms compile")
            .terms
            .into_iter()
            .map(|term| (term.slot, term.columns))
            .collect::<Vec<_>>()
    };
    let written = slots("i = current_setting('app.a')::integer AND s = current_setting('app.b')");
    assert_eq!(written.len(), 2);
    assert_eq!(
        written,
        slots("s = current_setting('app.b') AND i = current_setting('app.a')::integer")
    );
}

#[diesel::declare_sql_function]
extern "SQL" {
    /// The text `condition` answers over the one row of `t` holding `cells`
    /// in `names`, or `raises` and the SQLSTATE it raises.
    #[sql_name = "pg_temp.answer"]
    fn answer(
        names: diesel::sql_types::Array<diesel::sql_types::Text>,
        cells: diesel::sql_types::Array<diesel::sql_types::Text>,
        condition: diesel::sql_types::Text,
    ) -> diesel::sql_types::Nullable<diesel::sql_types::Text>;
}

/// The body of `pg_temp.answer`.
const ANSWER: &str = "CREATE FUNCTION pg_temp.answer(names text[], cells text[], condition text)
    RETURNS text LANGUAGE plpgsql AS $$
    DECLARE
        columns text;
        literals text;
        result text;
    BEGIN
        DELETE FROM t;
        SELECT string_agg(quote_ident(name), ', '), string_agg(quote_literal(cell), ', ')
            INTO columns, literals
            FROM unnest(names, cells) AS pair(name, cell);
        IF columns IS NULL THEN
            INSERT INTO t DEFAULT VALUES;
        ELSE
            EXECUTE format('INSERT INTO t (%s) VALUES (%s)', columns, literals);
        END IF;
        BEGIN
            EXECUTE format('SELECT (%s)::text FROM t', condition) INTO result;
        EXCEPTION WHEN OTHERS THEN
            RETURN 'raises ' || SQLSTATE;
        END;
        RETURN result;
    END
    $$;";

/// Each recorded answer is what PostgreSQL 18 answers.
#[test]
fn recorded_answers_are_postgresql_answers() {
    let lease = POOL.lease().expect("a cluster comes free");
    let database = table_t(&lease);
    let mut connection = database.connect().expect("connects");
    connection
        .batch_execute(&format!("SET TimeZone = 'UTC'; {ANSWER}"))
        .expect("the session is prepared");
    let wrong = CASES
        .iter()
        .chain(ROUTED)
        .chain(RAISING)
        .chain(REFUSED_WHILE_PARSING)
        .chain(REFUSED)
        .filter_map(|case| {
            let (names, cells): (Vec<_>, Vec<_>) = case.cells.iter().copied().unzip();
            let printed = diesel::select(answer(names, cells, case.condition))
                .get_result::<Option<String>>(&mut connection)
                .expect("the answer is read");
            let asked = match printed.as_deref() {
                Some("true") => Ok(True),
                Some("false") => Ok(False),
                None => Ok(Null),
                Some(other) => Err(other
                    .strip_prefix("raises ")
                    .unwrap_or_else(|| panic!("{}: {other}", case.condition))
                    .to_string()),
            };
            let recorded = match case.answer {
                Raises(code) => Err(code.to_string()),
                other => Ok(other),
            };
            (asked != recorded)
                .then(|| format!("{} over {:?}: {asked:?}", case.condition, case.cells))
        })
        .collect::<Vec<_>>();
    assert!(
        wrong.is_empty(),
        "PostgreSQL answers otherwise:\n{}",
        wrong.join("\n")
    );
}
