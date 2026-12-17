//! A [`Postgres`] cell as the text PostgreSQL's input function reads back as
//! the same value.

use alloc::string::{String, ToString};

use sql_values::postgres::{cast_text, BuiltinType, CastValue, PgBytea};
use sqlstate::{pg, SqlState};

use super::{
    DeclaredType, FloatWidth, IntWidth, Interval, JsonDocument, PgVersion, Postgres, Value,
};

/// Why a cell's text gives no [`Value`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CellValueError {
    /// PostgreSQL's input function for the declared type refuses the text,
    /// raising this SQLSTATE.
    Refused(SqlState),
    /// The VM holds no value of this type for the text, so the cell is read
    /// as text elsewhere.
    Unmodelled(DeclaredType),
}

/// The value PostgreSQL's input function for `declared` reads from `text`,
/// the cell's text output.
///
/// Text and enum labels take the one allocation of their `String`, and
/// `bytea`, `numeric` and `jsonb` the storage of their value.
///
/// # Errors
///
/// [`CellValueError::Refused`] with the SQLSTATE PostgreSQL raises for text
/// its input function refuses, and [`CellValueError::Unmodelled`] for `json`
/// and for a value the VM's payload cannot hold.
pub fn cell_value<V: PgVersion + 'static>(
    text: &str,
    declared: DeclaredType,
) -> Result<Value<Postgres<V>>, CellValueError> {
    let unmodelled = CellValueError::Unmodelled(declared);
    let target = match declared {
        DeclaredType::Text(_) | DeclaredType::Enum => return Ok(Value::String(text.to_string())),
        DeclaredType::Bytes => {
            return PgBytea::parse(text)
                .map(|bytes| Value::Bytes(bytes.into_bytes()))
                .map_err(|_| CellValueError::Refused(pg::INVALID_TEXT_REPRESENTATION));
        }
        DeclaredType::Json => return Err(unmodelled),
        DeclaredType::Bool => BuiltinType::Boolean,
        DeclaredType::Int(IntWidth::Sixteen) => BuiltinType::Smallint,
        DeclaredType::Int(IntWidth::ThirtyTwo) => BuiltinType::Integer,
        DeclaredType::Int(IntWidth::SixtyFour) => BuiltinType::Bigint,
        DeclaredType::Float(FloatWidth::Single) => BuiltinType::Real,
        DeclaredType::Float(FloatWidth::Double) => BuiltinType::DoublePrecision,
        DeclaredType::Decimal => BuiltinType::Numeric(None),
        DeclaredType::Uuid => BuiltinType::Uuid,
        DeclaredType::Date => BuiltinType::Date,
        DeclaredType::Time => BuiltinType::Time(None),
        DeclaredType::Timestamp => BuiltinType::Timestamp(None),
        DeclaredType::TimestampTz => BuiltinType::TimestampTz(None),
        DeclaredType::Interval => {
            BuiltinType::Interval(sql_values::postgres::IntervalTypmod::UNMODIFIED)
        }
        DeclaredType::Jsonb => BuiltinType::Jsonb,
    };
    let value = cast_text(text, target)
        .map_err(|error| error.sqlstate().map_or(unmodelled, CellValueError::Refused))?;
    Ok(match value {
        CastValue::Boolean(flag) => Value::Bool(flag),
        CastValue::Smallint(number) => Value::Int(i64::from(number)),
        CastValue::Integer(number) => Value::Int(i64::from(number)),
        CastValue::Bigint(number) => Value::Int(number),
        CastValue::Float4(number) => Value::Float(f64::from(number.value())),
        CastValue::Float8(number) => Value::Float(number.value()),
        CastValue::Numeric(number) => Value::Decimal(number),
        CastValue::Uuid(uuid) => Value::Uuid(uuid),
        CastValue::Date(date) => Value::Date(date),
        CastValue::Time(time) => Value::Time(time),
        CastValue::Timestamp(stamp) => Value::Timestamp(stamp),
        CastValue::TimestampTz(stamp) => Value::TimestampTz(stamp),
        CastValue::Interval(span) => Value::Interval(Interval::from(span)),
        CastValue::Jsonb(document) => Value::Jsonb(document),
        _ => return Err(unmodelled),
    })
}

/// A present cell as PostgreSQL's text input reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CellText {
    /// SQL `NULL`.
    Null,
    /// The text the column type's input function reads back as the value.
    Text(String),
}

impl CellText {
    /// The text, `None` for `NULL`.
    #[must_use]
    pub fn into_text(self) -> Option<String> {
        match self {
            Self::Null => None,
            Self::Text(text) => Some(text),
        }
    }
}

