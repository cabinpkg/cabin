//! Byte-size values such as the `[gc] max-size` budget.
//!
//! The parser lives in `cabin-core` because config parsing and the CLI
//! both read the same spelling.

use thiserror::Error;
use vstd::prelude::*;

/// Parse a byte count: a non-negative integer with an optional unit,
/// `B`, decimal `KB` / `MB` / `GB` / `TB`, or binary `KiB` / `MiB` /
/// `GiB` / `TiB`.  Whitespace between the number and the unit is
/// allowed; units are case-sensitive.
///
/// # Errors
/// Returns [`ByteSizeParseError`] for an empty value, a missing or
/// malformed number, an unknown unit, or a value that overflows `u64`.
pub fn parse_byte_size(value: &str) -> Result<u64, ByteSizeParseError> {
    let invalid = || ByteSizeParseError {
        value: value.to_owned(),
    };
    let trimmed = value.trim();
    let digits = trimmed
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(trimmed.len());
    let number: u64 = trimmed[..digits].parse().map_err(|_| invalid())?;
    scaled_bytes(number, trimmed[digits..].trim_start()).ok_or_else(invalid)
}

verus! {

// Zero denotes an unknown unit. Unit spelling is case-sensitive.
spec fn scale(unit: Seq<char>) -> nat {
    if unit.len() == 0 || unit == "B"@ { 1 }
    else if unit == "KB"@ { 1000 }
    else if unit == "MB"@ { 1000 * 1000 }
    else if unit == "GB"@ { 1000 * 1000 * 1000 }
    else if unit == "TB"@ { 1000 * 1000 * 1000 * 1000 }
    else if unit == "KiB"@ { 1024 }
    else if unit == "MiB"@ { 1024 * 1024 }
    else if unit == "GiB"@ { 1024 * 1024 * 1024 }
    else if unit == "TiB"@ { 1024 * 1024 * 1024 * 1024 }
    else { 0 }
}

/// The parser supplies the leading integer and the trimmed suffix.
fn scaled_bytes(number: u64, unit: &str) -> (bytes: Option<u64>)
    ensures
        bytes.is_some() <==> scale(unit@) > 0 && number * scale(unit@) <= u64::MAX,
        bytes matches Some(n) ==> n == number * scale(unit@),
{
    let multiplier: u64 = if unit.is_empty() || unit == "B" {
        1
    } else if unit == "KB" {
        1_000
    } else if unit == "MB" {
        1_000_000
    } else if unit == "GB" {
        1_000_000_000
    } else if unit == "TB" {
        1_000_000_000_000
    } else if unit == "KiB" {
        1024
    } else if unit == "MiB" {
        1024 * 1024
    } else if unit == "GiB" {
        1024 * 1024 * 1024
    } else if unit == "TiB" {
        1024 * 1024 * 1024 * 1024
    } else {
        return None;
    };
    assert(multiplier == scale(unit@) && multiplier > 0);
    number.checked_mul(multiplier)
}

} // verus!

/// A value [`parse_byte_size`] rejected.
#[derive(Debug, Error, PartialEq, Eq)]
#[error(
    "invalid size {value:?}: expected a whole number with an optional unit (B, KB, MB, GB, TB, KiB, MiB, GiB, TiB)"
)]
pub struct ByteSizeParseError {
    pub value: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_plain_decimal_and_binary_units() {
        assert_eq!(parse_byte_size("0"), Ok(0));
        assert_eq!(parse_byte_size("512"), Ok(512));
        assert_eq!(parse_byte_size("512B"), Ok(512));
        assert_eq!(parse_byte_size("10 MB"), Ok(10_000_000));
        assert_eq!(parse_byte_size("10MiB"), Ok(10 << 20));
        assert_eq!(parse_byte_size(" 2 GiB "), Ok(2 << 30));
        assert_eq!(parse_byte_size("1TB"), Ok(1_000_000_000_000));
    }

    #[test]
    fn accepts_the_largest_fitting_budget_in_each_unit() {
        assert_eq!(parse_byte_size("18446744073709551615B"), Ok(u64::MAX));
        assert!(parse_byte_size("18446744073709551616B").is_err());
        for (unit, multiplier) in [
            ("KB", 1_000_u64),
            ("KiB", 1 << 10),
            ("MB", 1_000_000),
            ("MiB", 1 << 20),
            ("GB", 1_000_000_000),
            ("GiB", 1 << 30),
            ("TB", 1_000_000_000_000),
            ("TiB", 1 << 40),
        ] {
            let last = u64::MAX / multiplier;
            let fits = format!("{last} {unit}");
            assert_eq!(parse_byte_size(&fits), Ok(last * multiplier), "{fits}");
            let value = format!("  {} {unit} ", last + 1);
            assert_eq!(parse_byte_size(&value), Err(ByteSizeParseError { value }));
        }
    }

    #[test]
    fn rejects_malformed_values() {
        for bad in [
            "",
            "GiB",
            "-1",
            "1.5GiB",
            "10 gb",
            "10 GiBs",
            "99999999999999999999",
        ] {
            assert!(parse_byte_size(bad).is_err(), "{bad:?} should be rejected");
        }
        assert!(parse_byte_size("20000000TiB").is_err(), "overflow");
    }
}
