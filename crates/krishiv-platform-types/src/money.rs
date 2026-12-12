// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv authors
//! Money and credit types: every quantity is an integer, a price is one exact decimal, and nothing on the
//! cost path is floating point.
//!
//! - [`MicroCredits`]: credits in millionths, the ledger's billed compute unit.
//! - [`MilliCreditsPerHour`]: a size's weight (XS is 1,000).
//! - [`CreditMsMilli`]: running milliseconds times a weight, the exact compute sum. It is divided into
//!   micro-credits **once**, at the daily close, rounded half to even ([`CreditMsMilli::to_micro_credits`]).
//! - [`Currency`] and [`Cents`]: an amount in a currency's minor unit; amounts of two currencies never mix.
//! - [`UnitPrice`]: a price in USD per priced unit, within the ledger's `numeric(20,12)`; a decimal string in JSON.
//!
//! Arithmetic is checked: an overflow is [`MoneyError::Overflow`], never a wrap or a panic. No `as` cast is used
//! here (`clippy::as_conversions` is denied in this module), so no conversion truncates silently.

#![deny(clippy::as_conversions)]

use std::fmt;
use std::str::FromStr;

use rust_decimal::Decimal;
use serde::de::{self, Deserializer, Visitor};
use serde::{Deserialize, Serialize, Serializer};

/// Micro-credits in one credit.
pub const MICRO_CREDITS_PER_CREDIT: i64 = 1_000_000;

/// Credit-ms-milli in one credit: 1,000 milli-credits an hour times 3,600,000 ms.
pub const CREDIT_MS_MILLI_PER_CREDIT: i128 = 3_600_000_000;

/// Credit-ms-milli in one micro-credit, the divisor of the daily close.
pub const CREDIT_MS_MILLI_PER_MICRO_CREDIT: i128 = 3_600;

/// Most digits after the point a [`UnitPrice`] may carry (`numeric(20,12)`).
pub const UNIT_PRICE_MAX_SCALE: u32 = 12;

/// Most digits before the point a [`UnitPrice`] may carry (`numeric(20,12)`: 20 − 12).
pub const UNIT_PRICE_MAX_INTEGER_DIGITS: u32 = 8;

/// The longest unit price text read (sign, point and zeros included): a valid price has at most 22 characters
/// before trailing zeros, and the decimal parser recurses once per character, so a longer text never reaches it.
pub const UNIT_PRICE_MAX_TEXT: usize = 40;

/// How much of a refused text an error keeps: a megabyte body must not make a megabyte message or log line.
const SHOWN_MAX_CHARS: usize = 32;

/// `text` as an error names it: whole when short, else its first [`SHOWN_MAX_CHARS`] characters and `…`.
fn shown(text: &str) -> String {
    match text.char_indices().nth(SHOWN_MAX_CHARS) {
        Some((cut, _)) => format!("{}…", &text[..cut]),
        None => text.to_owned(),
    }
}

/// Why a money value or a sum of them was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MoneyError {
    /// A sum, product or conversion does not fit its integer type.
    #[error("money arithmetic overflowed")]
    Overflow,
    /// Two amounts of different currencies were combined.
    #[error("currency mismatch: {left} and {right}")]
    CurrencyMismatch {
        /// The left operand's currency.
        left: Currency,
        /// The right operand's currency.
        right: Currency,
    },
    /// A currency code is not three upper-case ASCII letters (ISO 4217 form).
    #[error("not a currency code (three upper-case letters): {0:?}")]
    Currency(String),
    /// A weight is negative.
    #[error("a weight is a whole, non-negative number of milli-credits an hour, not {0}")]
    NegativeWeight(i64),
    /// A running time is negative.
    #[error("a running time is non-negative milliseconds, not {0}")]
    NegativeDuration(i64),
    /// A divisor of priced units is zero or negative.
    #[error("units per priced unit must be positive, not {0}")]
    NonPositiveUnits(i64),
    /// A credit amount is not a decimal string with at most six places (`"12.500000"`).
    #[error("not a credit amount with at most six decimal places: {0:?}")]
    CreditsSyntax(String),
    /// A unit price is not a decimal number.
    #[error("not a decimal unit price: {0:?}")]
    UnitPriceSyntax(String),
    /// A unit price is negative.
    #[error("a unit price may not be negative, not {0}")]
    NegativeUnitPrice(String),
    /// A unit price has more digits than `numeric(20,12)` holds.
    #[error("a unit price has at most 8 digits before and 12 after the point: {0}")]
    UnitPriceRange(String),
}

