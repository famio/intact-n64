//! The FPU's arithmetic: IEEE 754 in all four rounding modes, with the VR4300's own ideas of
//! what it leaves to software (denormals and most NaNs).

/// The causes of an exception, as the FCSR's fields order them.
pub const INEXACT: u32 = 1;
pub const UNDERFLOW: u32 = 2;
pub const OVERFLOW: u32 = 4;
pub const DIVISION: u32 = 8;
pub const INVALID: u32 = 16;
/// Not an IEEE exception: the FPU gives up, always with a trap.
pub const UNIMPLEMENTED: u32 = 32;

/// How to round: 0 to the nearest, 1 to zero, 2 up, 3 down.
pub type Mode = u32;

/// What the FCSR has to say about an operation.
#[derive(Clone, Copy)]
pub struct Rules {
    pub mode: Mode,
    /// Whether a result too small becomes 0 (or the least number, as the mode says) instead of
    /// being left to software.
    pub flush: bool,
}

/// A result, and the causes that came up. With `UNIMPLEMENTED` there is no result.
pub type Outcome<T> = (T, u32);

pub trait Float: Copy + PartialOrd {
    const NAN: Self;
    const LEAST: Self;
    const ZERO: Self;
    fn is_nan(self) -> bool;
    fn is_infinite(self) -> bool;
    /// Whether it is a NaN with the top bit of its fraction set: to the VR4300 the signalling
    /// kind, the only one it handles.
    fn signals(self) -> bool;
    fn is_denormal(self) -> bool;
    /// Neither NaN, infinite, denormal nor zero.
    fn is_ordinary(self) -> bool;
    fn negative(self) -> bool;
    fn with_sign(self, negative: bool) -> Self;
    fn next_up(self) -> Self;
    fn next_down(self) -> Self;
    /// The result to the nearest, and which side of it the exact one lies: above where positive.
    fn sum(self, other: Self) -> (Self, f64);
    fn product(self, other: Self) -> (Self, f64);
    fn quotient(self, other: Self) -> (Self, f64);
    fn root(self) -> (Self, f64);
}

macro_rules! common {
    ($float:ty, $nan:expr, $quiet:expr) => {
        const NAN: Self = <$float>::from_bits($nan);
        const LEAST: Self = <$float>::MIN_POSITIVE;
        const ZERO: Self = 0.0;
        #[inline(always)]
        fn is_nan(self) -> bool {
            <$float>::is_nan(self)
        }
        #[inline(always)]
        fn is_infinite(self) -> bool {
            <$float>::is_infinite(self)
        }
        fn signals(self) -> bool {
            <$float>::is_nan(self) && self.to_bits() & $quiet != 0
        }
        #[inline(always)]
        fn is_denormal(self) -> bool {
            <$float>::is_subnormal(self)
        }
        #[inline(always)]
        fn is_ordinary(self) -> bool {
            <$float>::is_normal(self)
        }
        #[inline(always)]
        fn negative(self) -> bool {
            self.is_sign_negative()
        }
        fn with_sign(self, negative: bool) -> Self {
            self.copysign(if negative { -1.0 } else { 1.0 })
        }
        fn next_up(self) -> Self {
            <$float>::next_up(self)
        }
        fn next_down(self) -> Self {
            <$float>::next_down(self)
        }
    };
}

/// What `sum` rounded off a sum of doubles (Knuth's two-sum).
#[inline(always)]
fn lost(a: f64, b: f64, sum: f64) -> f64 {
    let b_part = sum - a;
    (a - (sum - b_part)) + (b - b_part)
}

impl Float for f32 {
    common!(f32, 0x7FBF_FFFF, 0x40_0000);

    // A double holds the product of two singles exactly, and the rest near enough.
    #[inline(always)]
    fn sum(self, other: Self) -> (Self, f64) {
        let (a, b) = (self as f64, other as f64);
        let result = self + other;
        let wide = a + b;
        let off = wide - result as f64;
        (result, if off != 0.0 { off } else { lost(a, b, wide) })
    }

