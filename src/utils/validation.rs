// Client-side checks for the account forms.
//
// These mirror what the backend really does:
//   * usernames: the player schema is 3-20 characters, and profile updates
//     strip everything outside [A-Za-z0-9_-], so only those are offered;
//   * email: the register handler tests /^[^\s@]+@[^\s@]+\.[^\s@]+$/;
//   * passwords: at least 6 characters, nothing else is enforced.

pub const USERNAME_MIN: usize = 3;
pub const USERNAME_MAX: usize = 20;
pub const PASSWORD_MIN: usize = 6;
pub const DISPLAY_NAME_MAX: usize = 30;

pub fn validate_username(username: &str) -> Result<(), String> {
    let length = username.chars().count();
    if length == 0 {
        Err("Enter a username".to_string())
    } else if length < USERNAME_MIN {
        Err(format!("Username must be at least {} characters", USERNAME_MIN))
    } else if length > USERNAME_MAX {
        Err(format!("Username must be {} characters or fewer", USERNAME_MAX))
    } else if !username
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        Err("Use only letters, numbers, _ and -".to_string())
    } else {
        Ok(())
    }
}

/// Same rule as the backend: `local@domain.tld` with no whitespace and a
/// single `@`.
pub fn validate_email(email: &str) -> Result<(), String> {
    if email.is_empty() {
        return Err("Enter your email address".to_string());
    }
    let invalid = || Err("Enter a valid email address, like name@example.com".to_string());
    if email.chars().any(char::is_whitespace) || email.matches('@').count() != 1 {
        return invalid();
    }
    let (local, domain) = email.split_once('@').unwrap_or(("", ""));
    let dot_inside_domain = domain
        .char_indices()
        .any(|(index, c)| c == '.' && index > 0 && index + 1 < domain.len());
    if local.is_empty() || !dot_inside_domain {
        return invalid();
    }
    Ok(())
}

pub fn validate_password(password: &str) -> Result<(), String> {
    if password.is_empty() {
        Err("Enter a password".to_string())
    } else if password.chars().count() < PASSWORD_MIN {
        Err(format!("Password must be at least {} characters", PASSWORD_MIN))
    } else {
        Ok(())
    }
}

/// Display name kept only in this browser (backends without profiles).
pub fn validate_display_name(name: &str) -> Result<(), String> {
    if name.trim().chars().count() > DISPLAY_NAME_MAX {
        Err(format!("Display name must be {} characters or fewer", DISPLAY_NAME_MAX))
    } else {
        Ok(())
    }
}

/// Display name stored by the profile service: 3-20 letters, digits,
/// spaces, underscores or hyphens.
pub fn validate_profile_display_name(name: &str) -> Result<(), String> {
    let name = name.trim();
    let length = name.chars().count();
    if !(USERNAME_MIN..=USERNAME_MAX).contains(&length) {
        Err(format!("Display name must be {} to {} characters", USERNAME_MIN, USERNAME_MAX))
    } else if !name.chars().all(|c| c.is_ascii_alphanumeric() || c == ' ' || c == '_' || c == '-') {
        Err("Use only letters, numbers, spaces, _ and -".to_string())
    } else {
        Ok(())
    }
}

/// Country code for the profile: empty, or two letters (sent uppercase).
pub fn validate_country_code(code: &str) -> Result<(), String> {
    let code = code.trim();
    if code.is_empty() || (code.len() == 2 && code.chars().all(|c| c.is_ascii_alphabetic())) {
        Ok(())
    } else {
        Err("Use a two-letter country code, such as US or GB".to_string())
    }
}

/// Avatar address for the profile: empty, or an http(s) URL.
pub fn validate_avatar_url(url: &str) -> Result<(), String> {
    let url = url.trim();
    let rest = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://"));
    match rest {
        _ if url.is_empty() => Ok(()),
        Some(rest) if !rest.is_empty() && !rest.starts_with('/') && !url.contains(char::is_whitespace) => Ok(()),
        _ => Err("Enter a web address starting with https:// or http://".to_string()),
    }
}

