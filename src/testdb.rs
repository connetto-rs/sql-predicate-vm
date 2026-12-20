//! Catalogs read from PostgreSQL 18 databases leased for one test each.

use pg_diesel::test_support::Pool;
use pg_diesel::PgDieselDatabase;
use std::sync::LazyLock;

static POOL: LazyLock<Pool> =
    LazyLock::new(|| Pool::from_env(std::env::temp_dir()).expect("the test pool configures"));

/// The `public` schema of a fresh database `ddl` was applied to.
pub fn database(ddl: &str) -> PgDieselDatabase {
    database_in(ddl, &["public"])
}

/// `schemas` of a fresh database `ddl` was applied to.
pub fn database_in(ddl: &str, schemas: &[&str]) -> PgDieselDatabase {
    let lease = POOL.lease().expect("a cluster comes free");
    let database = lease.create_database().expect("the database is created");
    database.apply(ddl).expect("the DDL applies");
    database
        .read(schemas.iter().copied())
        .expect("the catalog reads")
}
