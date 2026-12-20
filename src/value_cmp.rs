//! Shared value comparison helpers used by both the VM and the prefilter
//! planner.
//!
//! Centralising these functions ensures identical comparison semantics
//! across every evaluation path (bytecode VM, prefilter pruning).
//!
//! # Same-scalar rule
//!
//! Every comparison here is same-scalar-only. Two [`Value`]s carrying
//! different [`crate::backend::Backend`] scalar variants never compare equal
//! ([`values_equal`] returns `false`) and never compare ordered
//! ([`compare_ordered_values`] returns [`Tri::Unknown`]). The VM MUST NOT
//! coerce `Int` to `Float` or otherwise reinterpret scalars — the compiler
//! is expected to have emitted an explicit cast if the query needed one.
//! See `docs/refactor-cdc-event-handoff.md` gotcha 4 for the rationale.
//!
//! # Ordered-comparison support
//!
//! [`compare_ordered_values`] is defined for the ten scalar variants whose
//! [`Backend`] associated types carry a
//! [`PartialOrd`] bound (`Int`, `Float`, `String`, `Bytes`, `Uuid`,
//! `Timestamp`, `TimestampTz`, `Date`, `Time`, `Decimal`, `Bool`). SQL
//! orders booleans, so `flag > false` is a row rather than an unknown, and
//! the order is the carrier's: integer order where a backend's boolean is
//! an integer. `Json` and `Jsonb` have no order here, and ordered
//! comparison on them collapses to `Tri::Unknown`.
//!
//! # NaN
//!
//! `PartialOrd::partial_cmp` returns `None` on NaN operands, which is the
//! IEEE rule and not the SQL one. It is the default here, and a backend
//! whose engine disagrees overrides it: PostgreSQL orders NaN equal to
//! itself and above every non-NaN value, so both helpers below are only the
//! structural starting point, never the answer. Ask through
//! [`Backend::scalars_equal`] and
//! [`Backend::compare_scalars`].

use crate::backend::{Backend, ComparisonContext, Value};
use crate::vm::refusal::EvaluationRefusal;
use crate::Tri;

/// Structural equality between two same-scalar [`Value`]s: the default a
/// backend inherits from [`Backend::scalars_equal`].
///
/// * Same scalar variant, equal payload -> `true`; unequal payload -> `false`.
/// * Cross-scalar mismatch -> `false`.
/// * Either operand `Missing` or `Null` -> `false` (the VM lifts those to
///   `Tri::Unknown` before asking; this function never returns tri-state).
/// * `Value::Float(NaN)` against anything -> `false`, the IEEE rule.
///   PostgreSQL disagrees, which is why a backend can override it.
///
/// Text is the one scalar whose equality is not its payload's: the rule the
/// compiler resolved says whether case or trailing spaces count. Every
/// other variant compares by payload.
///
/// # Errors
///
/// [`EvaluationRefusal`] when the backend's widening raises rather than
/// answering. Before this was fallible the refusal reached the wildcard
/// arm below and answered `false`, so a pair the engine will not evaluate
/// was reported as a definite no-match.
pub fn structural_equality<B: Backend>(
    comparison: ComparisonContext<'_, B>,
    a: &Value<B>,
    b: &Value<B>,
) -> Result<bool, EvaluationRefusal> {
    if let (Value::String(x), Value::String(y)) = (a, b) {
        return Ok(comparison
            .text
            .unwrap_or(crate::backend::TextRule::EXACT)
            .equal(x.as_ref(), y.as_ref()));
    }
    if let Some(ordering) = B::compare_cross_kind_numeric(a, b)? {
        return Ok(ordering == core::cmp::Ordering::Equal);
    }
    Ok(match (a, b) {
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Int(x), Value::Int(y)) => x == y,
        (Value::Float(x), Value::Float(y)) => x == y,
        (Value::String(x), Value::String(y)) => x == y,
        (Value::Bytes(x), Value::Bytes(y)) => x == y,
        (Value::Uuid(x), Value::Uuid(y)) => x == y,
        (Value::Timestamp(x), Value::Timestamp(y)) => x == y,
        (Value::TimestampTz(x), Value::TimestampTz(y)) => x == y,
        (Value::Date(x), Value::Date(y)) => x == y,
        (Value::Time(x), Value::Time(y)) => x == y,
        (Value::Decimal(x), Value::Decimal(y)) => x == y,
        (Value::Json(x), Value::Json(y)) => x == y,
        (Value::Jsonb(x), Value::Jsonb(y)) => crate::backend::jsonb_payloads_equal::<B>(x, y),
        // A custom pair compares by the value the type's own conversion
        // produced, so two spellings the conversion maps together are equal.
        // Without this arm the wildcard answers `false` and a filter on a
        // custom column registers and then never fires.
        (Value::Custom(x), Value::Custom(y)) => x == y,
        // PostgreSQL's `interval_eq`, so `1 mon` equals `30 days`.
        (Value::Interval(x), Value::Interval(y)) => x.sql_cmp(y) == core::cmp::Ordering::Equal,
        // Missing/Null and cross-scalar pairs are never equal here.
        _ => false,
    })
}

