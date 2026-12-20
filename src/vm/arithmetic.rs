//! Arithmetic instructions split out of `vm`.

use super::refusal::{ArithmeticOp, EvaluationRefusal};
use crate::backend::{
    Backend, DecimalQuotientError, IntWidth, NumericWidth, ScalarDecimal as _, Value,
};
use crate::bytecode::ResultWidth;

/// The answer of arithmetic over an absent operand, `None` when both are
/// present. A `Value::Null` operand answers `Value::Null` whatever the other
/// holds. Otherwise a `Value::Missing` one answers `Value::Missing`, since
/// the cell the event did not carry may hold any value.
pub(crate) const fn absent_binary<B: Backend>(a: &Value<B>, b: &Value<B>) -> Option<Value<B>> {
    if a.is_null() || b.is_null() {
        Some(Value::Null)
    } else if a.is_missing() || b.is_missing() {
        Some(Value::Missing)
    } else {
        None
    }
}

/// A decimal result, or the engine's refusal of one past its range.
fn decimal<B: Backend>(
    result: Option<B::Decimal>,
    operation: ArithmeticOp,
) -> Result<Value<B>, EvaluationRefusal> {
    result
        .map(Value::Decimal)
        .ok_or(EvaluationRefusal::DecimalOutOfRange { operation })
}

/// Checked integer arithmetic on the `i64` carrier, at `width` or 64 bits.
///
/// # Errors
///
/// [`EvaluationRefusal::IntegerOverflow`] when the result does not fit.
pub fn checked_integer_binary<B>(
    operation: ArithmeticOp,
    a: i64,
    b: i64,
    width: Option<IntWidth>,
) -> Result<Value<B>, EvaluationRefusal>
where
    B: Backend<Int = i64, Float = f64>,
{
    let computed = match operation {
        ArithmeticOp::Add => a.checked_add(b),
        ArithmeticOp::Subtract => a.checked_sub(b),
        ArithmeticOp::Multiply => a.checked_mul(b),
        ArithmeticOp::Negate => a.checked_neg(),
        // A zero divisor is refused earlier, so `None` is `i64::MIN / -1`.
        ArithmeticOp::Divide => a.checked_div(b),
        // `i64::MIN % -1` is 0 in PostgreSQL, where `checked_rem` would answer `None`.
        ArithmeticOp::Modulo => Some(a.wrapping_rem(b)),
    };
    computed
        .filter(|value| width.is_none_or(|width| width.holds(*value)))
        .map(Value::Int)
        .ok_or(EvaluationRefusal::IntegerOverflow { operation })
}

/// Integer unary `-` on the `i64` carrier, at `width` or 64 bits.
///
/// # Errors
///
/// [`EvaluationRefusal::IntegerOverflow`] when the negation does not fit.
pub fn checked_integer_negate<B>(
    value: i64,
    width: Option<IntWidth>,
) -> Result<Value<B>, EvaluationRefusal>
where
    B: Backend<Int = i64, Float = f64>,
{
    checked_integer_binary(ArithmeticOp::Negate, value, 0, width)
}

/// The integer width of an arithmetic result, `None` for a float or an
/// undeclared one.
fn integer_width(width: ResultWidth) -> Option<IntWidth> {
    width.and_then(NumericWidth::int)
}

/// Add: same-scalar only, an integer beside a float read as a float, and
/// dates, times and intervals as [`super::temporal::add`] moves them.
///
/// # Errors
///
/// The backend's integer overflow, a date or interval PostgreSQL raises on,
/// and [`EvaluationRefusal::OperandKinds`] for any other pair.
pub(crate) fn arithmetic_add<B: Backend>(
    a: Value<B>,
    b: Value<B>,
    width: ResultWidth,
) -> Result<Value<B>, EvaluationRefusal> {
    if let Some(absent) = absent_binary(&a, &b) {
        return Ok(absent);
    }
    Ok(match (a, b) {
        (Value::Int(x), Value::Int(y)) => {
            return B::integer_binary(ArithmeticOp::Add, x, y, integer_width(width))
        }
        (a @ (Value::Int(_) | Value::Float(_)), b @ (Value::Int(_) | Value::Float(_))) => {
            return float_arithmetic::<B>(ArithmeticOp::Add, a, b, width)
        }
        (Value::Decimal(x), Value::Decimal(y)) => decimal(x.checked_sum(&y), ArithmeticOp::Add)?,
        (a, b) => return super::temporal::add(a, b),
    })
}

