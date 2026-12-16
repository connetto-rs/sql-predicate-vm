//! PostgreSQL's date and time input functions answering `chrono`, for the
//! engines that carry dates and times as `chrono` values.
//!
//! A PostgreSQL value `chrono` does not carry, an infinity, 24:00:00 or a
//! year past 262142, reads as `None`.

use chrono::{DateTime, NaiveDate, NaiveDateTime, NaiveTime, Utc};
use sql_values::postgres::{PgDate, PgTime, PgTimestamp, PgTimestampTz};

/// Microseconds from the Unix epoch to PostgreSQL's, 2000-01-01.
const PG_EPOCH_UNIX_MICROS: i64 = 946_684_800_000_000;
/// `NaiveDate::num_days_from_ce` of 2000-01-01.
const PG_EPOCH_DAYS_FROM_CE: i32 = 730_120;

/// A `timestamp` as `chrono` carries it.
fn timestamp_from_pg(timestamp: PgTimestamp) -> Option<NaiveDateTime> {
    if !timestamp.is_finite() {
        return None;
    }
    let unix = timestamp.pg_micros().checked_add(PG_EPOCH_UNIX_MICROS)?;
    DateTime::from_timestamp_micros(unix).map(|instant| instant.naive_utc())
}

/// A `timestamptz` as `chrono` carries it.
fn timestamp_tz_from_pg(timestamp: PgTimestampTz) -> Option<DateTime<Utc>> {
    if !timestamp.is_finite() {
        return None;
    }
    let unix = timestamp.pg_micros().checked_add(PG_EPOCH_UNIX_MICROS)?;
    DateTime::from_timestamp_micros(unix)
}

/// A `date` as `chrono` carries it.
fn date_from_pg(date: PgDate) -> Option<NaiveDate> {
    if !date.is_finite() {
        return None;
    }
    NaiveDate::from_num_days_from_ce_opt(date.pg_days().checked_add(PG_EPOCH_DAYS_FROM_CE)?)
}

/// A `time` as `chrono` carries it.
fn time_from_pg(time: PgTime) -> Option<NaiveTime> {
    let micros = time.micros();
    let seconds = u32::try_from(micros / 1_000_000).ok()?;
    let nanoseconds = u32::try_from(micros % 1_000_000).ok()? * 1_000;
    NaiveTime::from_num_seconds_from_midnight_opt(seconds, nanoseconds)
}

/// PostgreSQL's `timestamp` input, as `chrono` carries it.
#[must_use]
pub fn parse_timestamp(text: &str) -> Option<NaiveDateTime> {
    sql_values::postgres::parse_timestamp(text).and_then(timestamp_from_pg)
}

/// PostgreSQL's `timestamptz` input, as `chrono` carries it.
#[must_use]
pub fn parse_timestamp_tz(text: &str) -> Option<DateTime<Utc>> {
    sql_values::postgres::parse_timestamp_tz(text).and_then(timestamp_tz_from_pg)
}

/// PostgreSQL's `date` input, as `chrono` carries it.
#[must_use]
pub fn parse_date(text: &str) -> Option<NaiveDate> {
    sql_values::postgres::parse_date(text).and_then(date_from_pg)
}

/// PostgreSQL's `time` input, as `chrono` carries it.
#[must_use]
pub fn parse_time(text: &str) -> Option<NaiveTime> {
    sql_values::postgres::parse_time(text).and_then(time_from_pg)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::{
        date_from_pg, parse_date, parse_time, parse_timestamp, parse_timestamp_tz,
        timestamp_from_pg, timestamp_tz_from_pg,
    };
    use alloc::string::ToString;
    use sql_values::postgres::{PgDate, PgTimestamp, PgTimestampTz};

    #[test]
    fn a_value_reads_as_postgresql_reads_it() {
        for text in [
            "2000-01-01 00:00:00",
            "1999-12-31 23:59:59.999999",
            "0044-03-15 12:00:00",
        ] {
            assert_eq!(parse_timestamp(text).unwrap().to_string(), text);
        }
        assert_eq!(
            parse_timestamp_tz("1999-12-31 23:59:59.999999+00")
                .unwrap()
                .to_rfc3339(),
            "1999-12-31T23:59:59.999999+00:00"
        );
        assert_eq!(parse_date("1999-12-31").unwrap().to_string(), "1999-12-31");
        assert_eq!(
            parse_timestamp_tz("2024-01-02 03:04:05+02")
                .unwrap()
                .to_rfc3339(),
            "2024-01-02T01:04:05+00:00"
        );
    }

    #[test]
    fn values_chrono_lacks_read_as_none() {
        assert_eq!(parse_timestamp("infinity"), None);
        assert_eq!(timestamp_from_pg(PgTimestamp::NEG_INFINITY), None);
        assert_eq!(timestamp_tz_from_pg(PgTimestampTz::INFINITY), None);
        assert_eq!(date_from_pg(PgDate::INFINITY), None);
        assert_eq!(parse_time("24:00:00"), None);
        assert_eq!(parse_timestamp("294276-12-31 23:59:59"), None);
    }
}