/// Structural ordering between two same-scalar [`Value`]s: the default a
/// backend inherits from [`Backend::compare_scalars`].
///
/// `None` means the pair has no defined order: `Missing`, `Null`, a
/// cross-scalar pair, a variant with no order at all (`Json`, `Jsonb`), or
/// a NaN operand.
///
/// Text read from an enumerated type orders by the type's declared label
/// order, and a value that is no label has no order.
///
/// `Bool` orders `false` below `true`.
pub fn structural_ordering<B: Backend>(
    comparison: ComparisonContext<'_, B>,
    lhs: &Value<B>,
    rhs: &Value<B>,
) -> Result<Option<core::cmp::Ordering>, EvaluationRefusal> {
    if lhs.is_absent() || rhs.is_absent() {
        return Ok(None);
    }
    if let (Value::String(x), Value::String(y)) = (lhs, rhs) {
        if let Some(labels) = comparison.labels() {
            let rank = |label: &str| labels.iter().position(|held| held == label);
            return Ok(rank(x.as_ref())
                .zip(rank(y.as_ref()))
                .map(|(left, right)| left.cmp(&right)));
        }
        return Ok(Some(
            comparison
                .text
                .unwrap_or(crate::backend::TextRule::EXACT)
                .compare(x.as_ref(), y.as_ref()),
        ));
    }
    if let Some(ordering) = B::compare_cross_kind_numeric(lhs, rhs)? {
        return Ok(Some(ordering));
    }
    Ok(match (lhs, rhs) {
        (Value::Bool(x), Value::Bool(y)) => x.partial_cmp(y),
        (Value::Int(x), Value::Int(y)) => x.partial_cmp(y),
        (Value::Float(x), Value::Float(y)) => x.partial_cmp(y),
        (Value::String(x), Value::String(y)) => x.partial_cmp(y),
        (Value::Bytes(x), Value::Bytes(y)) => x.partial_cmp(y),
        (Value::Uuid(x), Value::Uuid(y)) => x.partial_cmp(y),
        (Value::Timestamp(x), Value::Timestamp(y)) => x.partial_cmp(y),
        (Value::TimestampTz(x), Value::TimestampTz(y)) => x.partial_cmp(y),
        (Value::Date(x), Value::Date(y)) => x.partial_cmp(y),
        (Value::Time(x), Value::Time(y)) => x.partial_cmp(y),
        (Value::Decimal(x), Value::Decimal(y)) => x.partial_cmp(y),
        (Value::Interval(x), Value::Interval(y)) => Some(x.sql_cmp(y)),
        // Json / Jsonb have no order here; a cross-scalar mismatch also
        // lands on this arm.
        _ => None,
    })
}