/// Subtract: as [`arithmetic_add`].
///
/// # Errors
///
/// As [`arithmetic_add`].
pub(crate) fn arithmetic_subtract<B: Backend>(
    a: Value<B>,
    b: Value<B>,
    width: ResultWidth,
) -> Result<Value<B>, EvaluationRefusal> {
    if let Some(absent) = absent_binary(&a, &b) {
        return Ok(absent);
    }
    Ok(match (a, b) {
        (Value::Int(x), Value::Int(y)) => {
            return B::integer_binary(ArithmeticOp::Subtract, x, y, integer_width(width))
        }
        (a @ (Value::Int(_) | Value::Float(_)), b @ (Value::Int(_) | Value::Float(_))) => {
            return float_arithmetic::<B>(ArithmeticOp::Subtract, a, b, width)
        }
        (Value::Decimal(x), Value::Decimal(y)) => {
            decimal(x.checked_difference(&y), ArithmeticOp::Subtract)?
        }
        (a, b) => return super::temporal::subtract(a, b),
    })
}

/// Multiply: as [`arithmetic_add`].
///
/// # Errors
///
/// As [`arithmetic_add`].
pub(crate) fn arithmetic_multiply<B: Backend>(
    a: Value<B>,
    b: Value<B>,
    width: ResultWidth,
) -> Result<Value<B>, EvaluationRefusal> {
    if let Some(absent) = absent_binary(&a, &b) {
        return Ok(absent);
    }
    Ok(match (a, b) {
        (Value::Int(x), Value::Int(y)) => {
            return B::integer_binary(ArithmeticOp::Multiply, x, y, integer_width(width))
        }
        (a @ (Value::Int(_) | Value::Float(_)), b @ (Value::Int(_) | Value::Float(_))) => {
            return float_arithmetic::<B>(ArithmeticOp::Multiply, a, b, width)
        }
        (Value::Decimal(x), Value::Decimal(y)) => {
            decimal(x.checked_product(&y), ArithmeticOp::Multiply)?
        }
        (a, b) => return super::temporal::multiply(a, b),
    })
}

/// Divide: same-scalar only.
///
/// # Errors
///
/// [`EvaluationRefusal::DivisionByZero`] on a zero divisor,
/// [`EvaluationRefusal::IntegerOverflow`] for `i64::MIN / -1`, and
/// [`EvaluationRefusal::OperandKinds`] for a pair it is not computed over.
pub(crate) fn arithmetic_divide<B: Backend>(
    a: Value<B>,
    b: Value<B>,
    width: ResultWidth,
) -> Result<Value<B>, EvaluationRefusal> {
    if let Some(absent) = absent_binary(&a, &b) {
        return Ok(absent);
    }
    match (a, b) {
        (Value::Int(x), Value::Int(y)) => {
            refuse_zero_divisor(&y, ArithmeticOp::Divide)?;
            B::integer_binary(ArithmeticOp::Divide, x, y, integer_width(width))
        }
        (a @ (Value::Int(_) | Value::Float(_)), Value::Float(y)) => {
            refuse_zero_divisor(&y, ArithmeticOp::Divide)?;
            float_arithmetic::<B>(ArithmeticOp::Divide, a, Value::Float(y), width)
        }
        (Value::Float(x), Value::Int(y)) => {
            refuse_zero_divisor(&y, ArithmeticOp::Divide)?;
            float_arithmetic::<B>(ArithmeticOp::Divide, Value::Float(x), Value::Int(y), width)
        }
        // The engine decides zero itself, as PostgreSQL's `NaN / 0` is `NaN`.
        (Value::Decimal(x), Value::Decimal(y)) => match B::decimal_quotient(x, y) {
            Ok(quotient) => Ok(Value::Decimal(quotient)),
            Err(DecimalQuotientError::DivisionByZero) => Err(EvaluationRefusal::DivisionByZero {
                operation: ArithmeticOp::Divide,
            }),
            Err(DecimalQuotientError::OutOfRange) => Err(EvaluationRefusal::DecimalOutOfRange {
                operation: ArithmeticOp::Divide,
            }),
        },
        (a, b) => super::temporal::divide(a, b),
    }
}

