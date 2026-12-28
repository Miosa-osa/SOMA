//! The numbers of the feed, read however the control plane writes them.

use serde::Deserialize;

/// `rate_per_s` as any JSON number: a control plane that sends `10.0` means 10. A fraction
/// rounds up and anything below 1 is 1, so a key is never throttled to nothing by a rounding.
pub(in crate::runner) fn lenient_rate<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<u32>, D::Error> {
    let Some(rate) = Option::<f64>::deserialize(deserializer)? else {
        return Ok(None);
    };
    let rounded = rate.ceil().clamp(1.0, f64::from(u32::MAX));
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "clamped to 1..=u32::MAX and whole just above"
    )]
    Ok(Some(rounded as u32))
}

/// A policy limit as any JSON number: `10.0` means 10, and a fraction rounds down, to the
/// stricter limit. A policy must not be dropped over how a number was written, because the same
/// line carries the tenant's suspension. A negative or non-finite number is still refused.
pub(in crate::runner) fn lenient_count<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: TryFrom<u64>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Number {
        Whole(u64),
        Fraction(f64),
    }
    let whole = match Option::<Number>::deserialize(deserializer)? {
        None => return Ok(None),
        Some(Number::Whole(whole)) => whole,
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            clippy::cast_precision_loss,
            reason = "checked to lie in 0..=u64::MAX; the cast saturates at the top"
        )]
        Some(Number::Fraction(number)) if (0.0..=u64::MAX as f64).contains(&number) => {
            number.floor() as u64
        }
        Some(Number::Fraction(_)) => {
            return Err(serde::de::Error::custom("a limit is not a count"));
        }
    };
    T::try_from(whole)
        .map(Some)
        .map_err(|_| serde::de::Error::custom("a limit is out of range"))
}
