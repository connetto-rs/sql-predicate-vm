//! What an evaluation refuses.

/// Which arithmetic operation failed, as the statement spelled it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArithmeticOp {
    /// `+`
    Add,
    /// `-`, binary
    Subtract,
    /// `*`
    Multiply,
    /// `-`, unary
    Negate,
    /// `/`
    Divide,
    /// `%`
    Modulo,
}

/// An evaluation the target engine refuses to answer.
///
/// Not a `Value::Null`: null composes through `OR` and would turn a refused
/// evaluation into a silent no-match, which is the divergence this removes.
/// Reported per subscription alongside the notifications instead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum EvaluationRefusal {
    /// The result does not fit the integer type.
    IntegerOverflow {
        /// The operation whose result did not fit.
        operation: ArithmeticOp,
    },
    /// The divisor of `/` or `%` is zero.
    DivisionByZero {
        /// The operator whose divisor was zero.
        operation: ArithmeticOp,
    },
    /// A `LIKE` pattern's last character is the escape character, so it
    /// escapes nothing, and the matcher reached it with input still to
    /// read. Measured: PostgreSQL raises exactly there, and answers false
    /// when the input ran out first, which is a no-match rather than this.
    LikePatternEndsWithEscape,
    /// A decimal result leaves the engine's decimal range, where PostgreSQL
    /// raises `value overflows numeric format`.
    DecimalOutOfRange {
        /// The operation whose result did not fit.
        operation: ArithmeticOp,
    },
    /// An exact operand compared against a float does not fit `double
    /// precision`, as in `1e309::numeric > 1.5::float8`.
    DecimalOutsideFloatRange,
    /// A float result leaves its type's range from finite operands, or a
    /// product or quotient of nonzero operands rounds to zero.
    FloatOutOfRange {
        /// The operation whose result left the range.
        operation: ArithmeticOp,
    },
    /// The operands are kinds the operation is not computed over in process,
    /// which only a cell contradicting its column's declared type reaches.
    OperandKinds {
        /// The operation over the operands.
        operation: ArithmeticOp,
    },
    /// A date, time or interval result leaves its type's range, or adds an
    /// infinite interval to a time, and PostgreSQL raises `timestamp out of
    /// range`, `interval out of range` or the time's own refusal.
    DatetimeOutOfRange {
        /// The operation whose result left the range.
        operation: ArithmeticOp,
    },
}
