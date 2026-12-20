//! Catalogs parsed from PostgreSQL DDL for one test each.

use sql_traits::structs::ParserDB;
use sqlparser::dialect::PostgreSqlDialect;

/// The catalog `ddl` declares.
pub fn database(ddl: &str) -> ParserDB {
    ParserDB::parse(&PostgreSqlDialect {}, ddl).expect("the DDL parses")
}