/// Divides `numerator` by a positive `denominator`, rounding half to even, and returns the quotient with the
/// residue (`numerator − quotient × denominator`, at most half the denominator in size).
fn div_round_half_even(numerator: i128, denominator: i128) -> Result<(i128, i128), MoneyError> {
    if denominator <= 0 {
        return Err(MoneyError::Overflow);
    }
    let floor = numerator.div_euclid(denominator);
    let rest = numerator.rem_euclid(denominator);
    // `rest` is in [0, denominator), so `denominator - rest` cannot overflow.
    let above = denominator - rest;
    let quotient = if rest > above || (rest == above && floor.rem_euclid(2) == 1) {
        floor.checked_add(1).ok_or(MoneyError::Overflow)?
    } else {
        floor
    };
    let residue = quotient
        .checked_mul(denominator)
        .and_then(|product| numerator.checked_sub(product))
        .ok_or(MoneyError::Overflow)?;
    Ok((quotient, residue))
}

/// Credits in millionths: the billed unit of compute and of every credit balance.
///
/// In JSON a decimal string with six places (`"12.500000"`), so a client reading a 64-bit amount loses no
/// digits; a JSON number is refused.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MicroCredits(i64);

impl MicroCredits {
    /// No credits.
    pub const ZERO: Self = Self(0);

    /// The amount of micro-credits given (negative for a downward adjustment).
    #[must_use]
    pub const fn new(micro: i64) -> Self {
        Self(micro)
    }

    /// Whole credits, refused when they do not fit.
    ///
    /// # Errors
    /// [`MoneyError::Overflow`] above about 9.2 trillion credits.
    pub fn from_credits(credits: i64) -> Result<Self, MoneyError> {
        credits
            .checked_mul(MICRO_CREDITS_PER_CREDIT)
            .map(Self)
            .ok_or(MoneyError::Overflow)
    }

    /// The micro-credits.
    #[must_use]
    pub const fn get(self) -> i64 {
        self.0
    }

    /// `self + other`.
    ///
    /// # Errors
    /// [`MoneyError::Overflow`].
    pub fn checked_add(self, other: Self) -> Result<Self, MoneyError> {
        self.0
            .checked_add(other.0)
            .map(Self)
            .ok_or(MoneyError::Overflow)
    }

    /// `self − other`.
    ///
    /// # Errors
    /// [`MoneyError::Overflow`].
    pub fn checked_sub(self, other: Self) -> Result<Self, MoneyError> {
        self.0
            .checked_sub(other.0)
            .map(Self)
            .ok_or(MoneyError::Overflow)
    }

    /// The sum of `items`.
    ///
    /// # Errors
    /// [`MoneyError::Overflow`] when a partial sum does not fit.
    pub fn try_sum<I: IntoIterator<Item = Self>>(items: I) -> Result<Self, MoneyError> {
        items.into_iter().try_fold(Self::ZERO, Self::checked_add)
    }
}

/// Credits with six decimals, the form of a decimal string in JSON (`"12.500000"`, `"-0.000001"`).
impl fmt::Display for MicroCredits {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let sign = if self.0 < 0 { "-" } else { "" };
        let magnitude = self.0.unsigned_abs();
        let per = MICRO_CREDITS_PER_CREDIT.unsigned_abs();
        write!(f, "{sign}{}.{:06}", magnitude / per, magnitude % per)
    }
}

/// Reads `-`? digits (`.` and one to six digits)?, exactly: no `+`, no exponent, no seventh place (refused, never
/// rounded).
impl FromStr for MicroCredits {
    type Err = MoneyError;

    fn from_str(text: &str) -> Result<Self, MoneyError> {
        let syntax = || MoneyError::CreditsSyntax(shown(text));
        let (negative, unsigned) = match text.strip_prefix('-') {
            Some(rest) => (true, rest),
            None => (false, text),
        };
        let (whole, places) = match unsigned.split_once('.') {
            Some((whole, places)) => (whole, places),
            None => (unsigned, ""),
        };
        let digits = |part: &str| part.bytes().all(|b| b.is_ascii_digit());
        if whole.is_empty()
            || !digits(whole)
            || !digits(places)
            || places.len() > 6
            || (unsigned.contains('.') && places.is_empty())
        {
            return Err(syntax());
        }
        let per = i128::from(MICRO_CREDITS_PER_CREDIT);
        let whole: i128 = whole.parse().map_err(|_| MoneyError::Overflow)?;
        let mut fraction: i128 = if places.is_empty() {
            0
        } else {
            places.parse().map_err(|_| syntax())?
        };
        for _ in places.len()..6 {
            fraction *= 10;
        }
        let magnitude = whole
            .checked_mul(per)
            .and_then(|m| m.checked_add(fraction))
            .ok_or(MoneyError::Overflow)?;
        let micro = if negative { -magnitude } else { magnitude };
        i64::try_from(micro)
            .map(Self)
            .map_err(|_| MoneyError::Overflow)
    }
}

impl Serialize for MicroCredits {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for MicroCredits {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_str(FromStrVisitor::<Self>::new(
            "a decimal string credit amount with at most six places",
        ))
    }
}

/// A size's weight: milli-credits an hour (XS 1,000, each size doubling).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct MilliCreditsPerHour(i64);

