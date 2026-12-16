use serde::{Deserialize, Deserializer, Serialize, Serializer};
use thiserror::Error;
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Cursor(u64);
#[derive(Debug, Error)]
pub enum CursorError {
    #[error("invalid decimal cursor: {0}")]
    Invalid(#[from] std::num::ParseIntError),
    #[error("cursor sequence is not monotonic")]
    NonMonotonic,
}
impl Cursor {
    pub const fn new(inner: u64) -> Self {
        Self(inner)
    }
    pub const fn into_inner(self) -> u64 {
        self.0
    }
    pub fn as_string(&self) -> String {
        self.0.to_string()
    }
    pub fn from_string(s: &str) -> Result<Self, std::num::ParseIntError> {
        s.parse().map(Self)
    }
    pub const fn next(self) -> Self {
        Self(self.0.saturating_add(1))
    }
    pub const fn is_consecutive_after(self, p: Self) -> bool {
        self.0 == p.0.saturating_add(1)
    }
}
impl std::fmt::Display for Cursor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}
impl Serialize for Cursor {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.as_string())
    }
}
impl<'de> Deserialize<'de> for Cursor {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Self::from_string(&s).map_err(serde::de::Error::custom)
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Watermark {
    pub cursor: Cursor,
}
pub fn validate_monotonic(previous: Cursor, next: Cursor) -> Result<(), CursorError> {
    if next.is_consecutive_after(previous) {
        Ok(())
    } else {
        Err(CursorError::NonMonotonic)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decimal_round_trip() {
        for value in [0, 42, u64::MAX] {
            let cursor = Cursor::new(value);
            let decimal = cursor.as_string();
            assert_eq!(decimal, value.to_string());
            assert_eq!(Cursor::from_string(&decimal).unwrap(), cursor);
        }
    }

    #[test]
    fn parsing_accepts_a_leading_plus_like_u64() {
        assert_eq!(Cursor::from_string("+5").unwrap(), Cursor::new(5));
    }

    #[test]
    fn parsing_rejects_invalid_or_overflowing_decimals() {
        for input in ["", "-1", " 5", "1.0", "18446744073709551616"] {
            assert!(Cursor::from_string(input).is_err(), "accepted {input:?}");
        }
    }

    #[test]
    fn json_requires_a_decimal_string() {
        let cursor = Cursor::new(42);
        let json = serde_json::to_string(&cursor).unwrap();
        assert_eq!(json, r#""42""#);
        assert_eq!(serde_json::from_str::<Cursor>(&json).unwrap(), cursor);
        assert!(serde_json::from_str::<Cursor>("42").is_err());
    }

    #[test]
    fn next_and_consecutive_checks_saturate_at_max() {
        let max = Cursor::new(u64::MAX);
        assert_eq!(Cursor::new(u64::MAX - 1).next(), max);
        assert_eq!(max.next(), max);
        assert!(max.is_consecutive_after(max));
        validate_monotonic(max, max).unwrap();
    }

    #[test]
    fn monotonic_validation_requires_the_immediate_successor() {
        validate_monotonic(Cursor::new(4), Cursor::new(5)).unwrap();
        for (previous, next) in [(4, 4), (4, 6), (5, 4)] {
            assert!(matches!(
                validate_monotonic(Cursor::new(previous), Cursor::new(next)),
                Err(CursorError::NonMonotonic)
            ));
        }
    }
}
