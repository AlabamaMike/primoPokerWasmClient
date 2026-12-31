// Referrals and campaign rewards (`/api/referrals`), and the two optional
// codes a new player can arrive with.
//
// Shapes recorded from the staging server (release a7df43d41f70):
//
// * `GET /referrals` (no query string) answers `{referralCode|null,
//   link|null, stats: {signups, conversions, earned}, conditions: {hands,
//   opponents, window}, enrollment: null | {campaignCode|null, referred,
//   verified, progress: null | {hands, opponents, qualified}}, award: null
//   | {campaignCode, status: pending|paid, amount, transactionId, paidAt},
//   campaigns: [{code, title, starts, ends, welcome, bonus, perSponsor,
//   referralLimitReached, link}]}`. Links are relative to the web app
//   (`/?campaignCode=…&referralCode=…`).
// * `POST /referrals/code {}` answers `{referralCode, link}`; the same code
//   every time. 403 `VERIFICATION_REQUIRED` until the registration mailbox
//   is verified.
// * `POST /referrals/claim {}` answers the award receipt. 403
//   `VERIFICATION_REQUIRED`, 409 `PLAY_REQUIRED`, 409 `REWARD_UNAVAILABLE`,
//   503 `AWARD_PENDING` (capacity is reserved; the same empty claim
//   finishes it), 429 with `Retry-After` (reads and claims share 30 a
//   minute), and the maintenance / financial-freeze refusals.
// * Registration takes optional `referralCode` (20 lower-case hex) and
//   `campaignCode` (4–24 of letters, digits, `_`, `-`, starting with a
//   letter or digit; case-insensitive); 400 `ATTRIBUTION_INVALID` for any
//   code that is malformed, unknown, exhausted or the player's own.
//
// Nothing here is kept beyond the page's memory: the dashboard is read
// when the page opens, and arrival codes live in one in-memory slot that
// is emptied on registration, removal, sign-in and reload. They are never
// written to storage, a log or a URL this client builds for navigation.
use std::cell::RefCell;

use serde_json::{json, Value};

use crate::services::api::{self, Auth};
use crate::types::PokerError;

/// The two arrival query fields.
pub const REFERRAL_FIELD: &str = "referralCode";
pub const CAMPAIGN_FIELD: &str = "campaignCode";

fn whole(value: Option<&Value>) -> u64 {
    value.and_then(|value| value.as_u64().or_else(|| value.as_f64().filter(|n| n.is_finite() && *n >= 0.0).map(|n| n as u64))).unwrap_or(0)
}

fn text(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::trim).filter(|text| !text.is_empty()).map(str::to_string)
}

/// A personal referral code as the server issues it: 20 lower-case
/// hexadecimal characters. Typed capitals are accepted and lowered.
pub fn clean_referral(code: &str) -> Option<String> {
    let code = code.trim().to_ascii_lowercase();
    (code.len() == 20 && code.chars().all(|c| c.is_ascii_hexdigit())).then_some(code)
}

/// A campaign code: 4–24 characters, letters, digits, `_` and `-`, first
/// one a letter or digit. Sent in capitals (the server ignores case).
pub fn clean_campaign(code: &str) -> Option<String> {
    let code = code.trim().to_ascii_uppercase();
    let mut chars = code.chars();
    let first = chars.next()?;
    ((4..=24).contains(&code.len()) && first.is_ascii_alphanumeric() && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')).then_some(code)
}

/// The codes a new player arrived with (or typed), as text for review.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Attribution {
    pub referral: Option<String>,
    pub campaign: Option<String>,
}

impl Attribution {
    pub fn is_empty(&self) -> bool {
        self.referral.is_none() && self.campaign.is_none()
    }