impl MilliCreditsPerHour {
    /// A weight of `milli` milli-credits an hour.
    ///
    /// # Errors
    /// [`MoneyError::NegativeWeight`] below zero.
    pub const fn new(milli: i64) -> Result<Self, MoneyError> {
        if milli < 0 {
            Err(MoneyError::NegativeWeight(milli))
        } else {
            Ok(Self(milli))
        }
    }

    /// The milli-credits an hour.
    #[must_use]
    pub const fn get(self) -> i64 {
        self.0
    }
}

impl<'de> Deserialize<'de> for MilliCreditsPerHour {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let milli = i64::deserialize(deserializer)?;
        Self::new(milli).map_err(de::Error::custom)
    }
}

/// Running milliseconds times a weight: the exact compute quantity, summed in `i128`.
///
/// One credit is [`CREDIT_MS_MILLI_PER_CREDIT`]. Nothing is divided per interval or per hour: a day's sum is turned
/// into micro-credits once, by [`CreditMsMilli::to_micro_credits`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CreditMsMilli(i128);

impl CreditMsMilli {
    /// Nothing.
    pub const ZERO: Self = Self(0);

    /// The amount given (negative for a downward adjustment).
    #[must_use]
    pub const fn new(value: i128) -> Self {
        Self(value)
    }

    /// The quantity of `ms` billable milliseconds at `weight`.
    ///
    /// # Errors
    /// [`MoneyError::NegativeDuration`] for a negative `ms`. The product of two `i64` always fits `i128`.
    pub fn for_interval(ms: i64, weight: MilliCreditsPerHour) -> Result<Self, MoneyError> {
        if ms < 0 {
            return Err(MoneyError::NegativeDuration(ms));
        }
        i128::from(ms)
            .checked_mul(i128::from(weight.get()))
            .map(Self)
            .ok_or(MoneyError::Overflow)
    }

    /// The value.
    #[must_use]
    pub const fn get(self) -> i128 {
        self.0
    }

    /// `self + other`.
    ///
    /// # Errors
    /// [`MoneyError::Overflow`].
    pub fn checked_add(self, other: Self) -> Result<Self, MoneyError> {
        self.0
            .checked_add(other.0)
            .map(Self)
            .ok_or(MoneyError::Overflow)
    }

    /// `self − other`.
    ///
    /// # Errors
    /// [`MoneyError::Overflow`].
    pub fn checked_sub(self, other: Self) -> Result<Self, MoneyError> {
        self.0
            .checked_sub(other.0)
            .map(Self)
            .ok_or(MoneyError::Overflow)
    }

    /// The sum of `items`.
    ///
    /// # Errors
    /// [`MoneyError::Overflow`] when a partial sum does not fit.
    pub fn try_sum<I: IntoIterator<Item = Self>>(items: I) -> Result<Self, MoneyError> {
        items.into_iter().try_fold(Self::ZERO, Self::checked_add)
    }

    /// The daily close's one division: micro-credits rounded half to even, and the residue that is stored and
    /// never carried into the next day (`self = micro × 3,600 + residue`, `|residue| ≤ 1,800`).
    ///
    /// # Errors
    /// [`MoneyError::Overflow`] when the micro-credits do not fit `i64`.
    pub fn to_micro_credits(self) -> Result<(MicroCredits, Self), MoneyError> {
        let (micro, residue) = div_round_half_even(self.0, CREDIT_MS_MILLI_PER_MICRO_CREDIT)?;
        let micro = i64::try_from(micro).map_err(|_| MoneyError::Overflow)?;
        Ok((MicroCredits(micro), Self(residue)))
    }
}

/// An ISO 4217 currency code: three upper-case ASCII letters (`USD`).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Currency([u8; 3]);

impl Currency {
    /// US dollars, the currency of every price.
    pub const USD: Self = Self(*b"USD");

    /// The code as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        // Only upper-case ASCII letters are ever stored, so this is always valid UTF-8.
        std::str::from_utf8(&self.0).unwrap_or("???")
    }
}

impl FromStr for Currency {
    type Err = MoneyError;

    fn from_str(text: &str) -> Result<Self, MoneyError> {
        match <[u8; 3]>::try_from(text.as_bytes()) {
            Ok(code) if code.iter().all(u8::is_ascii_uppercase) => Ok(Self(code)),
            _ => Err(MoneyError::Currency(shown(text))),
        }
    }
}

impl fmt::Display for Currency {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl fmt::Debug for Currency {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Currency({})", self.as_str())
    }
}

impl Serialize for Currency {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for Currency {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_str(FromStrVisitor::<Self>::new("a three-letter currency code"))
    }
}

/// An amount in a currency's minor unit (cents for USD); `{"amount_cents": 4900, "currency": "USD"}` in
/// JSON; a body with another key is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Cents {
    /// Minor units (negative for a credit or a refund).
    #[serde(rename = "amount_cents")]
    pub amount: i64,
    /// The currency.
    pub currency: Currency,
}

