//! Input rules in Ecto's words, as Bilimbi's changesets report them: a blank
//! required value, a value over its length, an invalid format. Each field
//! reports its first failing rule, so a page shows one message beside it.
use crate::FieldError;
use rust_decimal::Decimal;

pub(crate) const BLANK: &str = "can't be blank";
pub(crate) const TAKEN: &str = "has already been taken";
pub(crate) const INVALID: &str = "is invalid";
pub(crate) const INVALID_FORMAT: &str = "has invalid format";
pub(crate) const LINE_TOTAL_LIMIT: Decimal =
    Decimal::from_parts(1_661_992_960, 1_808_227_885, 5, false, 0);

type Check<T> = std::result::Result<T, FieldError>;

fn too_long(field: &'static str, value: &str, max: usize) -> Check<()> {
    if value.chars().count() > max {
        Err(FieldError::new(
            field,
            format!("should be at most {max} character(s)"),
        ))
    } else {
        Ok(())
    }
}

/// A required text: trimmed, not blank, at most `max` codepoints.
pub(crate) fn required_text(field: &'static str, value: &str, max: usize) -> Check<String> {
    let value = value.trim();
    if value.is_empty() {
        return Err(FieldError::new(field, BLANK));
    }
    too_long(field, value, max)?;
    Ok(value.to_owned())
}

/// An optional text: trimmed, blank becomes `None`, at most `max` codepoints.
pub(crate) fn optional_text(field: &'static str, value: &str, max: usize) -> Check<Option<String>> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(None);
    }
    too_long(field, value, max)?;
    Ok(Some(value.to_owned()))
}

/// An email with one `@`, no whitespace, and a domain that contains a dot
/// and a letter-only ending.
/// TODO(copy): a value such as `accounts@maju` used to pass the older
/// one-`@` rule. The field still shows the existing "has invalid format".
pub(crate) fn email(field: &'static str, value: &str, max: usize) -> Check<Option<String>> {
    let Some(value) = optional_text(field, value, max)? else {
        return Ok(None);
    };
    let well_formed = match value.split_once('@') {
        Some((local, domain)) => match domain.rsplit_once('.') {
            Some((name, tld)) => {
                !local.is_empty()
                    && !name.is_empty()
                    && !tld.is_empty()
                    && tld.chars().all(|c| c.is_ascii_alphabetic())
                    && !domain.contains('@')
                    && !value.chars().any(char::is_whitespace)
            }
            None => false,
        },
        None => false,
    };
    if well_formed {
        Ok(Some(value))
    } else {
        Err(FieldError::new(field, INVALID_FORMAT))
    }
}

/// A code of letters, digits, dots, hyphens and underscores, starting with a
/// letter or digit.
/// TODO(copy): the field shows the existing "has invalid format".
pub(crate) fn code(field: &'static str, value: &str, max: usize) -> Check<String> {
    let value = required_text(field, value, max)?;
    let mut chars = value.chars();
    let ok = chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if ok {
        Ok(value)
    } else {
        Err(FieldError::new(field, INVALID_FORMAT))
    }
}

/// An ISO 3166-1 alpha-2 code, upper-cased as Bilimbi stores it.
pub(crate) fn country_iso(field: &'static str, value: &str) -> Check<Option<String>> {
    let value = value.trim().to_ascii_uppercase();
    if value.is_empty() {
        return Ok(None);
    }
    if value.len() == 2 && value.bytes().all(|c| c.is_ascii_uppercase()) {
        Ok(Some(value))
    } else {
        Err(FieldError::new(field, INVALID_FORMAT))
    }
}

/// A decimal with at most `places` decimal places, refused rather than
/// rounded when finer: Ecto's `:decimal` cast and the source's
/// `validate_scale`. `None` is a blank value, which the caller judges.
pub(crate) fn decimal(field: &'static str, value: &str, places: u32) -> Check<Option<Decimal>> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(None);
    }
    if value.contains('_') {
        return Err(FieldError::new(field, INVALID));
    }
    let number = Decimal::from_str_exact(value).map_err(|_| FieldError::new(field, INVALID))?;
    if number.round_dp(places) != number {
        return Err(FieldError::new(
            field,
            format!("has more than {places} decimal places"),
        ));
    }
    Ok(Some(number))
}

/// An amount of money when it has at most its currency's `places` decimals.
pub(crate) fn in_currency(
    field: &'static str,
    amount: Decimal,
    code: &str,
    places: u32,
) -> Check<Decimal> {
    if amount.round_dp(places) != amount {
        let typed = amount.normalize();
        return Err(FieldError::new(
            field,
            match places {
                0 => format!("{typed} must be a whole number in {code}"),
                1 => format!("{typed} has more than the 1 decimal place {code} allows"),
                _ => format!("{typed} has more than the {places} decimal places {code} allows"),
            },
        ));
    }
    Ok(amount)
}