/// The text PostgreSQL's input function reads back as `value`, or `None` for
/// a cell the row did not carry or one no text reads back as.
#[must_use]
pub fn cell_text<V: PgVersion + 'static>(value: &Value<Postgres<V>>) -> Option<CellText> {
    Some(CellText::Text(match value {
        Value::Missing | Value::Custom(_) => return None,
        Value::Null => return Some(CellText::Null),
        Value::Bool(flag) => if *flag { "true" } else { "false" }.to_string(),
        Value::Int(number) => number.to_string(),
        Value::Float(number) => float_text(*number),
        Value::String(text) => text.clone(),
        Value::Bytes(bytes) => bytea_text(bytes),
        Value::Uuid(uuid) => uuid.to_string(),
        Value::Timestamp(stamp) => stamp.to_string(),
        Value::TimestampTz(stamp) => stamp.to_string(),
        Value::Date(date) => date.to_string(),
        Value::Time(time) => time.to_string(),
        Value::Decimal(decimal) => decimal.to_string(),
        Value::Json(document) => serde_json::to_string(document.json_document()?).ok()?,
        Value::Jsonb(document) => document.to_string(),
        Value::Interval(interval) => interval.to_string(),
    }))
}

/// The array literal `array_in` reads back as `elements`, each element read
/// as [`cell_text`] reads a scalar, or `None` when an element has no such
/// text.
#[must_use]
pub fn array_text<V: PgVersion + 'static>(elements: &[Value<Postgres<V>>]) -> Option<String> {
    let mut literal = String::from("{");
    for (position, element) in elements.iter().enumerate() {
        if position > 0 {
            literal.push(',');
        }
        match cell_text(element)? {
            CellText::Null => literal.push_str("NULL"),
            CellText::Text(value) => {
                literal.push('"');
                for character in value.chars() {
                    if matches!(character, '"' | '\\') {
                        literal.push('\\');
                    }
                    literal.push(character);
                }
                literal.push('"');
            }
        }
    }
    literal.push('}');
    Some(literal)
}

/// `float8in`'s spelling of the three values that have no digits.
fn float_text(number: f64) -> String {
    if number.is_nan() {
        "NaN".to_string()
    } else if number.is_infinite() {
        if number.is_sign_positive() {
            "Infinity"
        } else {
            "-Infinity"
        }
        .to_string()
    } else {
        number.to_string()
    }
}