impl Cents {
    /// `amount` minor units of `currency`.
    #[must_use]
    pub const fn new(amount: i64, currency: Currency) -> Self {
        Self { amount, currency }
    }

    /// `amount` US cents.
    #[must_use]
    pub const fn usd(amount: i64) -> Self {
        Self::new(amount, Currency::USD)
    }

    fn same_currency(self, other: Self) -> Result<(), MoneyError> {
        if self.currency == other.currency {
            Ok(())
        } else {
            Err(MoneyError::CurrencyMismatch {
                left: self.currency,
                right: other.currency,
            })
        }
    }

    /// `self + other`, both in one currency.
    ///
    /// # Errors
    /// [`MoneyError::CurrencyMismatch`], [`MoneyError::Overflow`].
    pub fn checked_add(self, other: Self) -> Result<Self, MoneyError> {
        self.same_currency(other)?;
        let amount = self
            .amount
            .checked_add(other.amount)
            .ok_or(MoneyError::Overflow)?;
        Ok(Self::new(amount, self.currency))
    }

    /// `self − other`, both in one currency.
    ///
    /// # Errors
    /// [`MoneyError::CurrencyMismatch`], [`MoneyError::Overflow`].
    pub fn checked_sub(self, other: Self) -> Result<Self, MoneyError> {
        self.same_currency(other)?;
        let amount = self
            .amount
            .checked_sub(other.amount)
            .ok_or(MoneyError::Overflow)?;
        Ok(Self::new(amount, self.currency))
    }
}

/// A price in USD per priced unit (a credit, a TB-month, a GB), exact, within `numeric(20,12)`.
///
/// Non-negative, at most 8 digits before the point and 12 after. A decimal string in JSON, never a number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UnitPrice(Decimal);

impl UnitPrice {
    /// The price as a decimal.
    #[must_use]
    pub const fn get(self) -> Decimal {
        self.0
    }

    /// The price of `quantity` units, when `units_per_priced_unit` of them make one priced unit (1,000,000 for
    /// micro-credits priced per credit), in US cents rounded half to even **once**.
    ///
    /// Computed exactly in integers: `mantissa × quantity × 100 / (10^scale × units_per_priced_unit)`.
    ///
    /// Always USD, as every price is: a second price currency needs the currency on `UnitPrice` itself, never a
    /// caller's `Cents::new`.
    ///
    /// # Errors
    /// [`MoneyError::NonPositiveUnits`]; [`MoneyError::Overflow`] when the product or the cents do not fit.
    pub fn cents_for(
        self,
        quantity: i128,
        units_per_priced_unit: i64,
    ) -> Result<Cents, MoneyError> {
        if units_per_priced_unit <= 0 {
            return Err(MoneyError::NonPositiveUnits(units_per_priced_unit));
        }
        let price = self.0.normalize();
        let numerator = price
            .mantissa()
            .checked_mul(quantity)
            .and_then(|product| product.checked_mul(100))
            .ok_or(MoneyError::Overflow)?;
        let denominator = 10_i128
            .checked_pow(price.scale())
            .and_then(|power| power.checked_mul(i128::from(units_per_priced_unit)))
            .ok_or(MoneyError::Overflow)?;
        let (cents, _residue) = div_round_half_even(numerator, denominator)?;
        let cents = i64::try_from(cents).map_err(|_| MoneyError::Overflow)?;
        Ok(Cents::usd(cents))
    }
}

/// Reads `-`? digits (`.` digits)? exactly. A text longer than [`UNIT_PRICE_MAX_TEXT`] characters is out of range
/// whatever its digits (so `"0.5"` with 38 trailing zeros is refused while `"0.5000000000000"` is read as `0.5`);
/// a shorter one is out of range past 8 digits before the point, 12 significant places after it or 28 digits in
/// all.
impl FromStr for UnitPrice {
    type Err = MoneyError;

    fn from_str(text: &str) -> Result<Self, MoneyError> {
        if !is_plain_decimal(text) {
            return Err(MoneyError::UnitPriceSyntax(shown(text)));
        }
        if text.len() > UNIT_PRICE_MAX_TEXT {
            return Err(MoneyError::UnitPriceRange(shown(text)));
        }
        // Well formed and short, so a failure here is a value past `Decimal`'s 28 digits: out of range.
        let value =
            Decimal::from_str_exact(text).map_err(|_| MoneyError::UnitPriceRange(shown(text)))?;
        Self::checked(value, || shown(text))
    }
}

/// The same checks as parsing (BIL-B reads `numeric(20,12)` through sqlx as a `Decimal`).
impl TryFrom<Decimal> for UnitPrice {
    type Error = MoneyError;

    fn try_from(value: Decimal) -> Result<Self, MoneyError> {
        Self::checked(value, || shown(&value.to_string()))
    }
}