/// Equality as backend `B` answers it for this pair of operands.
///
/// Every evaluation path (VM, prefilter, re-execution maintenance) asks
/// here, so one backend rule serves them all.
pub fn values_equal<B: Backend>(
    comparison: ComparisonContext<'_, B>,
    a: &Value<B>,
    b: &Value<B>,
) -> Result<bool, EvaluationRefusal> {
    B::scalars_equal(comparison, a, b)
}

/// Ordered comparison as backend `B` answers it, lifted to [`Tri`] under a
/// caller predicate on [`core::cmp::Ordering`].
///
/// `Tri::Unknown` whenever the backend reports no defined order.
pub fn compare_ordered_values<B, F>(
    comparison: ComparisonContext<'_, B>,
    lhs: &Value<B>,
    rhs: &Value<B>,
    predicate: F,
) -> Result<Tri, EvaluationRefusal>
where
    B: Backend,
    F: FnOnce(core::cmp::Ordering) -> bool,
{
    Ok(match B::compare_scalars(comparison, lhs, rhs)? {
        Some(ordering) if predicate(ordering) => Tri::True,
        Some(_) => Tri::False,
        None => Tri::Unknown,
    })
}

/// The descriptor the compiler resolves per compared column, and the backend
/// trait that consults it.
#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod comparison_descriptor_tests {
    use crate::backend::{ColumnComparisonOf, Postgres, TextRule};

    fn comparison(ddl: &str, column: &str) -> ColumnComparisonOf<Postgres> {
        let db = crate::testdb::database(ddl);
        let table = crate::catalog::table_id::<crate::backend::Postgres, _>(&db, "t")
            .expect("t is cataloged");
        let column_id =
            crate::catalog::column_id::<Postgres, _>(&db, table, column).expect("the column");
        crate::catalog::column_comparison::<Postgres, _>(&db, table, column_id)
            .expect("the column classifies")
    }

    /// A compiled program persists the kinds of the columns it loads, so the
    /// refinements have to survive the stored form: a `real` column that
    /// reloads as float8 would answer differently after a restart.
    #[test]
    fn a_persisted_kind_round_trips_its_refinements() {
        use crate::backend::{DeclaredType, FloatWidth, ScalarKindOf, TextWidth};

        for kind in [
            DeclaredType::Float(FloatWidth::Single),
            DeclaredType::Float(FloatWidth::Double),
            DeclaredType::Text(TextWidth::Fixed),
            DeclaredType::Text(TextWidth::Varying),
            DeclaredType::Int(crate::backend::IntWidth::SixtyFour),
        ] {
            let stored: ScalarKindOf<Postgres> = kind.into();
            let bytes = postcard::to_allocvec(&stored).expect("the kind serializes");
            assert_eq!(
                postcard::from_bytes::<ScalarKindOf<Postgres>>(&bytes)
                    .expect("the kind deserializes"),
                stored,
                "{kind:?} must reload as itself"
            );
        }
    }

    #[test]
    fn descriptor_refuses_a_nondeterministic_collation() {
        let ci = comparison(
            "CREATE COLLATION ci (provider = icu, locale = 'und-u-ks-level2', \
             deterministic = false); CREATE TABLE t (name TEXT COLLATE ci);",
            "name",
        );
        assert_eq!(
            crate::backend::single_column_rule::<Postgres>(&ci),
            None,
            "a nondeterministic collation folds case in equality itself"
        );
        let plain = comparison("CREATE TABLE t (name TEXT);", "name");
        assert_eq!(
            crate::backend::single_column_rule::<Postgres>(&plain),
            Some(TextRule::EXACT),
            "equality under a deterministic collation is byte equality"
        );
    }

    #[test]
    fn a_comparison_naming_a_slot_the_program_lacks_is_refused() {
        use crate::backend::Value;
        use crate::{bytecode::ComparisonRef, BytecodeProgram, Instruction, Vm};

        // A program carrying no facts, whose comparison names slot 0 anyway:
        // what a truncated or corrupt stored program looks like.
        let program: BytecodeProgram<Postgres> = BytecodeProgram::new(std::vec![
            Instruction::LoadColumn(0),
            Instruction::PushLiteral(Value::Int(1)),
            Instruction::Equal(ComparisonRef::new(Some(0), None)),
        ]);
        let row = [Value::<Postgres>::Int(1)];
        let mut vm: Vm<Postgres> = Vm::new();
        assert_eq!(
            vm.eval(&program, &row[..]),
            Err(crate::VmError::MalformedProgram),
            "a dangling slot must refuse, not compare as though the column had no facts"
        );
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::float_cmp)]
mod tests {
    //! Property-based tests for [`values_equal`] and
    //! [`compare_ordered_values`].
    //!
    //! These two functions underpin every predicate evaluation in subql
    //! (VM, prefilter, dispatch). Their `Missing` / `Null` / NaN /
    //! cross-scalar semantics need to be airtight: divergence between the
    //! VM and the prefilter would let predicates short-circuit incorrectly
    //! on real CDC traffic.
    //!
    //! Properties covered
    //! 1. **Equality is symmetric.** `values_equal(a, b) == values_equal(b, a)`.
    //! 2. **Present-cell reflexivity.** `values_equal(x, x)` is `true` for
    //!    any concrete present scalar `Value`, NaN included: this backend
    //!    is PostgreSQL, which answers `NaN = NaN` true.
    //! 3. **`Missing` and `Null` are not self-equal.**
    //! 4. **Cross-scalar equality is false outside the numeric family.**
    //!    A numeric pair is widened as the engine widens it; nothing else
    //!    coerces.
    //! 5. **Ordered comparison collapses on `Missing` / `Null`.**
    //! 6. **NaN follows PostgreSQL's float order**, above every non-NaN
    //!    value and equal to another NaN, rather than IEEE's no-order.
    //! 7. **Booleans are ordered**, `false` below `true`.
    //! 8. **Ordered comparison collapses on non-numeric cross-scalar
    //!    pairs** and on `Json` / `Jsonb`, which carry no order here.
    //! 9. **Strict + non-strict are consistent.** `<` and `>=` partition
    //!    the `Tri::True` / `Tri::False` outcomes whenever the resolved
    //!    ordering is defined.