/// Modulo: `Int % Int`, same zero rule as division.
///
/// # Errors
///
/// As [`arithmetic_divide`].
pub(crate) fn arithmetic_modulo<B: Backend>(
    a: Value<B>,
    b: Value<B>,
) -> Result<Value<B>, EvaluationRefusal> {
    if let Some(absent) = absent_binary(&a, &b) {
        return Ok(absent);
    }
    match (a, b) {
        (Value::Int(x), Value::Int(y)) => {
            refuse_zero_divisor(&y, ArithmeticOp::Modulo)?;
            B::integer_binary(ArithmeticOp::Modulo, x, y, None)
        }
        _ => Err(EvaluationRefusal::OperandKinds {
            operation: ArithmeticOp::Modulo,
        }),
    }
}

/// `a operation b` over two numbers at least one of which is a float, an
/// integer read as this backend's float, answered by
/// [`Backend::float_arithmetic`].
///
/// # Errors
///
/// [`EvaluationRefusal::OperandKinds`] for an integer this backend does not
/// read as a float, and the backend's own refusal of the result.
fn float_arithmetic<B: Backend>(
    operation: ArithmeticOp,
    a: Value<B>,
    b: Value<B>,
    width: ResultWidth,
) -> Result<Value<B>, EvaluationRefusal> {
    let float = |value: Value<B>| match value {
        Value::Float(float) => Ok(float),
        Value::Int(integer) => widened::<B>(&integer, operation),
        _ => Err(EvaluationRefusal::OperandKinds { operation }),
    };
    B::float_arithmetic(
        operation,
        float(a)?,
        float(b)?,
        width.and_then(NumericWidth::float),
    )
}

/// An integer operand beside a float, read as this backend's float.
///
/// # Errors
///
/// [`EvaluationRefusal::OperandKinds`] where the backend has no such reading.
fn widened<B: Backend>(
    value: &B::Int,
    operation: ArithmeticOp,
) -> Result<B::Float, EvaluationRefusal> {
    B::int_as_float(value).ok_or(EvaluationRefusal::OperandKinds { operation })
}

/// Refuses a zero divisor.
///
/// # Errors
///
/// [`EvaluationRefusal::DivisionByZero`] when `divisor` is zero.
fn refuse_zero_divisor<T>(divisor: &T, operation: ArithmeticOp) -> Result<(), EvaluationRefusal>
where
    T: Clone + PartialEq + core::ops::Sub<Output = T>,
{
    if is_zero_scalar(divisor) {
        Err(EvaluationRefusal::DivisionByZero { operation })
    } else {
        Ok(())
    }
}

/// Negate: a number or an interval.
///
/// # Errors
///
/// The backend's integer overflow, an interval field at its minimum, and
/// [`EvaluationRefusal::OperandKinds`] for anything else.
pub(crate) fn arithmetic_negate<B: Backend>(
    a: Value<B>,
    width: ResultWidth,
) -> Result<Value<B>, EvaluationRefusal> {
    if a.is_absent() {
        return Ok(a);
    }
    Ok(match a {
        Value::Int(x) => return B::integer_negate(x, integer_width(width)),
        Value::Float(x) => Value::Float(-x),
        Value::Decimal(x) => Value::Decimal(-x),
        a => return super::temporal::negate(&a),
    })
}

/// Trait-generic "is zero" check.
///
/// A scalar `x` is zero iff `x - x == x` (holds only for the additive
/// identity of a `Sub<Output = Self> + PartialEq` type). Backend requires
/// both bounds on `Int` / `Float` / `Decimal`, so this specialises cleanly
/// per scalar without a `num_traits::Zero` bound.
pub(crate) fn is_zero_scalar<T>(x: &T) -> bool
where
    T: Clone + PartialEq + core::ops::Sub<Output = T>,
{
    let cleared = x.clone() - x.clone();
    &cleared == x
}