    /// Read the two fields from a query string (`?a=b&…`, with or without
    /// the question mark). Empty values count as absent; the text is kept
    /// as it arrived so the player can review and correct it.
    pub fn from_query(query: &str) -> Self {
        let mut found = Attribution::default();
        for pair in query.trim_start_matches('?').split('&') {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            let value = js_decode(value);
            let value = value.trim();
            if value.is_empty() || value.len() > 64 {
                continue;
            }
            match key {
                REFERRAL_FIELD if found.referral.is_none() => found.referral = Some(value.to_string()),
                CAMPAIGN_FIELD if found.campaign.is_none() => found.campaign = Some(value.to_string()),
                _ => {}
            }
        }
        found
    }
}

/// Percent-decoding without the browser (so tests can run natively);
/// anything that does not decode is kept as typed.
fn js_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'+' => out.push(b' '),
            b'%' if index + 3 <= bytes.len() && value.is_char_boundary(index + 1) && value.is_char_boundary(index + 3) => {
                match u8::from_str_radix(&value[index + 1..index + 3], 16) {
                    Ok(byte) => {
                        out.push(byte);
                        index += 2;
                    }
                    Err(_) => out.push(b'%'),
                }
            }
            byte => out.push(byte),
        }
        index += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| value.to_string())
}

/// The query string without the two arrival fields (other fields are kept
/// in order), with its leading `?`, or empty when nothing is left.
pub fn query_without_codes(query: &str) -> String {
    let kept: Vec<&str> = query
        .trim_start_matches('?')
        .split('&')
        .filter(|pair| !pair.is_empty())
        .filter(|pair| {
            let key = pair.split_once('=').map(|(key, _)| key).unwrap_or(pair);
            key != REFERRAL_FIELD && key != CAMPAIGN_FIELD
        })
        .collect();
    if kept.is_empty() {
        String::new()
    } else {
        format!("?{}", kept.join("&"))
    }
}

thread_local! {
    static ARRIVAL: RefCell<Attribution> = RefCell::new(Attribution::default());
}