    use super::*;
    use crate::backend::Postgres;
    use core::cmp::Ordering;
    use proptest::prelude::*;
    use std::string::{String, ToString};

    /// Strategy producing every `Value<Postgres>` variant the comparison
    /// helpers need to handle, including `Missing`, `Null`, and
    /// `Float(NaN)`. Ranges are small so shrinking produces tractable
    /// counter-examples.
    fn arb_value() -> impl Strategy<Value = Value<Postgres>> {
        prop_oneof![
            1 => Just(Value::Missing),
            1 => Just(Value::Null),
            2 => any::<bool>().prop_map(Value::Bool),
            3 => (-32i64..=32).prop_map(Value::Int),
            3 => prop_oneof![
                Just(f64::NAN),
                Just(f64::INFINITY),
                Just(f64::NEG_INFINITY),
                (-32.0f64..=32.0),
            ].prop_map(Value::Float),
            2 => "[a-c]{0,3}".prop_map(|s: String| Value::String(s)),
            2 => proptest::collection::vec(any::<u8>(), 0..=4).prop_map(Value::Bytes),
        ]
    }

    fn is_present<B: Backend>(v: &Value<B>) -> bool {
        !v.is_absent()
    }

    /// Whether both values are numeric, which is the one cross-scalar
    /// family this backend widens rather than refuses.
    fn numeric_pair(a: &Value<Postgres>, b: &Value<Postgres>) -> bool {
        let numeric =
            |v: &Value<Postgres>| matches!(v, Value::Int(_) | Value::Float(_) | Value::Decimal(_));
        numeric(a) && numeric(b)
    }

    fn is_nan(v: &Value<Postgres>) -> bool {
        matches!(v, Value::Float(f) if f.is_nan())
    }