impl UnitPrice {
    /// Refuses a negative value or one past `numeric(20,12)`; `shown` is the value as the error names it.
    fn checked(value: Decimal, shown: impl Fn() -> String) -> Result<Self, MoneyError> {
        if value.is_sign_negative() && !value.is_zero() {
            return Err(MoneyError::NegativeUnitPrice(shown()));
        }
        let value = value.abs();
        let normal = value.normalize();
        let integer_digits = normal
            .trunc()
            .mantissa()
            .unsigned_abs()
            .checked_ilog10()
            .map_or(0, |log| log + 1);
        if normal.scale() > UNIT_PRICE_MAX_SCALE || integer_digits > UNIT_PRICE_MAX_INTEGER_DIGITS {
            return Err(MoneyError::UnitPriceRange(shown()));
        }
        // Kept as written; past 12 places only the trailing zeros are dropped, so the value fits the column as is.
        Ok(Self(if value.scale() > UNIT_PRICE_MAX_SCALE {
            normal
        } else {
            value
        }))
    }
}

/// `-`? digits (`.` digits)?: no `+`, exponent, spaces, underscores or a bare point.
fn is_plain_decimal(text: &str) -> bool {
    let unsigned = text.strip_prefix('-').unwrap_or(text);
    let (whole, fraction) = unsigned.split_once('.').unwrap_or((unsigned, "0"));
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    digits(whole) && digits(fraction)
}

/// The decimal as written, trailing zeros kept (`"0.60"`).
impl fmt::Display for UnitPrice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

impl Serialize for UnitPrice {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for UnitPrice {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_str(FromStrVisitor::<Self>::new("a decimal string unit price"))
    }
}

/// Reads a JSON string through a type's `FromStr`; a JSON number is refused.
struct FromStrVisitor<T> {
    expecting: &'static str,
    marker: std::marker::PhantomData<T>,
}

impl<T> FromStrVisitor<T> {
    const fn new(expecting: &'static str) -> Self {
        Self {
            expecting,
            marker: std::marker::PhantomData,
        }
    }
}

