# sql-predicate-vm

[![CI](https://github.com/connetto-rs/sql-predicate-vm/actions/workflows/ci.yml/badge.svg)](https://github.com/connetto-rs/sql-predicate-vm/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](https://github.com/connetto-rs/sql-predicate-vm/blob/main/LICENSE)

Compile a SQL condition over one table of a PostgreSQL catalog once, then evaluate it against each row with PostgreSQL's comparison rules. A row is anything implementing [`Row`], and a cell it does not carry leaves the answer open rather than false.

```rust
use pg_diesel::test_support::Pool;
use sql_predicate_vm::backend::{Postgres, Value};
use sql_predicate_vm::{catalog, compile, Tri, Vm};
use sqlparser::dialect::PostgreSqlDialect;
use sqlparser::parser::Parser;

let pool = Pool::from_env(std::env::temp_dir()).unwrap();
let lease = pool.lease().unwrap();
let notes = lease.create_database().unwrap();
notes
    .apply("CREATE TABLE notes (id INT PRIMARY KEY, owner TEXT, words INT);")
    .unwrap();
let database = notes.read(["public"]).unwrap();
let table = catalog::table_id::<Postgres>(&database, "notes").unwrap();
let condition = Parser::new(&PostgreSqlDialect {})
    .try_with_sql("owner = 'ada' AND words > 10")
    .unwrap()
    .parse_expr()
    .unwrap();
let compiled = compile::<Postgres>(&condition, table, &database, &PostgreSqlDialect {}).unwrap();

let mut vm = Vm::<Postgres>::new();
let row = [Value::Int(1), Value::String("ada".into()), Value::Int(12)];
assert_eq!(vm.eval(&compiled.program, &row[..]).unwrap().tri(), Tri::True);

let partial = [Value::Int(1), Value::String("ada".into())];
assert!(vm.eval(&compiled.program, &partial[..]).unwrap().is_open());
```