    #[inline(always)]
    fn product(self, other: Self) -> (Self, f64) {
        let result = self * other;
        (result, self as f64 * other as f64 - result as f64)
    }

    #[inline(always)]
    fn quotient(self, other: Self) -> (Self, f64) {
        let result = self / other;
        let rest = self as f64 - result as f64 * other as f64;
        (result, if other < 0.0 { -rest } else { rest })
    }

    #[inline(always)]
    fn root(self) -> (Self, f64) {
        let result = self.sqrt();
        (result, self as f64 - result as f64 * result as f64)
    }
}

/// Doubles below this lose bits of what a multiply-add finds left over, and are scaled up.
const SMALL: f64 = 1e-200;
/// 2^256.
const SCALE: f64 = f64::from_bits((1023 + 256) << 52);

impl Float for f64 {
    common!(f64, 0x7FF7_FFFF_FFFF_FFFF, 1 << 51);

    #[inline(always)]
    fn sum(self, other: Self) -> (Self, f64) {
        let result = self + other;
        (result, lost(self, other, result))
    }

    fn product(self, other: Self) -> (Self, f64) {
        let result = self * other;
        let rest = if result.abs() < SMALL {
            // The lesser factor can take the scale without overflowing.
            let (small, large) =
                if self.abs() < other.abs() { (self, other) } else { (other, self) };
            (small * SCALE).mul_add(large, -(result * SCALE))
        } else {
            self.mul_add(other, -result)
        };
        (result, rest)
    }

    fn quotient(self, other: Self) -> (Self, f64) {
        let result = self / other;
        let rest = if self.abs() < SMALL {
            // As `self` is small, one of the two factors is.
            if result.abs() < other.abs() {
                (result * SCALE).mul_add(-other, self * SCALE)
            } else {
                result.mul_add(-(other * SCALE), self * SCALE)
            }
        } else {
            result.mul_add(-other, self)
        };
        (result, if other < 0.0 { -rest } else { rest })
    }

    fn root(self) -> (Self, f64) {
        let result = self.sqrt();
        let rest = if self < SMALL {
            // 2^128, the scale's root.
            let scaled = result * f64::from_bits((1023 + 128) << 52);
            scaled.mul_add(-scaled, self * SCALE)
        } else {
            result.mul_add(-result, self)
        };
        (result, rest)
    }
}

/// Turns the nearest number into the one the mode asks for. `side` tells where the exact
/// result lies.
#[inline(always)]
fn directed<F: Float>(nearest: F, side: f64, mode: Mode) -> F {
    match mode {
        1 if side < 0.0 && !nearest.negative() => nearest.next_down(),
        1 if side > 0.0 && nearest.negative() => nearest.next_up(),
        2 if side > 0.0 => nearest.next_up(),
        3 if side < 0.0 => nearest.next_down(),
        _ => nearest,
    }
}

/// Rounds the result of a sum, product or quotient of finite numbers that is not exactly 0.
#[inline(always)]
fn finish<F: Float>((nearest, side): (F, f64), rules: Rules) -> Outcome<F> {
    if nearest.is_ordinary() {
        if side == 0.0 {
            return (nearest, 0);
        }
        let result = directed(nearest, side, rules.mode);
        if result.is_ordinary() && result.with_sign(false) > F::LEAST {
            return (result, INEXACT);
        }
        return finish_edge(nearest, side, rules);
    }
    finish_edge(nearest, side, rules)
}

#[cold]
#[inline(never)]
fn finish_edge<F: Float>(nearest: F, side: f64, rules: Rules) -> Outcome<F> {
    if nearest.is_infinite() {
        // Infinity less a finite result is no use for a side; it always lies towards zero.
        let side = if nearest.negative() { 1.0 } else { -1.0 };
        return (directed(nearest, side, rules.mode), OVERFLOW | INEXACT);
    }
    let result = directed(nearest, side, rules.mode);
    if result.is_infinite() {
        return (result, OVERFLOW | INEXACT);
    }
    // What counts is the size before the rounding.
    let size = nearest.with_sign(false);
    let less = if nearest.negative() { side > 0.0 } else { side < 0.0 };
    if size > F::LEAST || size == F::LEAST && !less {
        return (result, if side == 0.0 { 0 } else { INEXACT });
    }
    tiny(nearest.negative(), rules)
}

