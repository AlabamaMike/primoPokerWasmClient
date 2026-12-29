// Client-side checks for the account forms.
//
// These mirror what the backend really does:
//   * usernames: the player schema is 3-20 characters, and profile updates
//     strip everything outside [A-Za-z0-9_-], so only those are offered;
//   * email: the register handler tests /^[^\s@]+@[^\s@]+\.[^\s@]+$/;
//   * passwords: the strong rule below, at registration and at a reset.

pub const USERNAME_MIN: usize = 3;
pub const USERNAME_MAX: usize = 20;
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

/// The password of a new account: the strong rule below.
pub fn validate_password(password: &str) -> Result<(), String> {
    if password.is_empty() {
        Err("Enter a password".to_string())
    } else {
        validate_strong_password(password)
    }
}

pub const STRONG_PASSWORD_MIN: usize = 8;
pub const STRONG_PASSWORD_MAX: usize = 128;
/// The characters the server counts as punctuation in a new password.
pub const PASSWORD_PUNCTUATION: &str = "!@#$%^&*(),.?\":{}|<>";
/// Fragments the server refuses anywhere in a new password (any case).
const WEAK_FRAGMENTS: [&str; 4] = ["password", "12345678", "qwerty", "admin"];
pub const STRONG_PASSWORD_HINT: &str =
    "8 to 128 characters with an upper-case letter, a lower-case letter, a digit and one of ! @ # $ % ^ & * ( ) , . ? \" : { } | < >";

/// The rule for every new password (registration and reset):
/// 8-128 characters, an upper- and a lower-case ASCII letter, a digit, one
/// of the listed punctuation characters, and none of a few common words.
pub fn validate_strong_password(password: &str) -> Result<(), String> {
    let length = password.chars().count();
    let mut missing = Vec::new();
    if !password.chars().any(|c| c.is_ascii_uppercase()) {
        missing.push("an upper-case letter");
    }
    if !password.chars().any(|c| c.is_ascii_lowercase()) {
        missing.push("a lower-case letter");
    }
    if !password.chars().any(|c| c.is_ascii_digit()) {
        missing.push("a digit");
    }
    if !password.chars().any(|c| PASSWORD_PUNCTUATION.contains(c)) {
        missing.push("one of ! @ # $ % ^ & * ( ) , . ? \" : { } | < >");
    }
    let lowered = password.to_lowercase();
    if password.is_empty() {
        Err("Enter a new password".to_string())
    } else if length < STRONG_PASSWORD_MIN {
        Err(format!("Password must be at least {} characters", STRONG_PASSWORD_MIN))
    } else if length > STRONG_PASSWORD_MAX {
        Err(format!("Password must be {} characters or fewer", STRONG_PASSWORD_MAX))
    } else if !missing.is_empty() {
        Err(format!("Password needs {}", missing.join(", ")))
    } else if let Some(weak) = WEAK_FRAGMENTS.iter().find(|weak| lowered.contains(**weak)) {
        Err(format!("Password is too common: it contains \"{}\"", weak))
    } else {
        Ok(())
    }
}

/// An emailed code or an offline recovery key: 48 hexadecimal characters.
/// Returns it trimmed and lower-cased, as the server expects.
pub fn parse_security_code(code: &str) -> Result<String, String> {
    let code: String = code.chars().filter(|c| !c.is_whitespace()).collect::<String>().to_lowercase();
    if code.is_empty() {
        Err("Enter the code".to_string())
    } else if code.len() != 48 || !code.chars().all(|c| c.is_ascii_hexdigit()) {
        Err("The code is 48 characters long and uses only 0-9 and a-f. Paste it exactly as you received it".to_string())
    } else {
        Ok(code)
    }
}

pub const CASE_SUBJECT_MIN: usize = 3;
pub const CASE_SUBJECT_MAX: usize = 120;
pub const CASE_MESSAGE_MAX: usize = 2000;