/// `bytea` in PostgreSQL's hex format.
fn bytea_text(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(2 + bytes.len() * 2);
    out.push_str("\\x");
    for byte in bytes {
        out.push(char::from(HEX[usize::from(byte >> 4)]));
        out.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    out
}

#[cfg(test)]
mod tests {
    use alloc::string::String;
    use alloc::vec;

    use sql_values::postgres::PgNumeric;

    use super::{array_text, cell_text, cell_value, CellText, CellValueError};
    use crate::backend::{
        DeclaredType, FloatWidth, IntWidth, Interval, Postgres, TextWidth, Value,
    };

    fn text(value: &Value<Postgres>) -> Option<CellText> {
        cell_text(value)
    }

    fn spelled(text: &str) -> CellText {
        CellText::Text(text.into())
    }

    #[test]
    fn a_numeric_reads_back_from_its_numeric_out_text() {
        for written in ["NaN", "Infinity", "-Infinity", "-12.3400", "0.0000000001"] {
            let numeric = PgNumeric::parse(written).expect("PostgreSQL reads it");
            let Some(CellText::Text(read)) = text(&Value::Decimal(numeric.clone())) else {
                panic!("{written} has a text");
            };
            assert_eq!(PgNumeric::parse(&read), Ok(numeric), "{written}");
        }
    }

    #[test]
    fn a_float_without_digits_takes_float8in_spelling() {
        assert_eq!(text(&Value::Float(f64::NAN)), Some(spelled("NaN")));
        assert_eq!(
            text(&Value::Float(f64::NEG_INFINITY)),
            Some(spelled("-Infinity"))
        );
    }

    #[test]
    fn bytea_is_hex() {
        assert_eq!(
            text(&Value::Bytes(vec![0, 0xab, 0xff])),
            Some(spelled("\\x00abff"))
        );
    }

    #[test]
    fn null_and_missing_differ() {
        assert_eq!(text(&Value::Null), Some(CellText::Null));
        assert_eq!(text(&Value::Missing), None);
    }

    fn read(text: &str, declared: DeclaredType) -> Result<Value<Postgres>, CellValueError> {
        cell_value(text, declared)
    }

    #[test]
    fn each_modelled_type_reads_postgresql_output_text() {
        let date = sql_values::postgres::parse_date("2026-12-15").expect("a date");
        let time = sql_values::postgres::parse_time("13:45:00.5").expect("a time");
        let stamp =
            sql_values::postgres::parse_timestamp("2026-12-15 13:45:00.5").expect("a timestamp");
        let instant = sql_values::postgres::parse_timestamp_tz("2026-12-15 12:45:00.5+00")
            .expect("a timestamptz");
        let cases: [(&str, DeclaredType, Value<Postgres>); 18] = [
            ("t", DeclaredType::Bool, Value::Bool(true)),
            (
                "-32768",
                DeclaredType::Int(IntWidth::Sixteen),
                Value::Int(-32_768),
            ),
            (
                "-2147483648",
                DeclaredType::Int(IntWidth::ThirtyTwo),
                Value::Int(-2_147_483_648),
            ),
            (
                "-9223372036854775808",
                DeclaredType::Int(IntWidth::SixtyFour),
                Value::Int(i64::MIN),
            ),
            (
                "0.1",
                DeclaredType::Float(FloatWidth::Single),
                Value::Float(f64::from(0.1_f32)),
            ),
            (
                "0.1",
                DeclaredType::Float(FloatWidth::Double),
                Value::Float(0.1),
            ),
            (
                "-12.3400",
                DeclaredType::Decimal,
                Value::Decimal(PgNumeric::parse("-12.3400").expect("a numeric")),
            ),
            (
                "a b ",
                DeclaredType::Text(TextWidth::Varying),
                Value::String("a b ".into()),
            ),
            (
                "ab   ",
                DeclaredType::Text(TextWidth::Fixed),
                Value::String("ab   ".into()),
            ),
            (
                "\\x00abff",
                DeclaredType::Bytes,
                Value::Bytes(vec![0, 0xab, 0xff]),
            ),
            (
                "0b8ea0c1-7a5e-4b1f-9c2d-3e4f5a6b7c8d",
                DeclaredType::Uuid,
                Value::Uuid(sql_values::postgres::PgUuid::from(
                    0x0b8e_a0c1_7a5e_4b1f_9c2d_3e4f_5a6b_7c8d_u128.to_be_bytes(),
                )),
            ),
            ("2026-12-15", DeclaredType::Date, Value::Date(date)),
            ("13:45:00.5", DeclaredType::Time, Value::Time(time)),
            (
                "2026-12-15 13:45:00.5",
                DeclaredType::Timestamp,
                Value::Timestamp(stamp),
            ),
            (
                "2026-12-15 13:45:00.5+01",
                DeclaredType::TimestampTz,
                Value::TimestampTz(instant),
            ),
            (
                "1 day 02:00:00",
                DeclaredType::Interval,
                Value::Interval(Interval::parse("1 day 02:00:00").expect("an interval")),
            ),
            (
                "{\"a\": [1, 2.50]}",
                DeclaredType::Jsonb,
                Value::Jsonb(
                    sql_values::postgres::PgJsonb::parse("{\"a\": [1, 2.50]}").expect("jsonb"),
                ),
            ),
            ("happy", DeclaredType::Enum, Value::String("happy".into())),
        ];
        for (text, declared, expected) in cases {
            assert_eq!(
                read(text, declared).ok(),
                Some(expected),
                "{text} as {declared:?}"
            );
        }
    }

    #[test]
    fn a_float_reads_postgresql_spellings_without_digits() {
        let single = DeclaredType::Float(FloatWidth::Single);
        assert!(matches!(read("NaN", single), Ok(Value::Float(number)) if number.is_nan()));
        assert_eq!(
            read("-Infinity", DeclaredType::Float(FloatWidth::Double)).ok(),
            Some(Value::Float(f64::NEG_INFINITY))
        );
    }

    #[test]
    fn a_read_cell_spells_back_as_the_same_text() {
        for (written, declared) in [
            ("NaN", DeclaredType::Decimal),
            ("\\x00abff", DeclaredType::Bytes),
            ("1e+20", DeclaredType::Float(FloatWidth::Double)),
            ("f", DeclaredType::Bool),
            ("2026-12-15 13:45:00.5+01", DeclaredType::TimestampTz),
            ("-infinity", DeclaredType::TimestampTz),
            ("{\"a\": [1, 2.50]}", DeclaredType::Jsonb),
        ] {
            let value = read(written, declared).expect("PostgreSQL reads it");
            let spelled = cell_text(&value)
                .and_then(CellText::into_text)
                .expect("a text");
            assert_eq!(read(&spelled, declared).ok(), Some(value), "{written}");
        }
    }

    #[test]
    fn a_json_document_spells_as_its_json_text() {
        assert_eq!(
            text(&Value::Json(serde_json::json!({"a": [1, "b"]}))),
            Some(spelled("{\"a\":[1,\"b\"]}"))
        );
    }

    /// Measured on PostgreSQL 18 under `TimeZone` UTC and `DateStyle` ISO.
    #[test]
    fn a_carried_scalar_renders_as_postgresql_prints_it() {
        use crate::backend::ScalarText;

        let rendered = |value: &Value<Postgres>| match value {
            Value::Uuid(uuid) => uuid.scalar_text().into_owned(),
            Value::Timestamp(stamp) => stamp.scalar_text().into_owned(),
            Value::TimestampTz(stamp) => stamp.scalar_text().into_owned(),
            Value::Date(date) => date.scalar_text().into_owned(),
            Value::Time(time) => time.scalar_text().into_owned(),
            other => panic!("{other:?} is no carrier"),
        };
        for (written, declared, printed) in [
            (
                "A0EEBC99-9C0B-4EF8-BB6D-6BB9BD380A11",
                DeclaredType::Uuid,
                "a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11",
            ),
            (
                "0044-03-15 12:00:00 BC",
                DeclaredType::Timestamp,
                "0044-03-15 12:00:00 BC",
            ),
            (
                "2026-12-15 13:45:00.5+01",
                DeclaredType::TimestampTz,
                "2026-12-15 12:45:00.5+00",
            ),
            ("-infinity", DeclaredType::TimestampTz, "-infinity"),
            ("5874897-12-31", DeclaredType::Date, "5874897-12-31"),
            ("infinity", DeclaredType::Date, "infinity"),
            ("24:00:00", DeclaredType::Time, "24:00:00"),
        ] {
            let value = read(written, declared).expect("PostgreSQL reads it");
            assert_eq!(rendered(&value), printed, "{written}");
        }
    }

    #[test]
    fn text_postgresql_refuses_raises_its_sqlstate() {
        use sqlstate::pg;

        let refused = |text, declared| match read(text, declared) {
            Err(CellValueError::Refused(sqlstate)) => sqlstate,
            other => panic!("{text} as {declared:?} read as {other:?}"),
        };
        let thirty_two = DeclaredType::Int(IntWidth::ThirtyTwo);
        assert_eq!(refused("abc", thirty_two), pg::INVALID_TEXT_REPRESENTATION);
        assert_eq!(
            refused("99999999999", thirty_two),
            pg::NUMERIC_VALUE_OUT_OF_RANGE
        );
        assert_eq!(
            refused("32768", DeclaredType::Int(IntWidth::Sixteen)),
            pg::NUMERIC_VALUE_OUT_OF_RANGE
        );
        assert_eq!(
            refused("x", DeclaredType::Bool),
            pg::INVALID_TEXT_REPRESENTATION
        );
        assert_eq!(
            refused("\\x0", DeclaredType::Bytes),
            pg::INVALID_TEXT_REPRESENTATION
        );
        assert_eq!(
            refused("not-a-uuid", DeclaredType::Uuid),
            pg::INVALID_TEXT_REPRESENTATION
        );
        assert_eq!(
            refused("2026-13-40", DeclaredType::Date),
            pg::DATETIME_FIELD_OVERFLOW
        );
        assert_eq!(
            refused("{", DeclaredType::Jsonb),
            pg::INVALID_TEXT_REPRESENTATION
        );
    }

    #[test]
    fn json_leaves_the_cell_to_the_engine() {
        assert_eq!(
            read("{}", DeclaredType::Json),
            Err(CellValueError::Unmodelled(DeclaredType::Json))
        );
    }

    #[test]
    fn infinite_dates_and_timestamps_are_held() {
        assert_eq!(
            read("infinity", DeclaredType::Timestamp),
            Ok(Value::Timestamp(
                sql_values::postgres::PgTimestamp::INFINITY
            ))
        );
        assert_eq!(
            read("-infinity", DeclaredType::Date),
            Ok(Value::Date(sql_values::postgres::PgDate::NEG_INFINITY))
        );
    }

    #[test]
    fn array_elements_are_quoted_and_escaped() {
        let elements: [Value<Postgres>; 3] =
            [Value::String("a\"b\\c".into()), Value::Null, Value::Int(7)];
        assert_eq!(
            array_text(&elements),
            Some(String::from(r#"{"a\"b\\c",NULL,"7"}"#))
        );
        let carried_none: [Value<Postgres>; 1] = [Value::Missing];
        assert_eq!(array_text(&carried_none), None);
    }
}