/// A result below the least normal number.
fn tiny<F: Float>(negative: bool, rules: Rules) -> Outcome<F> {
    if !rules.flush {
        return (F::ZERO, UNIMPLEMENTED);
    }
    let away = if negative { rules.mode == 3 } else { rules.mode == 2 };
    let size = if away { F::LEAST } else { F::ZERO };
    (size.with_sign(negative), UNDERFLOW | INEXACT)
}

/// What the FPU answers to operands it has no arithmetic for: a denormal or a NaN.
fn refused<F: Float>(operands: &[F]) -> Option<Outcome<F>> {
    if operands.iter().any(|x| x.is_denormal() || x.is_nan() && !x.signals()) {
        return Some((F::ZERO, UNIMPLEMENTED));
    }
    operands.iter().any(|x| x.is_nan()).then_some((F::NAN, INVALID))
}

#[inline(always)]
pub fn add<F: Float>(a: F, b: F, rules: Rules) -> Outcome<F> {
    if a.is_ordinary() && b.is_ordinary() {
        let (sum, side) = a.sum(b);
        // Equal numbers cancel out to +0, but to -0 when rounding down.
        if sum == F::ZERO && side == 0.0 {
            return (F::ZERO.with_sign(rules.mode == 3), 0);
        }
        return finish((sum, side), rules);
    }
    add_special(a, b, rules)
}

#[inline(never)]
fn add_special<F: Float>(a: F, b: F, rules: Rules) -> Outcome<F> {
    if let Some(outcome) = refused(&[a, b]) {
        return outcome;
    }
    match (a.is_infinite(), b.is_infinite()) {
        (true, true) if a.negative() != b.negative() => (F::NAN, INVALID),
        (true, _) => (a, 0),
        (_, true) => (b, 0),
        // One of them is a zero.
        _ if a != F::ZERO => (a, 0),
        _ if b != F::ZERO => (b, 0),
        _ if a.negative() == b.negative() => (a, 0),
        _ => (F::ZERO.with_sign(rules.mode == 3), 0),
    }
}

/// A NaN keeps its sign bit here, which does not matter: neither kind lets it through.
#[inline(always)]
pub fn sub<F: Float>(a: F, b: F, rules: Rules) -> Outcome<F> {
    add(a, b.with_sign(!b.negative()), rules)
}

#[inline(always)]
pub fn mul<F: Float>(a: F, b: F, rules: Rules) -> Outcome<F> {
    if a.is_ordinary() && b.is_ordinary() {
        return finish(a.product(b), rules);
    }
    if let Some(outcome) = refused(&[a, b]) {
        return outcome;
    }
    let negative = a.negative() != b.negative();
    if a.is_infinite() || b.is_infinite() {
        if a == F::ZERO || b == F::ZERO {
            return (F::NAN, INVALID);
        }
        return (if a.is_infinite() { a } else { b }.with_sign(negative), 0);
    }
    (F::ZERO.with_sign(negative), 0)
}

#[inline(always)]
pub fn div<F: Float>(a: F, b: F, rules: Rules) -> Outcome<F> {
    if a.is_ordinary() && b.is_ordinary() {
        return finish(a.quotient(b), rules);
    }
    if let Some(outcome) = refused(&[a, b]) {
        return outcome;
    }
    let negative = a.negative() != b.negative();
    match (a.is_infinite(), b.is_infinite()) {
        (true, true) => (F::NAN, INVALID),
        (true, _) => (a.with_sign(negative), 0),
        (_, true) => (F::ZERO.with_sign(negative), 0),
        _ if b != F::ZERO => (F::ZERO.with_sign(negative), 0),
        _ if a == F::ZERO => (F::NAN, INVALID),
        // The quotient is the infinity itself.
        _ => (a.quotient(b).0, DIVISION),
    }
}

