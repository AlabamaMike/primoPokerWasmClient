// Display formatting for chip amounts and server timestamps.

/// `1234567` -> `"1,234,567"`.
pub fn chips(amount: i64) -> String {
    let digits = amount.unsigned_abs().to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3 + 1);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            out.push(',');
        }
        out.push(digit);
    }
    if amount < 0 {
        format!("-{}", out)
    } else {
        out
    }
}

/// Bankroll as shown in the header and profile, e.g. `"$10,000"`.
pub fn money(amount: i64) -> String {
    if amount < 0 {
        format!("-${}", chips(-amount))
    } else {
        format!("${}", chips(amount))
    }
}

/// `"buy_in"` -> `"Buy-in"`, `"cash_out"` -> `"Cash out"`; unknown types are
/// shown as sent, with underscores as spaces.
pub fn transaction_label(kind: &str) -> String {
    match kind {
        "buy_in" => "Buy-in".to_string(),
        "cash_out" => "Cash out".to_string(),
        "win" => "Winnings".to_string(),
        "loss" => "Loss".to_string(),
        "deposit" => "Deposit".to_string(),
        "withdrawal" => "Withdrawal".to_string(),
        other => {
            let spaced = other.replace('_', " ");
            let mut letters = spaced.chars();
            match letters.next() {
                Some(first) => first.to_uppercase().chain(letters).collect(),
                None => "Transaction".to_string(),
            }
        }
    }
}

/// Chips with an explicit sign: `+1,250`, `−245`, `0`.
pub fn signed_chips(amount: i64) -> String {
    match amount {
        0 => "0".to_string(),
        n if n > 0 => format!("+{}", chips(n)),
        n => format!("−{}", chips(-n)),
    }
}

/// A number with at most two decimals and no trailing zeros, using a real
/// minus sign: `57.14`, `50`, `−421.43`.
pub fn decimal(value: f64) -> String {
    let rounded = (value * 100.0).round() / 100.0;
    let mut text = format!("{:.2}", rounded.abs());
    if text.contains('.') {
        text = text.trim_end_matches('0').trim_end_matches('.').to_string();
    }
    if rounded < 0.0 {
        format!("−{}", text)
    } else {
        text
    }
}

/// `"handsPlayed"` or `"hands_played"` -> `"Hands played"`.
pub fn field_label(key: &str) -> String {
    let mut words = String::new();
    for c in key.chars() {
        if c == '_' || c == '-' {
            words.push(' ');
        } else if c.is_uppercase() {
            if !words.is_empty() && !words.ends_with(' ') {
                words.push(' ');
            }
            words.extend(c.to_lowercase());
        } else {
            words.push(c);
        }
    }
    let mut letters = words.chars();
    match letters.next() {
        Some(first) => first.to_uppercase().chain(letters).collect(),
        None => String::new(),
    }
}

/// Whether a transaction type takes chips out of the bankroll.
pub fn is_debit(kind: &str) -> bool {
    matches!(kind, "buy_in" | "loss" | "withdrawal")
}

/// `"2026-12-27T14:13:23.497Z"` -> `"27 Dec 2026, 14:13 UTC"`. Anything that
/// is not an RFC 3339 timestamp is returned unchanged.
pub fn timestamp(raw: &str) -> String {
    match chrono::DateTime::parse_from_rfc3339(raw) {
        Ok(parsed) => parsed
            .with_timezone(&chrono::Utc)
            .format("%-d %b %Y, %H:%M UTC")
            .to_string(),
        Err(_) => raw.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_thousands() {
        assert_eq!(chips(0), "0");
        assert_eq!(chips(999), "999");
        assert_eq!(chips(1000), "1,000");
        assert_eq!(chips(1234567), "1,234,567");
        assert_eq!(chips(-45000), "-45,000");
        assert_eq!(money(10000), "$10,000");
        assert_eq!(money(-250), "-$250");
    }

    #[test]
    fn labels_transactions() {
        assert_eq!(transaction_label("buy_in"), "Buy-in");
        assert_eq!(transaction_label("deposit"), "Deposit");
        assert_eq!(transaction_label("table_bonus"), "Table bonus");
        assert!(is_debit("buy_in"));
        assert!(!is_debit("cash_out"));
    }

    #[test]
    fn signs_and_decimals() {
        assert_eq!(signed_chips(1250), "+1,250");
        assert_eq!(signed_chips(-245), "−245");
        assert_eq!(signed_chips(0), "0");
        assert_eq!(decimal(57.14), "57.14");
        assert_eq!(decimal(50.0), "50");
        assert_eq!(decimal(-421.43), "−421.43");
        assert_eq!(decimal(36.3636), "36.36");
        assert_eq!(decimal(-0.001), "0");
    }

    #[test]
    fn labels_fields() {
        assert_eq!(field_label("handsPlayed"), "Hands played");
        assert_eq!(field_label("biggest_pot_won"), "Biggest pot won");
        assert_eq!(field_label("vpip"), "Vpip");
    }

    #[test]
    fn formats_timestamps() {
        assert_eq!(timestamp("2026-12-27T14:13:23.497Z"), "27 Dec 2026, 14:13 UTC");
        assert_eq!(timestamp("yesterday"), "yesterday");
    }
}
