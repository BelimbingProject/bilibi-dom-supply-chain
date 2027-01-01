//! Each field reports its first failing rule beside the input.
use crate::FieldError;
use rust_decimal::Decimal;

pub(crate) const BLANK: &str = "is required";
pub(crate) const TAKEN: &str = "is already used";
pub(crate) const INVALID: &str = "is not valid";
pub(crate) const LINE_TOTAL_LIMIT: Decimal =
    Decimal::from_parts(1_661_992_960, 1_808_227_885, 5, false, 0);

type Check<T> = std::result::Result<T, FieldError>;

fn too_long(field: &'static str, value: &str, max: usize) -> Check<()> {
    if value.chars().count() > max {
        Err(FieldError::new(
            field,
            format!("can have at most {max} characters"),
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
        Err(FieldError::new(field, INVALID))
    }
}

/// A code of letters, digits, dots, hyphens and underscores, starting with a
/// letter or digit.
pub(crate) fn code(field: &'static str, value: &str, max: usize) -> Check<String> {
    let value = required_text(field, value, max)?;
    let mut chars = value.chars();
    if !chars.next().is_some_and(|c| c.is_ascii_alphanumeric()) {
        return Err(FieldError::new(field, "must start with a letter or digit"));
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')) {
        return Err(FieldError::new(
            field,
            "can contain only letters, digits, dots, hyphens and underscores",
        ));
    }
    Ok(value)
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
        Err(FieldError::new(field, "must be two letters"))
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
            format!("can have at most {places} decimal places"),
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
        return Err(FieldError::new(field, "is too large"));
    }
    Ok(quantity)
}

/// An optional non-negative decimal in `numeric(20, 4)` (e.g. estimated unit price or weight).
pub(crate) fn optional_non_negative(field: &'static str, value: &str) -> Check<Option<Decimal>> {
    let Some(number) = decimal(field, value, 4)? else {
        return Ok(None);
    };
    if number < Decimal::ZERO {
        return Err(FieldError::new(field, "cannot be negative"));
    }
    if number >= Decimal::from(10_000_000_000_000_000_i64) {
        return Err(FieldError::new(field, "is too large"));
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
        Err(FieldError::new(field, "must be three letters"))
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

/// Both the facade and the web contract use these form labels. Unknown keys
/// can come from the contract and must not appear in the message.
pub(crate) fn field_message(field: &str, line: Option<usize>, message: &str) -> String {
    let label = match field {
        "active" => "Active",
        "address_line1" => "Address line 1",
        "address_line2" => "Address line 2",
        "address_line3" => "Address line 3",
        "admin1_code" => "Division code",
        "allocation_method" => "Allocation method",
        "already_billed_quantity" => "Already billed quantity",
        "amount" => "Amount",
        "category" => "Category",
        "charge_type" => "Charge type",
        "code" => "Code",
        "company_id" => "Company",
        "confirmed_on" => "Confirmed date",
        "contact_name" => "Contact name",
        "country_iso" => "Country (ISO code)",
        "currency_code" => "Currency",
        "custom_fields" => return message.to_owned(),
        "deliver_to" => "Deliver to",
        "delivery_order_number" => "Delivery order number",
        "description" => "Description",
        "effective_on" => "Effective from",
        "effective_until" => "Effective until",
        "email" => "Email",
        "estimated_unit_price" => "Estimated unit price",
        "expected_on" => "Expected delivery",
        "external_item_ref" => "Item reference",
        "files" => "Photos or files",
        "forwarder_id" => "Forwarder",
        "item_ref" => "Item reference",
        "justification" => "Justification",
        "line" => "Order line",
        "line_id" => "Order line",
        "lines" => "Lines",
        "locality" => "Locality",
        "max_quantity" => "Below quantity",
        "min_quantity" => "Minimum quantity",
        "name" => "Name",
        "needed_on" => "Needed by",
        "notes" => "Notes",
        "notice_id" => "Delivery notice",
        "on" => "Date",
        "opening_reference" => "Reference",
        "order_id" => "Purchase order",
        "order_line_id" => "Order line",
        "party_id" => "Vendor",
        "party_kind" => "Vendor type",
        "phone" => "Phone",
        "postcode" => "Postcode",
        "price_agreement_id" => "Price agreement",
        "quantity" => "Quantity",
        "rate" => "Rate (%)",
        "reason" => "Reason",
        "received_quantity" => "Accepted quantity",
        "record" => "Record",
        "reference" => "Reference",
        "request_id" => "Purchase request",
        "requested_on" => "Requested date",
        "supplier_id" => "Supplier",
        "tax_code_id" => "Tax code",
        "title" => "Title",
        "tolerance_percent" => "Tolerance",
        "unit" => "Unit",
        "unit_price" => "Unit price",
        "unit_weight" => "Unit weight",
        _ => "Value",
    };
    let text = bilibi_ui::summary_sentence(label, message);
    match line {
        Some(number) => format!("Line {number}: {text}"),
        None => text,
    }
}