impl<T: FromStr<Err = MoneyError>> Visitor<'_> for FromStrVisitor<T> {
    type Value = T;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.expecting)
    }

    fn visit_str<E: de::Error>(self, text: &str) -> Result<T, E> {
        text.parse().map_err(E::custom)
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn price(text: &str) -> Result<UnitPrice, MoneyError> {
        text.parse()
    }

    #[test]
    fn rounding_is_half_to_even_with_the_residue() {
        assert_eq!(div_round_half_even(7, 2), Ok((4, -1)));
        assert_eq!(div_round_half_even(5, 2), Ok((2, 1)));
        assert_eq!(div_round_half_even(-5, 2), Ok((-2, -1)));
        assert_eq!(div_round_half_even(-7, 2), Ok((-4, 1)));
        assert_eq!(div_round_half_even(1_799, 3_600), Ok((0, 1_799)));
        assert_eq!(div_round_half_even(1_801, 3_600), Ok((1, -1_799)));
        assert_eq!(div_round_half_even(1, 0), Err(MoneyError::Overflow));
    }

    #[test]
    fn an_xs_hour_is_one_credit() {
        let xs = MilliCreditsPerHour::new(1_000);
        let hour = xs.and_then(|w| CreditMsMilli::for_interval(3_600_000, w));
        assert_eq!(
            hour.clone().map(CreditMsMilli::get),
            Ok(CREDIT_MS_MILLI_PER_CREDIT)
        );
        let micro = hour.and_then(CreditMsMilli::to_micro_credits);
        assert_eq!(
            micro,
            Ok((MicroCredits::new(1_000_000), CreditMsMilli::ZERO))
        );
        assert_eq!(
            MicroCredits::from_credits(1),
            Ok(MicroCredits::new(1_000_000))
        );
    }

    #[test]
    fn the_daily_close_divides_once() {
        // Three intervals of 3 ms at XS are 3,000 credit-ms-milli each: 0.83 micro-credits apiece. Rounding each
        // would bill 3 micro-credits; the day's one division bills 2 (9,000 / 3,600 = 2.5, half to even).
        let w = MilliCreditsPerHour::new(1_000).unwrap_or(MilliCreditsPerHour(0));
        let parts = (0..3).map(|_| CreditMsMilli::for_interval(3, w).unwrap_or_default());
        let day = CreditMsMilli::try_sum(parts).and_then(CreditMsMilli::to_micro_credits);
        assert_eq!(day, Ok((MicroCredits::new(2), CreditMsMilli::new(1_800))));
    }

    #[test]
    fn refusals() {
        assert_eq!(
            MilliCreditsPerHour::new(-1),
            Err(MoneyError::NegativeWeight(-1))
        );
        assert_eq!(
            MilliCreditsPerHour::new(0).map(MilliCreditsPerHour::get),
            Ok(0)
        );
        let w = MilliCreditsPerHour(1_000);
        assert_eq!(
            CreditMsMilli::for_interval(-5, w),
            Err(MoneyError::NegativeDuration(-5))
        );
        assert_eq!(
            MicroCredits::new(i64::MAX).checked_add(MicroCredits::new(1)),
            Err(MoneyError::Overflow)
        );
        assert_eq!(
            MicroCredits::new(i64::MIN).checked_sub(MicroCredits::new(1)),
            Err(MoneyError::Overflow)
        );
        assert_eq!(
            MicroCredits::from_credits(i64::MAX),
            Err(MoneyError::Overflow)
        );
        assert_eq!(
            MicroCredits::try_sum([MicroCredits::new(i64::MAX), MicroCredits::new(1)]),
            Err(MoneyError::Overflow)
        );
        assert_eq!(
            CreditMsMilli::new(i128::MAX).to_micro_credits(),
            Err(MoneyError::Overflow)
        );
        assert_eq!(
            CreditMsMilli::new(i128::MAX).checked_add(CreditMsMilli::new(1)),
            Err(MoneyError::Overflow)
        );
        assert_eq!(
            CreditMsMilli::new(i128::MIN).checked_sub(CreditMsMilli::new(1)),
            Err(MoneyError::Overflow)
        );
        let biggest = CreditMsMilli::for_interval(i64::MAX, MilliCreditsPerHour(i64::MAX));
        assert!(biggest.is_ok());
    }

    #[test]
    fn micro_credits_print_as_decimal_credits() {
        assert_eq!(MicroCredits::new(12_500_000).to_string(), "12.500000");
        assert_eq!(MicroCredits::new(-1).to_string(), "-0.000001");
        assert_eq!(MicroCredits::ZERO.to_string(), "0.000000");
        assert_eq!(
            MicroCredits::new(i64::MIN).to_string(),
            "-9223372036854.775808"
        );
    }

    #[test]
    fn credits_json_is_a_six_place_decimal_string() {
        let round = |micro: i64| {
            let json = serde_json::to_string(&MicroCredits::new(micro)).unwrap_or_default();
            (
                json.clone(),
                serde_json::from_str::<MicroCredits>(&json).ok(),
            )
        };
        assert_eq!(
            round(12_500_000),
            (
                r#""12.500000""#.to_owned(),
                Some(MicroCredits::new(12_500_000))
            )
        );
        assert_eq!(
            round(-1),
            (r#""-0.000001""#.to_owned(), Some(MicroCredits::new(-1)))
        );
        for micro in [i64::MIN, i64::MAX, 0] {
            assert_eq!(round(micro).1, Some(MicroCredits::new(micro)), "{micro}");
        }
        for (text, micro) in [
            ("12", 12_000_000),
            ("12.5", 12_500_000),
            ("-3.000010", -3_000_010),
        ] {
            assert_eq!(
                text.parse::<MicroCredits>().ok(),
                Some(MicroCredits::new(micro)),
                "{text}"
            );
        }
        for text in [
            "1.0000001",
            "+1",
            "1e3",
            "",
            "-",
            ".5",
            "1.",
            "1.-5",
            " 1",
            "1 ",
            "0x10",
            "9223372036855",
        ] {
            assert!(text.parse::<MicroCredits>().is_err(), "{text:?} is refused");
        }
        assert_eq!(
            "9223372036854.775808".parse::<MicroCredits>(),
            Err(MoneyError::Overflow)
        );
        assert!(
            serde_json::from_str::<MicroCredits>("5").is_err(),
            "a number is refused"
        );
    }

    #[test]
    fn currencies_are_three_upper_case_letters_and_never_mix() {
        assert_eq!("USD".parse::<Currency>(), Ok(Currency::USD));
        for bad in ["usd", "US", "USDD", "", "U$D", "ÜSD"] {
            assert_eq!(
                bad.parse::<Currency>(),
                Err(MoneyError::Currency(bad.to_owned())),
                "{bad}"
            );
        }
        let eur = "EUR".parse::<Currency>().unwrap_or(Currency::USD);
        assert_eq!(format!("{eur:?}"), "Currency(EUR)");
        assert_eq!(
            Cents::usd(1).checked_add(Cents::new(1, eur)),
            Err(MoneyError::CurrencyMismatch {
                left: Currency::USD,
                right: eur
            })
        );
        assert_eq!(
            Cents::new(1, eur)
                .checked_sub(Cents::usd(1))
                .map(|c| c.amount),
            Err(MoneyError::CurrencyMismatch {
                left: eur,
                right: Currency::USD
            })
        );
        assert_eq!(
            Cents::usd(4_900).checked_add(Cents::usd(100)),
            Ok(Cents::usd(5_000))
        );
        assert_eq!(
            Cents::usd(4_900).checked_sub(Cents::usd(5_000)),
            Ok(Cents::usd(-100))
        );
        assert_eq!(
            Cents::usd(i64::MAX).checked_add(Cents::usd(1)),
            Err(MoneyError::Overflow)
        );
        assert_eq!(
            Cents::usd(i64::MIN).checked_sub(Cents::usd(1)),
            Err(MoneyError::Overflow)
        );
    }

    #[test]
    fn cents_json() {
        let json = serde_json::to_string(&Cents::usd(4_900)).unwrap_or_default();
        assert_eq!(json, r#"{"amount_cents":4900,"currency":"USD"}"#);
        assert_eq!(
            serde_json::from_str::<Cents>(&json).ok(),
            Some(Cents::usd(4_900))
        );
        assert!(serde_json::from_str::<Cents>(r#"{"amount_cents":1,"currency":"usd"}"#).is_err());
        assert!(
            serde_json::from_str::<Cents>(r#"{"amount":1,"currency":"USD"}"#).is_err(),
            "the old key is refused"
        );
        assert!(serde_json::from_str::<Currency>("1").is_err());
    }

    #[test]
    fn unit_prices_fit_numeric_20_12() -> Result<(), MoneyError> {
        for good in [
            "0.60",
            "0.72",
            "30",
            "0.000000000001",
            "99999999.999999999999",
            "0",
            "-0",
        ] {
            assert!(good.parse::<UnitPrice>().is_ok(), "{good}");
        }
        assert_eq!(price("0.60")?.to_string(), "0.60");
        assert_eq!(
            "-0.01".parse::<UnitPrice>(),
            Err(MoneyError::NegativeUnitPrice("-0.01".to_owned()))
        );
        for range in [
            "0.0000000000001",
            "100000000",
            "123456789.5",
            "0.000000000000000000000000000001",
        ] {
            assert_eq!(
                range.parse::<UnitPrice>(),
                Err(MoneyError::UnitPriceRange(range.to_owned())),
                "{range}"
            );
        }
        for syntax in [
            "", "abc", "1e3", "+1", " 1", "1_000", "1.2.3", ".", "-", ".5", "1.", "--1", "NaN",
            "inf", "0x10",
        ] {
            assert_eq!(
                syntax.parse::<UnitPrice>(),
                Err(MoneyError::UnitPriceSyntax(syntax.to_owned())),
                "{syntax}"
            );
        }
        let from_decimal = |text: &str| Decimal::from_str_exact(text).map(UnitPrice::try_from);
        assert_eq!(from_decimal("0.60").ok(), Some(Ok(price("0.60")?)));
        assert_eq!(
            from_decimal("-0.01").ok(),
            Some(Err(MoneyError::NegativeUnitPrice("-0.01".to_owned())))
        );
        assert_eq!(
            from_decimal("123456789.5").ok(),
            Some(Err(MoneyError::UnitPriceRange("123456789.5".to_owned())))
        );
        // Trailing zeros past 12 places are still the same value within range.
        assert_eq!(price("0.5000000000000")?.to_string(), "0.5");
        // The decimal parser recurses once per character: a megabyte never reaches it (a debug build would abort).
        let megabyte = 1_000_000;
        for long in [
            format!("{}.5", "0".repeat(megabyte)),
            format!("0.5{}", "0".repeat(megabyte)),
            "9".repeat(megabyte),
        ] {
            let refused = long.parse::<UnitPrice>();
            assert!(
                matches!(&refused, Err(MoneyError::UnitPriceRange(shown)) if shown.chars().count() == 33),
                "{}",
                refused.map_or_else(|e| e.to_string().len().to_string(), |p| p.to_string())
            );
        }
        // A refused megabyte is named by a short prefix; a short text is shown whole.
        let junk = "x".repeat(megabyte);
        for message in [
            junk.parse::<UnitPrice>().err().map(|e| e.to_string()),
            junk.parse::<MicroCredits>().err().map(|e| e.to_string()),
            junk.parse::<Currency>().err().map(|e| e.to_string()),
            serde_json::from_str::<UnitPrice>(&format!("\"{junk}\""))
                .err()
                .map(|e| e.to_string()),
        ] {
            let message = message.unwrap_or_default();
            assert!(
                !message.is_empty() && message.len() < 200,
                "{}",
                message.len()
            );
        }
        assert_eq!(shown("ab\u{e9}"), "ab\u{e9}");
        assert_eq!(
            shown(&"\u{e9}".repeat(40)),
            format!("{}…", "\u{e9}".repeat(32))
        );
        Ok(())
    }

    #[test]
    fn unit_price_json_is_a_string() -> Result<(), MoneyError> {
        assert_eq!(
            serde_json::to_string(&price("0.72")?).ok().as_deref(),
            Some(r#""0.72""#)
        );
        assert_eq!(
            serde_json::from_str::<UnitPrice>(r#""0.96""#).ok(),
            Some(price("0.96")?)
        );
        assert!(serde_json::from_str::<UnitPrice>("0.96").is_err());
        assert!(serde_json::from_str::<UnitPrice>(r#""-1""#).is_err());
        assert_eq!(
            serde_json::from_str::<MilliCreditsPerHour>("16000").ok(),
            Some(MilliCreditsPerHour(16_000))
        );
        assert!(serde_json::from_str::<MilliCreditsPerHour>("-1").is_err());
        Ok(())
    }

    #[test]
    fn prices_round_once_half_to_even() -> Result<(), MoneyError> {
        // Pro, first zone: 0.60 per credit. 1 credit is 60 cents.
        assert_eq!(
            price("0.60")?.cents_for(1_000_000, 1_000_000),
            Ok(Cents::usd(60))
        );
        // 0.025 credits at 0.60 = 1.5 cents: half to even is 2; 0.0083334 credits = 0.500004 cents rounds to 1.
        assert_eq!(
            price("0.60")?.cents_for(25_000, 1_000_000),
            Ok(Cents::usd(2))
        );
        assert_eq!(
            price("0.60")?.cents_for(8_333, 1_000_000),
            Ok(Cents::usd(0))
        );
        assert_eq!(
            price("0.60")?.cents_for(8_334, 1_000_000),
            Ok(Cents::usd(1))
        );
        // 2.5 cents rounds to 2; a negative adjustment rounds the same way.
        assert_eq!(price("0.025")?.cents_for(1, 1), Ok(Cents::usd(2)));
        assert_eq!(price("0.025")?.cents_for(-1, 1), Ok(Cents::usd(-2)));
        // Storage: USD 30 per TB-month, quantity in micro-TB-months.
        assert_eq!(
            price("30")?.cents_for(500_000, 1_000_000),
            Ok(Cents::usd(1_500))
        );
        assert_eq!(
            price("0.60")?.cents_for(1, 0),
            Err(MoneyError::NonPositiveUnits(0))
        );
        assert_eq!(
            price("99999999.999999999999")?.cents_for(i128::MAX, 1),
            Err(MoneyError::Overflow)
        );
        assert_eq!(
            price("1")?.cents_for(i128::from(i64::MAX), 1),
            Err(MoneyError::Overflow)
        );
        Ok(())
    }

    #[test]
    fn this_crate_denies_float_arithmetic() {
        let lib = include_str!("lib.rs");
        assert!(
            lib.lines()
                .any(|line| line.starts_with("#![deny(clippy::float_arithmetic)]")),
            "lib.rs must deny clippy::float_arithmetic (TA4.16)"
        );
        for (name, text) in [("lib.rs", lib), ("money.rs", include_str!("money.rs"))] {
            let code = text.split("#[cfg(test)]").next().unwrap_or_default();
            for float in ["f32", "f64"] {
                assert!(
                    !code.contains(float),
                    "{name} names {float}: no floating point on the cost path (TA4.16)"
                );
            }
        }
    }

    proptest! {
        #[test]
        fn rounding_reconstructs_and_bounds(n in any::<i64>(), d in 1_i64..=i64::MAX) {
            let (n, d) = (i128::from(n), i128::from(d));
            let (q, r) = div_round_half_even(n, d).unwrap_or((0, i128::MAX));
            prop_assert_eq!(q * d + r, n);
            prop_assert!(2 * r.abs() <= d);
            if 2 * r.abs() == d {
                prop_assert_eq!(q.rem_euclid(2), 0);
            }
        }

        #[test]
        fn a_day_splits_into_micro_credits_and_residue(
            ms in proptest::collection::vec(0_i64..86_400_000, 0..48),
            weight in 0_i64..1_000_000,
        ) {
            let w = MilliCreditsPerHour(weight);
            let parts: Vec<_> = ms.iter().map(|&m| CreditMsMilli::for_interval(m, w).unwrap_or_default()).collect();
            let day = CreditMsMilli::try_sum(parts.iter().copied()).unwrap_or_default();
            let (micro, residue) = day.to_micro_credits().unwrap_or_default();
            prop_assert_eq!(i128::from(micro.get()) * CREDIT_MS_MILLI_PER_MICRO_CREDIT + residue.get(), day.get());
            prop_assert!(residue.get().abs() <= CREDIT_MS_MILLI_PER_MICRO_CREDIT / 2);
        }

        #[test]
        fn cents_are_within_half_a_cent(micro in -1_000_000_000_000_i64..1_000_000_000_000, mills in 0_u32..10_000) {
            // A price of `mills` thousandths of a dollar; exact cents are micro × mills / 10,000 (in 1/1000 units).
            let p = price(&format!("{}.{:03}", mills / 1_000, mills % 1_000))
                .map_err(|e| TestCaseError::fail(e.to_string()))?;
            let cents = p.cents_for(i128::from(micro), 1_000_000).map(|c| c.amount).unwrap_or(i64::MAX);
            let exact_times_1e7 = i128::from(micro) * i128::from(mills);
            prop_assert!((i128::from(cents) * 10_000_000 - exact_times_1e7).abs() <= 5_000_000);
        }
    }
}