pub const BIO_MAX: usize = 500;
/// Largest single deposit the client offers: the server's daily deposit
/// limit (a deposit that takes the day's total past it is refused with 400).
pub const DEPOSIT_MAX: i64 = 50_000;
/// The server's own limit for one withdrawal.
pub const WITHDRAW_MAX: i64 = 1_000_000;

/// A whole, positive number of chips no larger than `max`.
pub fn parse_chip_amount(text: &str, max: i64) -> Result<i64, String> {
    let cleaned: String = text.trim().chars().filter(|c| *c != ',' && *c != '$').collect();
    if cleaned.is_empty() {
        return Err("Enter an amount".to_string());
    }
    match cleaned.parse::<i64>() {
        Ok(amount) if amount < 1 => Err("Enter an amount of at least 1".to_string()),
        Ok(amount) if amount > max => Err(format!(
            "The most you can enter here is {}",
            crate::utils::format::chips(max)
        )),
        Ok(amount) => Ok(amount),
        Err(_) => Err("Enter a whole number of chips".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn username_limits() {
        assert!(validate_username("").is_err());
        assert!(validate_username("ab").is_err());
        assert!(validate_username("abc").is_ok());
        assert!(validate_username("a_b-C9").is_ok());
        assert!(validate_username(&"a".repeat(20)).is_ok());
        assert!(validate_username(&"a".repeat(21)).is_err());
        assert!(validate_username("has space").is_err());
        assert!(validate_username("émile").is_err());
        assert!(validate_username("bang!").is_err());
    }

    #[test]
    fn email_matches_backend_rule() {
        for good in ["a@b.co", "first.last@example.com", "x+y@sub.example.org"] {
            assert!(validate_email(good).is_ok(), "{good}");
        }
        for bad in ["", "plain", "a@b", "a@.com", "a@com.", "@b.co", "a b@c.de", "a@b@c.de"] {
            assert!(validate_email(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn password_minimum_is_six() {
        assert!(validate_password("").is_err());
        assert!(validate_password("12345").is_err());
        assert!(validate_password("123456").is_ok());
    }

    #[test]
    fn profile_display_name_follows_server_rule() {
        assert!(validate_profile_display_name("abc").is_ok());
        assert!(validate_profile_display_name("a_b-c").is_ok());
        assert!(validate_profile_display_name("ab").is_err());
        assert!(validate_profile_display_name("PT Shell").is_ok());
        assert!(validate_profile_display_name("  ab  ").is_err());
        assert!(validate_profile_display_name("a.b").is_err());
        assert!(validate_profile_display_name(&"a".repeat(21)).is_err());
    }

    #[test]
    fn country_and_avatar() {
        assert!(validate_country_code("").is_ok());
        assert!(validate_country_code("us").is_ok());
        assert!(validate_country_code("USA").is_err());
        assert!(validate_country_code("U1").is_err());
        assert!(validate_avatar_url("").is_ok());
        assert!(validate_avatar_url("https://example.com/a.png").is_ok());
        assert!(validate_avatar_url("http://example.com").is_ok());
        assert!(validate_avatar_url("ftp://example.com/a.png").is_err());
        assert!(validate_avatar_url("https://").is_err());
        assert!(validate_avatar_url("example.com/a.png").is_err());
    }

    #[test]
    fn chip_amounts() {
        assert_eq!(parse_chip_amount("500", 50_000), Ok(500));
        assert_eq!(parse_chip_amount(" 1,500 ", 50_000), Ok(1500));
        assert!(parse_chip_amount("", 50_000).is_err());
        assert!(parse_chip_amount("0", 50_000).is_err());
        assert!(parse_chip_amount("-5", 50_000).is_err());
        assert!(parse_chip_amount("10.5", 50_000).is_err());
        assert!(parse_chip_amount("50001", 50_000).is_err());
        assert!(parse_chip_amount("abc", 50_000).is_err());
    }

    #[test]
    fn display_name_length() {
        assert!(validate_display_name("").is_ok());
        assert!(validate_display_name(&"x".repeat(30)).is_ok());
        assert!(validate_display_name(&"x".repeat(31)).is_err());
    }
}