/// A line quantity in a `numeric(20, 4)` column: required, more than zero,
/// under 10^16 and at most four decimal places.
pub(crate) fn quantity(field: &'static str, value: &str) -> Check<Decimal> {
    let quantity = decimal(field, value, 4)?.ok_or_else(|| FieldError::new(field, BLANK))?;
    if quantity <= Decimal::ZERO {
        return Err(FieldError::new(field, "must be greater than 0"));
    }
    if quantity >= Decimal::from(10_000_000_000_000_000_i64) {
        return Err(FieldError::new(field, "must be less than 1E+16"));
    }
    Ok(quantity)
}

/// An optional non-negative decimal in `numeric(20, 4)` (e.g. estimated unit price or weight).
pub(crate) fn optional_non_negative(field: &'static str, value: &str) -> Check<Option<Decimal>> {
    let Some(number) = decimal(field, value, 4)? else {
        return Ok(None);
    };
    if number < Decimal::ZERO {
        return Err(FieldError::new(field, "must be greater than or equal to 0"));
    }
    if number >= Decimal::from(10_000_000_000_000_000_i64) {
        return Err(FieldError::new(field, "must be less than 1E+16"));
    }
    Ok(Some(number))
}

/// An optional ISO 4217 three-letter currency code, upper-cased.
pub(crate) fn optional_currency(field: &'static str, value: &str) -> Check<Option<String>> {
    let value = value.trim().to_ascii_uppercase();
    if value.is_empty() {
        return Ok(None);
    }
    if value.len() == 3 && value.bytes().all(|c| c.is_ascii_uppercase()) {
        Ok(Some(value))
    } else {
        Err(FieldError::new(field, INVALID_FORMAT))
    }
}

/// An optional ISO 8601 calendar date (`YYYY-MM-DD`, Ecto's `:date` cast),
/// returned in that form; a date that does not exist is invalid.
pub(crate) fn date(field: &'static str, value: &str) -> Check<Option<String>> {
    let value = value.trim();
    if value.is_empty() {
        return Ok(None);
    }
    let invalid = || FieldError::new(field, INVALID);
    let bytes = value.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return Err(invalid());
    }
    let number = |range: std::ops::Range<usize>| -> Check<u32> {
        let part = &value[range];
        if part.bytes().all(|c| c.is_ascii_digit()) {
            part.parse().map_err(|_| invalid())
        } else {
            Err(invalid())
        }
    };
    let (year, month, day) = (number(0..4)?, number(5..7)?, number(8..10)?);
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return Err(invalid()),
    };
    if year == 0 || day == 0 || day > days {
        return Err(invalid());
    }
    Ok(Some(value.to_owned()))
}

/// A decision or cancellation reason: trimmed, at most 500 codepoints.
/// Required for a rejection or cancellation, optional for an approval.
pub(crate) fn reason(value: &str, required: bool) -> Check<Option<String>> {
    if required {
        required_text("reason", value, 500).map(Some)
    } else {
        optional_text("reason", value, 500)
    }
}

/// Collects one error per failing field and hands back a default in its place,
/// so every field is checked before the refusal is reported.
#[derive(Default)]
pub(crate) struct Checks {
    errors: Vec<FieldError>,
}
impl Checks {
    pub(crate) fn take<T: Default>(&mut self, check: Check<T>) -> T {
        match check {
            Ok(value) => value,
            Err(error) => {
                self.errors.push(error);
                T::default()
            }
        }
    }
    /// Records the errors of one line, numbered from 1, under that line.
    pub(crate) fn take_line<T: Default>(&mut self, line: usize, check: Check<T>) -> T {
        self.take(check.map_err(|error| FieldError {
            line: Some(line),
            ..error
        }))
    }
    pub(crate) fn finish(self) -> std::result::Result<(), Vec<FieldError>> {
        if self.errors.is_empty() {
            Ok(())
        } else {
            Err(self.errors)
        }
    }
}

/// Formats one field error into reader-facing copy without doubling terminal punctuation.
pub(crate) fn format_field_error(error: &FieldError) -> String {
    if error.field == "supplier_id" && error.message == BLANK {
        return "Choose a supplier.".into();
    }
    let field = error.field.replace('_', " ");
    let label = match error.line {
        Some(_) => format!("Lines {field}"),
        None => {
            let mut chars = field.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().chain(chars).collect(),
                None => String::new(),
            }
        }
    };
    if error.message.ends_with(['.', '!', '?']) {
        format!("{label}: {}", error.message)
    } else {
        format!("{label} {}.", error.message)
    }
}