#[inline(always)]
pub fn sqrt<F: Float>(a: F, rules: Rules) -> Outcome<F> {
    if let Some(outcome) = refused(&[a]) {
        return outcome;
    }
    if a == F::ZERO {
        return (a, 0);
    }
    if a.negative() {
        return (F::NAN, INVALID);
    }
    if a.is_infinite() {
        return (a, 0);
    }
    finish(a.root(), rules)
}

/// ABS and NEG, which are arithmetic too: they refuse what the others do.
#[inline(always)]
pub fn set_sign<F: Float>(a: F, negative: bool) -> Outcome<F> {
    refused(&[a]).unwrap_or_else(|| (a.with_sign(negative), 0))
}

/// CVT.S.D.
pub fn narrow(a: f64, rules: Rules) -> Outcome<f32> {
    if let Some((_, cause)) = refused(&[a]) {
        return (<f32 as Float>::NAN, cause);
    }
    let nearest = a as f32;
    if a == 0.0 || a.is_infinite() {
        return (nearest, 0);
    }
    finish((nearest, a - nearest as f64), rules)
}

/// CVT.D.S, always exact.
pub fn widen(a: f32) -> Outcome<f64> {
    match refused(&[a]) {
        Some((_, cause)) => (<f64 as Float>::NAN, cause),
        None => (a as f64, 0),
    }
}

pub fn single_of(a: i64, rules: Rules) -> Outcome<f32> {
    let nearest = a as f32;
    // Both are whole, and i128 holds any single an i64 rounds to.
    let side = (a as i128 - nearest as i128) as f64;
    if a == 0 { (0.0, 0) } else { finish((nearest, side), rules) }
}

pub fn double_of(a: i64, rules: Rules) -> Outcome<f64> {
    let nearest = a as f64;
    let side = (a as i128 - nearest as i128) as f64;
    if a == 0 { (0.0, 0) } else { finish((nearest, side), rules) }
}

/// The longs a conversion to floating point takes: the FPU leaves larger ones to software.
pub fn long_fits(a: i64) -> bool {
    (-(1 << 55)..1 << 55).contains(&a)
}

/// Rounds to a whole number. A single goes in as the double it exactly is.
#[inline(always)]
pub fn whole(a: f64, mode: Mode) -> f64 {
    match mode {
        0 => a.round_ties_even(),
        1 => a.trunc(),
        2 => a.ceil(),
        _ => a.floor(),
    }
}

/// To a word, `refuse` being whether the operand is a denormal in its own format.
pub fn to_word(a: f64, refuse: bool, mode: Mode) -> Outcome<i32> {
    let result = whole(a, mode);
    // A NaN is in no range.
    if refuse || !(-2_147_483_648.0..=2_147_483_647.0).contains(&result) {
        return (0, UNIMPLEMENTED);
    }
    (result as i32, if result == a { 0 } else { INEXACT })
}

/// To a long, of 53 bits at most.
pub fn to_long(a: f64, refuse: bool, mode: Mode) -> Outcome<i64> {
    const LIMIT: f64 = (1_i64 << 53) as f64;
    let result = whole(a, mode);
    if refuse || !(result > -LIMIT && result < LIMIT) {
        return (0, UNIMPLEMENTED);
    }
    (result as i64, if result == a { 0 } else { INEXACT })
}

/// A compare's outcome, and its causes. The condition's bits: 0 whether unordered counts as
/// true, 1 whether equal does, 2 whether less does, 3 whether any NaN is an exception.
#[inline(always)]
pub fn compare<F: Float>(a: F, b: F, condition: u32) -> (bool, u32) {
    if a.is_nan() || b.is_nan() {
        let invalid = condition & 8 != 0 || a.signals() || b.signals();
        return (condition & 1 != 0, if invalid { INVALID } else { 0 });
    }
    (condition & 2 != 0 && a == b || condition & 4 != 0 && a < b, 0)
}