pub fn validate_case_subject(subject: &str) -> Result<(), String> {
    let length = subject.trim().chars().count();
    if length == 0 {
        Err("Enter a subject".to_string())
    } else if length < CASE_SUBJECT_MIN {
        Err(format!("The subject needs at least {} characters", CASE_SUBJECT_MIN))
    } else if length > CASE_SUBJECT_MAX {
        Err(format!("The subject can be at most {} characters", CASE_SUBJECT_MAX))
    } else {
        Ok(())
    }
}

pub fn validate_case_message(message: &str) -> Result<(), String> {
    let length = message.trim().chars().count();
    if length == 0 {
        Err("Write a message".to_string())
    } else if length > CASE_MESSAGE_MAX {
        Err(format!("The message can be at most {} characters", crate::utils::format::chips(CASE_MESSAGE_MAX as i64)))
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

/// The officially assigned ISO 3166-1 alpha-2 codes: the same set the
/// profile service accepts. Reserved and user-assigned codes (ZZ, XK, EU,
/// UK ...) are not in it.
const COUNTRY_CODES: &str = "AD AE AF AG AI AL AM AO AQ AR AS AT AU AW AX AZ BA BB BD BE BF BG BH BI BJ BL BM BN BO BQ BR BS BT BV BW BY BZ CA CC CD CF CG CH CI CK CL CM CN CO CR CU CV CW CX CY CZ DE DJ DK DM DO DZ EC EE EG EH ER ES ET FI FJ FK FM FO FR GA GB GD GE GF GG GH GI GL GM GN GP GQ GR GS GT GU GW GY HK HM HN HR HT HU ID IE IL IM IN IO IQ IR IS IT JE JM JO JP KE KG KH KI KM KN KP KR KW KY KZ LA LB LC LI LK LR LS LT LU LV LY MA MC MD ME MF MG MH MK ML MM MN MO MP MQ MR MS MT MU MV MW MX MY MZ NA NC NE NF NG NI NL NO NP NR NU NZ OM PA PE PF PG PH PK PL PM PN PR PS PT PW PY QA RE RO RS RU RW SA SB SC SD SE SG SH SI SJ SK SL SM SN SO SR SS ST SV SX SY SZ TC TD TF TG TH TJ TK TL TM TN TO TR TT TV TW TZ UA UG UM US UY UZ VA VC VE VG VI VN VU WF WS YE YT ZA ZM ZW";

/// Whether `code` (any case) is an assigned ISO 3166-1 alpha-2 country code.
pub fn is_country_code(code: &str) -> bool {
    let code = code.trim().to_ascii_uppercase();
    code.len() == 2 && COUNTRY_CODES.split(' ').any(|known| known == code)
}

/// The country's English name as the browser knows it, for assigned codes.
#[cfg(target_arch = "wasm32")]
pub fn country_name(code: &str) -> Option<String> {
    use wasm_bindgen::{JsCast, JsValue};
    if !is_country_code(code) {
        return None;
    }
    let code = code.trim().to_ascii_uppercase();
    // new Intl.DisplayNames(["en"], {type: "region"}).of(code)
    let intl = js_sys::Reflect::get(&js_sys::global(), &JsValue::from_str("Intl")).ok()?;
    let constructor: js_sys::Function = js_sys::Reflect::get(&intl, &JsValue::from_str("DisplayNames"))
        .ok()?
        .dyn_into()
        .ok()?;
    let options = js_sys::Object::new();
    js_sys::Reflect::set(&options, &JsValue::from_str("type"), &JsValue::from_str("region")).ok()?;
    let arguments = js_sys::Array::of2(&js_sys::Array::of1(&JsValue::from_str("en")), &options);
    let names = js_sys::Reflect::construct(&constructor, &arguments).ok()?;
    let of: js_sys::Function = js_sys::Reflect::get(&names, &JsValue::from_str("of")).ok()?.dyn_into().ok()?;
    let name = of.call1(&names, &JsValue::from_str(&code)).ok()?.as_string()?;
    (name != code).then_some(name)
}

#[cfg(not(target_arch = "wasm32"))]
pub fn country_name(_code: &str) -> Option<String> {
    None
}

/// Country code for the profile: empty (no country), or an assigned
/// ISO 3166-1 alpha-2 code (sent uppercase).
pub fn validate_country_code(code: &str) -> Result<(), String> {
    let code = code.trim();
    if code.is_empty() || is_country_code(code) {
        Ok(())
    } else if code.len() == 2 && code.chars().all(|c| c.is_ascii_alphabetic()) {
        Err(format!(
            "{} is not an assigned country code. Use an ISO code such as US, GB or DE",
            code.to_ascii_uppercase()
        ))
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
    fn new_account_password_follows_the_strong_rule() {
        assert!(validate_password("").is_err());
        assert!(validate_password("123456").is_err());
        assert_eq!(validate_password("secret1").unwrap_err(), "Password must be at least 8 characters");
        assert_eq!(validate_password("secret12").unwrap_err(), "Password needs an upper-case letter, one of ! @ # $ % ^ & * ( ) , . ? \" : { } | < >");
        assert!(validate_password("Secret12!x").is_ok());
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
        // Reserved, user-assigned and commonly mistaken codes.
        for code in ["ZZ", "XK", "EU", "UK", "AA"] {
            assert!(validate_country_code(code).unwrap_err().contains("not an assigned"), "{code}");
        }
        assert!(validate_country_code("gb").is_ok());
        assert_eq!(COUNTRY_CODES.split(' ').count(), 249);
        assert!(validate_avatar_url("").is_ok());
        assert!(validate_avatar_url("https://example.com/a.png").is_ok());
        assert!(validate_avatar_url("http://example.com").is_ok());
        assert!(validate_avatar_url("ftp://example.com/a.png").is_err());
        assert!(validate_avatar_url("https://").is_err());
        assert!(validate_avatar_url("example.com/a.png").is_err());
    }

    #[test]
    fn strong_password_follows_the_reset_rule() {
        assert!(validate_strong_password("Str0ng!pass9").is_ok());
        assert!(validate_strong_password("").is_err());
        assert!(validate_strong_password("Sh0rt!a").unwrap_err().contains("at least 8"));
        assert!(validate_strong_password("alllower1!").unwrap_err().contains("upper-case"));
        assert!(validate_strong_password("ALLUPPER1!").unwrap_err().contains("lower-case"));
        assert!(validate_strong_password("NoDigits!!").unwrap_err().contains("a digit"));
        // '-' and '_' are not in the server's punctuation set.
        assert!(validate_strong_password("NoPunct-_12").unwrap_err().contains("one of"));
        assert!(validate_strong_password("MyPassword1!").unwrap_err().contains("too common"));
        assert!(validate_strong_password("Xqwerty12!").unwrap_err().contains("qwerty"));
        let long = format!("Aa1!{}", "x".repeat(124));
        assert!(validate_strong_password(&long).is_ok());
        assert!(validate_strong_password(&format!("{}x", long)).unwrap_err().contains("128"));
    }

    #[test]
    fn security_codes_are_48_hex_characters() {
        let code = "0123456789abcdef0123456789abcdef0123456789abcdef";
        assert_eq!(parse_security_code(code).as_deref(), Ok(code));
        assert_eq!(parse_security_code(&format!("  {}\n", code.to_uppercase())).as_deref(), Ok(code));
        assert!(parse_security_code("").is_err());
        assert!(parse_security_code("123456").is_err());
        assert!(parse_security_code(&code.replace('a', "g")).is_err());
    }

    #[test]
    fn case_text_limits() {
        assert!(validate_case_subject("ab").is_err());
        assert!(validate_case_subject("  ab  ").is_err());
        assert!(validate_case_subject("abc").is_ok());
        assert!(validate_case_subject(&"s".repeat(120)).is_ok());
        assert!(validate_case_subject(&"s".repeat(121)).is_err());
        assert!(validate_case_message("  ").is_err());
        assert!(validate_case_message(&"m".repeat(2000)).is_ok());
        assert!(validate_case_message(&"m".repeat(2001)).is_err());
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