/// Take the arrival codes out of the address bar: call once when the app
/// starts, before anything else reads the location. The codes go to the
/// in-memory slot (only when nobody is signed in: an existing account
/// cannot add attribution) and the address is rewritten without them at
/// once, without a history entry. Returns true when codes were found.
pub fn capture_arrival() -> bool {
    let Some(window) = web_sys::window() else { return false };
    let location = window.location();
    let Ok(query) = location.search() else { return false };
    let found = Attribution::from_query(&query);
    if query_without_codes(&query) != query {
        let path = location.pathname().unwrap_or_else(|_| "/".to_string());
        let hash = location.hash().unwrap_or_default();
        let clean = format!("{}{}{}", path, query_without_codes(&query), hash);
        if let Ok(history) = window.history() {
            let _ = history.replace_state_with_url(&wasm_bindgen::JsValue::NULL, "", Some(&clean));
        }
    }
    if found.is_empty() {
        return false;
    }
    let signed_in = crate::services::auth_service::is_signed_in();
    ARRIVAL.with(|slot| *slot.borrow_mut() = if signed_in { Attribution::default() } else { found });
    NOTE.with(|note| note.set(if signed_in { Arrived::SignedIn } else { Arrived::New }));
    // The codes are for one signup: any sign-in ends that.
    gloo_events::EventListener::new(&window, api::SESSION_EVENT, |_| {
        if crate::services::auth_service::is_signed_in() {
            clear_arrival();
        }
    })
    .forget();
    true
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Arrived {
    No,
    /// A signed-out visitor with codes: show the registration form once.
    New,
    /// A signed-in player opened a link: the codes were dropped; say so once.
    SignedIn,
}

thread_local! {
    static NOTE: std::cell::Cell<Arrived> = const { std::cell::Cell::new(Arrived::No) };
}

/// True from the moment a signed-out visitor arrived with codes until the
/// registration form has been shown once (`arrival_shown`).
pub fn arrival_redirect() -> bool {
    NOTE.with(|note| note.get() == Arrived::New) && !arrival().is_empty()
}

/// The registration form is on screen: the visitor is not sent there again.
pub fn arrival_shown() {
    NOTE.with(|note| {
        if note.get() == Arrived::New {
            note.set(Arrived::No);
        }
    });
}

/// True once, right after a signed-in player opened a referral or offer
/// link (which cannot be applied to an existing account).
pub fn take_ignored_arrival() -> bool {
    NOTE.with(|note| note.replace(Arrived::No) == Arrived::SignedIn)
}

/// The codes waiting for this signup, if any.
pub fn arrival() -> Attribution {
    ARRIVAL.with(|slot| slot.borrow().clone())
}

/// Forget the arrival codes: after a registration, a removal, or a sign-in.
pub fn clear_arrival() {
    ARRIVAL.with(|slot| *slot.borrow_mut() = Attribution::default());
}

/// One current offer.
#[derive(Debug, Clone, PartialEq)]
pub struct Campaign {
    pub code: String,
    pub title: String,
    pub starts: f64,
    pub ends: f64,
    /// Play chips for the new player.
    pub welcome: u64,
    /// Play chips for the sponsor of a referred new player.
    pub bonus: u64,
    pub per_sponsor: u64,
    /// The player has used up this offer's referral rewards: the link then
    /// carries the campaign only ("direct offer").
    pub referral_limit_reached: bool,
    /// Relative to the web app.
    pub link: Option<String>,
}

/// How far the qualifying play is (capped at the requirement).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    pub hands: u64,
    pub opponents: u64,
    /// About play only: verification and capacity are separate.
    pub qualified: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Enrollment {
    /// `None`: attribution to a sponsor only, with no offer attached.
    pub campaign_code: Option<String>,
    pub referred: bool,
    pub verified: bool,
    /// `None` when there is no campaign or the award already exists.
    pub progress: Option<Progress>,
}

/// The receipt of a welcome reward.
#[derive(Debug, Clone, PartialEq)]
pub struct Award {
    pub campaign_code: String,
    /// True once the chips are in the wallet; false while reserved.
    pub paid: bool,
    pub amount: u64,
    pub transaction_id: Option<String>,
    pub paid_at: Option<f64>,
}

impl Award {
    pub fn parse(value: &Value) -> Option<Self> {
        let status = value.get("status").and_then(Value::as_str)?;
        Some(Award {
            campaign_code: text(value, "campaignCode")?,
            paid: status == "paid",
            amount: whole(value.get("amount")),
            transaction_id: text(value, "transactionId"),
            paid_at: value.get("paidAt").and_then(Value::as_f64),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Conditions {
    pub hands: u64,
    pub opponents: u64,
    pub window: u64,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Dashboard {
    pub referral_code: Option<String>,
    pub link: Option<String>,
    pub signups: u64,
    pub conversions: u64,
    /// Play chips earned as a sponsor.
    pub earned: u64,
    pub conditions: Conditions,
    pub enrollment: Option<Enrollment>,
    pub award: Option<Award>,
    pub campaigns: Vec<Campaign>,
}

impl Dashboard {
    pub fn parse(value: &Value) -> Option<Self> {
        let stats = value.get("stats")?;
        let conditions = value.get("conditions").cloned().unwrap_or(Value::Null);
        let enrollment = value.get("enrollment").filter(|enrollment| enrollment.is_object()).map(|enrollment| Enrollment {
            campaign_code: text(enrollment, "campaignCode"),
            referred: enrollment.get("referred").and_then(Value::as_bool).unwrap_or(false),
            verified: enrollment.get("verified").and_then(Value::as_bool).unwrap_or(false),
            progress: enrollment.get("progress").filter(|progress| progress.is_object()).map(|progress| Progress {
                hands: whole(progress.get("hands")),
                opponents: whole(progress.get("opponents")),
                qualified: progress.get("qualified").and_then(Value::as_bool).unwrap_or(false),
            }),
        });
        let campaigns = value
            .get("campaigns")
            .and_then(Value::as_array)
            .map(|campaigns| {
                campaigns
                    .iter()
                    .filter_map(|campaign| {
                        let code = text(campaign, "code")?;
                        Some(Campaign {
                            title: text(campaign, "title").unwrap_or_else(|| code.clone()),
                            code,
                            starts: campaign.get("starts").and_then(Value::as_f64).unwrap_or(0.0),
                            ends: campaign.get("ends").and_then(Value::as_f64)?,
                            welcome: whole(campaign.get("welcome")),
                            bonus: whole(campaign.get("bonus")),
                            per_sponsor: whole(campaign.get("perSponsor")),
                            referral_limit_reached: campaign.get("referralLimitReached").and_then(Value::as_bool).unwrap_or(false),
                            link: text(campaign, "link"),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        Some(Dashboard {
            referral_code: text(value, "referralCode"),
            link: text(value, "link"),
            signups: whole(stats.get("signups")),
            conversions: whole(stats.get("conversions")),
            earned: whole(stats.get("earned")),
            conditions: Conditions { hands: whole(conditions.get("hands")), opponents: whole(conditions.get("opponents")), window: whole(conditions.get("window")) },
            enrollment,
            award: value.get("award").and_then(Award::parse),
            campaigns,
        })
    }

    pub fn campaign(&self, code: &str) -> Option<&Campaign> {
        self.campaigns.iter().find(|campaign| campaign.code.eq_ignore_ascii_case(code))
    }
}

/// A server link made absolute against this web app's origin. `None`
/// unless the link is a path on this app that carries nothing but the two
/// documented fields with well-formed codes (so a share button can never
/// hand out some other address).
pub fn share_url(origin: &str, link: &str) -> Option<String> {
    let origin = origin.trim_end_matches('/');
    let query = link.strip_prefix("/?")?;
    if origin.is_empty() || query.is_empty() {
        return None;
    }
    let mut parts = Vec::new();
    for pair in query.split('&') {
        let (key, value) = pair.split_once('=')?;
        let value = match key {
            REFERRAL_FIELD => clean_referral(value)?,
            CAMPAIGN_FIELD => clean_campaign(value)?,
            _ => return None,
        };
        parts.push(format!("{}={}", key, value));
    }
    Some(format!("{}/?{}", origin, parts.join("&")))
}

/// This page's origin (`https://host`).
pub fn origin() -> Option<String> {
    web_sys::window().and_then(|window| window.location().origin().ok()).filter(|origin| origin.starts_with("http"))
}

/// Why a referral request was refused.
#[derive(Debug, Clone, PartialEq)]
pub enum Refusal {
    /// 403 `VERIFICATION_REQUIRED`.
    VerificationRequired,
    /// 409 `PLAY_REQUIRED`.
    PlayRequired,
    /// 409 `REWARD_UNAVAILABLE`.
    RewardUnavailable,
    /// 503 `AWARD_PENDING`: reserved, not yet paid. Seconds to wait if said.
    AwardPending(Option<u64>),
    /// 400: the request was not acceptable as sent.
    Invalid,
    Busy(Option<u64>),
    SignedOut,
    /// Maintenance or a financial freeze, with its sentence.
    Paused(&'static str),
    Unreachable,
    Other(String),
}

impl Refusal {
    pub fn text(&self) -> String {
        match self {
            Refusal::VerificationRequired => "Verify the email address you registered with first. You can do that under Account security.".to_string(),
            Refusal::PlayRequired => "The qualifying hands are not complete yet. Nothing was paid. Play more public cash hands and check your progress again.".to_string(),
            Refusal::RewardUnavailable => "No reward is available for this account right now. Signing up with a code does not by itself entitle an account to chips: the offer may have ended or run out, or this account may not qualify. Your details below have been read again.".to_string(),
            Refusal::AwardPending(_) => "Your reward is reserved but the payment has not gone through yet. Nothing is lost and it cannot be paid twice. Use \u{201c}Try the claim again\u{201d} in a moment; the server also finishes reserved rewards by itself within about ten minutes.".to_string(),
            Refusal::Invalid => "The server did not accept this request as this app sent it. Nothing was changed. Reload the page and try again.".to_string(),
            Refusal::Busy(Some(seconds)) => format!("Too many referral requests in a short time. Try again in {} seconds.", seconds.max(&1)),
            Refusal::Busy(None) => "Too many referral requests in a short time. Try again in a minute.".to_string(),
            Refusal::SignedOut => "Your session has ended. Sign in again.".to_string(),
            Refusal::Paused(text) => format!("{} No reward can be paid until then, and nothing else takes its place.", text),
            Refusal::Unreachable => "No answer came back from the server, so this app does not know whether the request was carried out. Your details are being read again.".to_string(),
            Refusal::Other(message) => message.clone(),
        }
    }
}

/// Sort a failed request (pure: what the error carried goes in).
pub fn refusal_from(code: Option<&str>, status: Option<u16>, retry_after: Option<u64>, message: &str) -> Refusal {
    match (code, status) {
        (Some("VERIFICATION_REQUIRED"), _) => Refusal::VerificationRequired,
        (Some("PLAY_REQUIRED"), _) => Refusal::PlayRequired,
        (Some("REWARD_UNAVAILABLE"), _) => Refusal::RewardUnavailable,
        (Some("AWARD_PENDING"), _) => Refusal::AwardPending(retry_after),
        (Some("INVALID_INPUT" | "INVALID_QUERY"), _) => Refusal::Invalid,
        (Some("RATE_LIMIT_EXCEEDED"), _) | (_, Some(429)) => Refusal::Busy(retry_after),
        (_, Some(401)) => Refusal::SignedOut,
        (Some(code), _) if crate::services::status_service::explain(code).is_some() => {
            Refusal::Paused(crate::services::status_service::explain(code).unwrap_or_default())
        }
        (None, None) => Refusal::Unreachable,
        (_, Some(400)) => Refusal::Invalid,
        _ => Refusal::Other(message.to_string()),
    }
}

fn refusal(error: &PokerError) -> Refusal {
    let message = match error {
        PokerError::GameError(message)
        | PokerError::AuthenticationError(message)
        | PokerError::NetworkError(message)
        | PokerError::WebSocketError(message)
        | PokerError::Unknown(message) => message.clone(),
        PokerError::SerializationError(_) => "The server sent an answer this app could not read.".to_string(),
    };
    let code = api::error_code(error);
    let sorted = refusal_from(code.as_deref(), api::error_status(error), api::retry_after_seconds(error), &message);
    if matches!(sorted, Refusal::Paused(_)) {
        if let Some(code) = &code {
            crate::services::status_service::rejected(code);
        }
    }
    sorted
}

fn unreadable() -> Refusal {
    Refusal::Other("The server sent an answer this app could not read.".to_string())
}

/// The player's referral dashboard.
pub async fn dashboard() -> Result<Dashboard, Refusal> {
    let value = api::get::<Value>("/api/referrals", Auth::Bearer).await.map_err(|error| refusal(&error))?;
    Dashboard::parse(&value).ok_or_else(unreadable)
}

/// Issue (or read back) the player's personal code. Read the dashboard
/// again afterwards for the campaign links that include it.
pub async fn issue_code() -> Result<String, Refusal> {
    let value = api::post::<Value, Value>("/api/referrals/code", &json!({}), Auth::Bearer).await.map_err(|error| refusal(&error))?;
    text(&value, "referralCode").ok_or_else(unreadable)
}

/// Claim the player's own welcome reward: always the same empty request,
/// sent once per call. Never called for anyone else.
pub async fn claim() -> Result<Award, Refusal> {
    let value = api::post::<Value, Value>("/api/referrals/claim", &json!({}), Auth::Bearer).await.map_err(|error| refusal(&error))?;
    let award = Award::parse(&value).ok_or_else(unreadable)?;
    if award.paid {
        // The wallet and its history changed.
        api::notify(api::WALLET_EVENT);
    }
    Ok(award)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CODE: &str = "0123456789abcdef0123";

    #[test]
    fn codes_are_checked_like_the_server_checks_them() {
        assert_eq!(clean_referral(" 0123456789ABCDEF0123 "), Some(CODE.to_string()));
        assert_eq!(clean_referral("0123456789abcdef012"), None);
        assert_eq!(clean_referral("0123456789abcdef012g"), None);
        assert_eq!(clean_campaign("spring"), Some("SPRING".to_string()));
        assert_eq!(clean_campaign("a_b-1"), Some("A_B-1".to_string()));
        assert_eq!(clean_campaign("abc"), None);
        assert_eq!(clean_campaign("_abc"), None);
        assert_eq!(clean_campaign("abcd efg"), None);
        assert_eq!(clean_campaign(&"A".repeat(25)), None);
    }

    #[test]
    fn arrival_reads_only_the_two_fields() {
        let found = Attribution::from_query(&format!("?utm=x&campaignCode=SPRING&referralCode={}&token=secret", CODE));
        assert_eq!(found, Attribution { referral: Some(CODE.to_string()), campaign: Some("SPRING".to_string()) });
        assert!(Attribution::from_query("?campaignCode=&referralCode=%20").is_empty());
        assert!(Attribution::from_query("").is_empty());
        // Kept as typed for review, even when it will not validate.
        assert_eq!(Attribution::from_query("referralCode=not%2Dhex").referral.as_deref(), Some("not-hex"));
        assert_eq!(Attribution::from_query("campaignCode=A&campaignCode=B").campaign.as_deref(), Some("A"));
    }

    #[test]
    fn the_address_is_cleared_of_codes_and_nothing_else() {
        assert_eq!(query_without_codes(&format!("?campaignCode=SPRING&referralCode={}", CODE)), "");
        assert_eq!(query_without_codes("?a=1&campaignCode=SPRING&b=2"), "?a=1&b=2");
        assert_eq!(query_without_codes("?a=1"), "?a=1");
        assert_eq!(query_without_codes(""), "");
        assert_eq!(query_without_codes("?referralCode"), "");
    }

    #[test]
    fn share_links_stay_on_this_app() {
        let origin = "https://play.example";
        assert_eq!(share_url(origin, &format!("/?referralCode={}", CODE)), Some(format!("https://play.example/?referralCode={}", CODE)));
        assert_eq!(
            share_url("https://play.example/", &format!("/?campaignCode=SPRING&referralCode={}", CODE)),
            Some(format!("https://play.example/?campaignCode=SPRING&referralCode={}", CODE))
        );
        assert_eq!(share_url(origin, "/?campaignCode=SPRING"), Some("https://play.example/?campaignCode=SPRING".to_string()));
        assert_eq!(share_url(origin, "//evil.example/?campaignCode=SPRING"), None);
        assert_eq!(share_url(origin, "https://evil.example/?campaignCode=SPRING"), None);
        assert_eq!(share_url(origin, "/?campaignCode=SPRING&next=//evil"), None);
        assert_eq!(share_url(origin, "/?referralCode=short"), None);
        assert_eq!(share_url("", "/?campaignCode=SPRING"), None);
    }

    fn sample() -> Value {
        json!({
            "referralCode": CODE, "link": format!("/?referralCode={}", CODE),
            "stats": {"signups": 3, "conversions": 1, "earned": 200},
            "conditions": {"hands": 5, "opponents": 2, "window": 100},
            "enrollment": {"campaignCode": "SPRING", "referred": true, "verified": false, "progress": {"hands": 3, "opponents": 2, "qualified": false}},
            "award": null,
            "campaigns": [
                {"code": "SPRING", "title": "Spring welcome", "starts": 1000.0, "ends": 9000.0, "welcome": 500, "bonus": 200, "perSponsor": 5,
                 "referralLimitReached": false, "link": format!("/?campaignCode=SPRING&referralCode={}", CODE)},
                {"code": "FULL", "title": "Direct", "starts": 1000.0, "ends": 9000.0, "welcome": 100, "bonus": 0, "perSponsor": 1,
                 "referralLimitReached": true, "link": "/?campaignCode=FULL"},
                {"title": "no code"}
            ]
        })
    }

    #[test]
    fn reads_the_documented_dashboard() {
        let board = Dashboard::parse(&sample()).expect("dashboard");
        assert_eq!((board.signups, board.conversions, board.earned), (3, 1, 200));
        assert_eq!(board.conditions, Conditions { hands: 5, opponents: 2, window: 100 });
        assert_eq!(board.campaigns.len(), 2);
        assert!(board.campaign("spring").is_some_and(|campaign| campaign.welcome == 500 && campaign.bonus == 200 && !campaign.referral_limit_reached));
        assert!(board.campaigns[1].referral_limit_reached);
        let enrollment = board.enrollment.expect("enrollment");
        assert_eq!(enrollment.progress, Some(Progress { hands: 3, opponents: 2, qualified: false }));
        assert!(enrollment.referred && !enrollment.verified);
        assert_eq!(board.award, None);
    }

    #[test]
    fn reads_the_staging_dashboard_of_a_new_account() {
        let value = json!({"referralCode": null, "link": null, "stats": {"signups": 0, "conversions": 0, "earned": 0},
            "conditions": {"hands": 5, "opponents": 2, "window": 100}, "enrollment": null, "award": null, "campaigns": []});
        let board = Dashboard::parse(&value).expect("dashboard");
        assert_eq!(board.referral_code, None);
        assert_eq!(board.enrollment, None);
        assert!(board.campaigns.is_empty());
    }

    #[test]
    fn receipts_say_whether_the_chips_arrived() {
        let paid = Award::parse(&json!({"campaignCode": "SPRING", "status": "paid", "amount": 500, "transactionId": "tx1", "paidAt": 5000.0})).unwrap();
        assert!(paid.paid && paid.amount == 500 && paid.transaction_id.as_deref() == Some("tx1"));
        let pending = Award::parse(&json!({"campaignCode": "SPRING", "status": "pending", "amount": 500, "transactionId": null, "paidAt": null})).unwrap();
        assert!(!pending.paid && pending.transaction_id.is_none());
        assert_eq!(Award::parse(&json!({"amount": 5})), None);
    }

    #[test]
    fn every_documented_refusal_is_told_apart() {
        assert_eq!(refusal_from(Some("VERIFICATION_REQUIRED"), Some(403), None, ""), Refusal::VerificationRequired);
        assert_eq!(refusal_from(Some("PLAY_REQUIRED"), Some(409), None, ""), Refusal::PlayRequired);
        assert_eq!(refusal_from(Some("REWARD_UNAVAILABLE"), Some(409), None, ""), Refusal::RewardUnavailable);
        assert_eq!(refusal_from(Some("AWARD_PENDING"), Some(503), Some(10), ""), Refusal::AwardPending(Some(10)));
        assert_eq!(refusal_from(None, Some(429), Some(4), ""), Refusal::Busy(Some(4)));
        assert_eq!(refusal_from(None, Some(401), None, ""), Refusal::SignedOut);
        assert_eq!(refusal_from(None, None, None, ""), Refusal::Unreachable);
        assert!(matches!(refusal_from(Some("FINANCIAL_FREEZE"), Some(503), None, ""), Refusal::Paused(_) | Refusal::Other(_)));
        for refusal in [Refusal::VerificationRequired, Refusal::PlayRequired, Refusal::RewardUnavailable, Refusal::AwardPending(None)] {
            assert!(!refusal.text().contains('$') && !refusal.text().to_lowercase().contains("deposit"));
        }
    }
}