    proptest! {
        #![proptest_config(ProptestConfig {
            cases: 512,
            ..ProptestConfig::default()
        })]

        /// Equality is symmetric in both arguments.
        #[test]
        fn values_equal_is_symmetric(a in arb_value(), b in arb_value()) {
            prop_assert_eq!(values_equal(ComparisonContext::none(), &a, &b), values_equal(ComparisonContext::none(), &b, &a));
        }

        /// Reflexivity for every present value. NaN is included: PostgreSQL
        /// answers `NaN = NaN` true, so `WHERE value = value` returns the
        /// row.
        #[test]
        fn values_equal_is_reflexive_for_present_values(v in arb_value()) {
            if is_present(&v) {
                prop_assert!(
                    values_equal(ComparisonContext::none(), &v, &v)
                        .expect("reflexivity check: present value cannot refuse"),
                    "present value {:?} not equal to itself",
                    v,
                );
            }
        }

        /// `Missing` and `Null` are never self-equal: those are the shapes
        /// the VM lifts to `Tri::Unknown`. A NaN is not one of them under
        /// this backend.
        #[test]
        fn null_and_missing_are_not_self_equal(v in arb_value()) {
            if !is_present(&v) {
                prop_assert!(
                    !values_equal(ComparisonContext::none(), &v, &v)
                        .expect("absent-value check: missing/null cannot refuse"),
                    "absent value {:?} unexpectedly self-equal",
                    v,
                );
            }
        }

        /// Ordered comparison collapses to `Unknown` whenever either
        /// operand is `Missing` or `Null`.
        #[test]
        fn ordered_cmp_unknown_on_null_or_missing(a in arb_value(), b in arb_value()) {
            if !is_present(&a) || !is_present(&b) {
                let preds: [fn(Ordering) -> bool; 5] = [
                    Ordering::is_lt,
                    Ordering::is_le,
                    Ordering::is_eq,
                    Ordering::is_gt,
                    Ordering::is_ge,
                ];
                for pred in preds {
                    let got = compare_ordered_values(ComparisonContext::none(), &a, &b, pred)
                        .expect("null/missing ordered comparison: cannot refuse");
                    prop_assert_eq!(
                        got,
                        Tri::Unknown,
                        "expected Unknown for missing/null operand, got {:?} for ({:?}, {:?})",
                        got,
                        a,
                        b,
                    );
                }
            }
        }

        /// A NaN is ordered under this backend, not unknown: PostgreSQL puts
        /// it above every non-NaN number and equal to another NaN, so
        /// `a < b` holds exactly when `a` is the non-NaN side.
        ///
        /// That holds across kinds too, and this model used to say
        /// otherwise. Measured on 16.15, `'NaN'::float8 > 1::int` and
        /// `'NaN'::float8 > 1::numeric` are both true, because the engine
        /// widens the other operand to a double and then applies this
        /// order. A pair the backend does not widen at all, a float
        /// against a string say, is still a cross-scalar pair and stays
        /// `Unknown`.
        #[test]
        fn ordered_cmp_follows_postgres_nan_order(a in arb_value(), b in arb_value()) {
            if (is_nan(&a) || is_nan(&b)) && is_present(&a) && is_present(&b) {
            let got = compare_ordered_values(ComparisonContext::none(), &a, &b, Ordering::is_lt)
                .expect("NaN ordering check: cannot refuse for numeric pair");
                let widened = |value: &Value<Postgres>| {
                    matches!(value, Value::Float(_) | Value::Int(_) | Value::Decimal(_))
                };
                let expected = if widened(&a) && widened(&b) {
                    if is_nan(&a) { Tri::False } else { Tri::True }
                } else {
                    Tri::Unknown
                };
                prop_assert_eq!(
                    got,
                    expected,
                    "expected {:?} for ({:?}, {:?}), got {:?}",
                    expected,
                    a,
                    b,
                    got,
                );
            }
        }

        /// Cross-scalar pairs collapse to `Tri::Unknown`: there is no
        /// coercion between scalars, so no order across them either.
        #[test]
        fn ordered_cmp_unknown_on_incomparable(a in arb_value(), b in arb_value()) {
            if !is_present(&a) || !is_present(&b) || is_nan(&a) || is_nan(&b) {
                return Ok(());
            }
            if core::mem::discriminant(&a) != core::mem::discriminant(&b)
                && !numeric_pair(&a, &b)
            {
                let got = compare_ordered_values(ComparisonContext::none(), &a, &b, Ordering::is_lt)
                    .expect("incomparable-pair ordered comparison: cannot refuse");
                prop_assert_eq!(
                    got,
                    Tri::Unknown,
                    "cross-scalar pair ({:?}, {:?}) did not yield Unknown",
                    a,
                    b,
                );
            }
        }

        /// `<` and `>=` partition the `Tri::True`/`Tri::False` space on
        /// defined comparisons: exactly one holds, the other does not.
        /// `Unknown` results are excluded from the assertion (they can be
        /// mutually vacuous).
        #[test]
        fn lt_and_ge_partition_defined_pairs(a in arb_value(), b in arb_value()) {
            let lt = compare_ordered_values(ComparisonContext::none(), &a, &b, Ordering::is_lt)
                .expect("lt partition check: cannot refuse");
            let ge = compare_ordered_values(ComparisonContext::none(), &a, &b, Ordering::is_ge)
                .expect("ge partition check: cannot refuse");
            if lt != Tri::Unknown && ge != Tri::Unknown {
                prop_assert_ne!(lt, ge, "`<` and `>=` agreed on ({:?}, {:?})", a, b);
            }
        }
    }

    /// Sanity check: cross-scalar equality on hand-picked concrete values
    /// returns `false` (no coercion).
    #[test]
    fn cross_scalar_equality_is_false_outside_the_numeric_family() {
        let int_one = Value::<Postgres>::Int(1);

        // A numeric pair is compared under the backend's widening, which
        // is what the engine does: `1 = 1.0` is a row.
        let float_one = Value::<Postgres>::Float(1.0);
        assert!(values_equal(ComparisonContext::none(), &int_one, &float_one).unwrap());
        assert!(values_equal(ComparisonContext::none(), &float_one, &int_one).unwrap());

        // Outside it, nothing coerces: PostgreSQL has no operator for this
        // pair, so there is nothing to reproduce.
        let str_one = Value::<Postgres>::String("1".to_string());
        assert!(!values_equal(ComparisonContext::none(), &int_one, &str_one).unwrap());
    }

    /// Ordered comparison on `Bool` follows SQL's boolean order rather
    /// than the absent `PartialOrd` bound on `Backend::Bool`.
    #[test]
    fn bool_ordered_comparison_puts_false_below_true() {
        let f = Value::<Postgres>::Bool(false);
        let t = Value::<Postgres>::Bool(true);
        assert_eq!(
            compare_ordered_values(ComparisonContext::none(), &f, &t, Ordering::is_lt).unwrap(),
            Tri::True
        );
        assert_eq!(
            compare_ordered_values(ComparisonContext::none(), &t, &f, Ordering::is_lt).unwrap(),
            Tri::False
        );
        assert_eq!(
            compare_ordered_values(ComparisonContext::none(), &t, &t, Ordering::is_le).unwrap(),
            Tri::True
        );
    }

    /// `Bytes` scalars compare by lexicographic byte order (matches
    /// `Vec<u8>::cmp`).
    #[test]
    fn bytes_ordered_comparison_is_lexicographic() {
        let a = Value::<Postgres>::Bytes(vec![0, 1, 2]);
        let b = Value::<Postgres>::Bytes(vec![0, 1, 3]);
        assert_eq!(
            compare_ordered_values(ComparisonContext::none(), &a, &b, Ordering::is_lt).unwrap(),
            Tri::True
        );
        assert_eq!(
            compare_ordered_values(ComparisonContext::none(), &b, &a, Ordering::is_lt).unwrap(),
            Tri::False
        );
    }
}
