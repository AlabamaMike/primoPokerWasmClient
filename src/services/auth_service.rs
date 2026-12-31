// Account service - login, registration, profile and wallet against the
// serverless backend (`/api/auth/*`, `/api/players/me`, `/api/wallet*`).
use std::collections::HashMap;

use chrono::{DateTime, Utc};
use gloo_storage::{LocalStorage, Storage};
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::services::api::{self, Auth, Tokens, USER_KEY};
use crate::types::{PokerError, User};

/// Display names are a client-side nicety: the backend has no such field, so
/// they are kept per account in this browser.
const DISPLAY_NAMES_KEY: &str = "primo_poker_display_names";

thread_local! {
    /// Set once this page load has seen that the backend has no profiles,
    /// so the lookup is not repeated on every refresh.
    static PROFILES_MISSING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// The account whose server profile this page load has already read
    /// (or is reading) for the stored user.
    static PROFILE_READ_FOR: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

#[derive(Deserialize)]
struct AuthResponse {
    user: BackendUser,
    tokens: Tokens,
}

/// Player record as the backend returns it from login/register/profile.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BackendUser {
    id: Uuid,
    username: String,
    #[serde(default)]
    email: String,
    #[serde(default)]
    chip_count: f64,
    #[serde(default)]
    created_at: Option<DateTime<Utc>>,
}

impl BackendUser {
    fn into_user(self, previous: Option<&User>) -> User {
        let display_name = saved_display_name(&self.id).unwrap_or_else(|| self.username.clone());
        let previous = previous.filter(|user| user.id == self.id);
        User {
            id: self.id,
            username: self.username,
            email: self.email,
            display_name,
            avatar_url: None,
            chips: previous.map(|user| user.chips).unwrap_or(self.chip_count as i64),
            balance: previous.map(|user| user.balance).unwrap_or(self.chip_count as i64),
            wallet_known: previous.is_some_and(|user| user.wallet_known),
            level: 1,
            experience: 0,
            created_at: self
                .created_at
                .or(previous.map(|user| user.created_at))
                .unwrap_or_else(Utc::now),
            last_active: Utc::now(),
        }
    }
}

/// One entry of `GET /api/wallet/transactions`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WalletTransaction {
    #[serde(default)]
    pub id: String,
    #[serde(rename = "type", default)]
    pub kind: String,
    /// Signed on newer backends (withdrawals are negative), unsigned on older ones.
    #[serde(default)]
    pub amount: f64,
    /// Chips after the transaction. On current rows (those with
    /// `total_balance`) this is the spendable amount; on older rows it is the
    /// gross balance including reserved chips. See `balance_after`.
    #[serde(default)]
    pub balance: Option<f64>,
    /// Everything owned after the transaction, reserved chips included.
    /// Missing on rows recorded before the server kept it.
    #[serde(default)]
    pub total_balance: Option<f64>,
    /// Chips reserved for tables and tournaments after the transaction.
    #[serde(default)]
    pub frozen_amount: Option<f64>,
    #[serde(default)]
    pub table_id: Option<String>,
    /// Name of the cash table or tournament the chips moved to or from.
    #[serde(default)]
    pub table_name: Option<String>,
    /// `true` when the row belongs to a tournament. Kept loose: the server
    /// sends a flag, and a name or object would be understood too.
    #[serde(default)]
    pub tournament: Option<Value>,
    /// RFC 3339; older backends send that, newer ones send epoch milliseconds.
    #[serde(default, deserialize_with = "timestamp_text")]
    pub timestamp: String,
    #[serde(default)]
    pub description: String,
}

/// What a transaction row says about the chips left afterwards.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BalanceAfter {
    /// Current rows: spendable chips, chips reserved, and their sum.
    Split { spendable: i64, reserved: i64, total: i64 },
    /// Older rows: one gross figure that includes reserved chips.
    Gross(i64),
    Unknown,
}

impl WalletTransaction {
    pub fn balance_after(&self) -> BalanceAfter {
        match (self.balance, self.total_balance) {
            (Some(spendable), Some(total)) => BalanceAfter::Split {
                spendable: spendable.round() as i64,
                reserved: self
                    .frozen_amount
                    .unwrap_or(total - spendable)
                    .max(0.0)
                    .round() as i64,
                total: total.round() as i64,
            },
            (None, Some(total)) => {
                let reserved = self.frozen_amount.unwrap_or(0.0).max(0.0);
                BalanceAfter::Split {
                    spendable: (total - reserved).round() as i64,
                    reserved: reserved.round() as i64,
                    total: total.round() as i64,
                }
            }
            (Some(gross), None) => BalanceAfter::Gross(gross.round() as i64),
            (None, None) => BalanceAfter::Unknown,
        }
    }

    pub fn is_tournament(&self) -> bool {
        match &self.tournament {
            Some(Value::Bool(flag)) => *flag,
            Some(Value::String(name)) => !name.trim().is_empty(),
            Some(Value::Object(_)) => true,
            _ => false,
        }
    }

    /// The table or tournament name, when the row carries one.
    pub fn place_name(&self) -> Option<String> {
        let from_tournament = match &self.tournament {
            Some(Value::String(name)) => Some(name.clone()),
            Some(Value::Object(event)) => event.get("name").and_then(Value::as_str).map(str::to_string),
            _ => None,
        };
        self.table_name
            .clone()
            .or(from_tournament)
            .map(|name| name.trim().to_string())
            .filter(|name| !name.is_empty())
    }

    /// Row label: tournament rows are named as such.
    pub fn label(&self) -> String {
        match (self.is_tournament(), self.kind.as_str()) {
            (true, "buy_in") => "Tournament entry".to_string(),
            (true, "cash_out") => "Tournament settlement".to_string(),
            (false, "buy_in") if self.place_name().is_some() => "Table buy-in".to_string(),
            (false, "cash_out") if self.place_name().is_some() => "Table cash-out".to_string(),
            _ => crate::utils::format::transaction_label(&self.kind),
        }
    }

    /// What to show under "Details": the table or tournament by name, else
    /// the server's description. Never an id.
    pub fn details(&self) -> String {
        match self.place_name() {
            Some(name) if self.is_tournament() => format!("Tournament: {}", name),
            Some(name) => format!("Table: {}", name),
            None => {
                let description = self.description.trim();
                // The label already says as much for plain rows.
                if description.eq_ignore_ascii_case(&self.label()) {
                    String::new()
                } else {
                    description.to_string()
                }
            }
        }
    }
}

fn timestamp_text<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    Ok(match Value::deserialize(deserializer)? {
        Value::String(text) => text,
        Value::Number(number) => number
            .as_f64()
            .and_then(|millis| DateTime::<Utc>::from_timestamp_millis(millis as i64))
            .map(|moment| moment.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
            .unwrap_or_default(),
        _ => String::new(),
    })
}

/// `GET /api/wallet`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Wallet {
    /// Everything the player owns, including chips reserved for tables and
    /// tournaments.
    #[serde(default)]
    pub balance: f64,
    #[serde(default)]
    pub currency: String,
    /// Chips reserved for cash-table seats and tournament entries.
    #[serde(default)]
    pub frozen: f64,
}

impl Wallet {
    /// Chips that can be spent now: the balance without reserved chips. This
    /// is the figure `/api/players/me` reports as `chipCount`.
    pub fn spendable(&self) -> i64 {
        (self.balance - self.frozen).max(0.0) as i64
    }

    pub fn reserved(&self) -> i64 {
        self.frozen.max(0.0) as i64
    }
}

/// The wallet is `{balance,..}` on older backends and `{wallet:{balance,..}}`
/// on newer ones.
fn wallet_from(value: Value) -> Result<Wallet, PokerError> {
    let inner = match value.get("wallet") {
        Some(inner) if inner.is_object() => inner.clone(),
        _ => value,
    };
    serde_json::from_value(inner).map_err(PokerError::SerializationError)
}

/// Transactions are a bare array on older backends and `{transactions:[..]}`
/// on newer ones. Newest first.
fn transactions_from(value: Value) -> Result<Vec<WalletTransaction>, PokerError> {
    let list = match value.get("transactions") {
        Some(list) if list.is_array() => list.clone(),
        _ => value,
    };
    let mut transactions: Vec<WalletTransaction> =
        serde_json::from_value(list).map_err(PokerError::SerializationError)?;
    transactions.sort_by(|a, b| b.timestamp.cmp(&a.timestamp));
    Ok(transactions)
}

/// `GET /api/profiles/me` on backends that have profiles.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerProfile {
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub bio: String,
    #[serde(default)]
    pub is_public: bool,
    /// Two uppercase letters, when set.
    #[serde(default)]
    pub country_code: Option<String>,
    /// An http(s) address, when set.
    #[serde(default)]
    pub avatar_url: Option<String>,
}

/// Fields to change with `PUT /api/profiles/me`; `None` leaves a field as it is.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProfileChange {
    pub display_name: Option<String>,
    pub bio: Option<String>,
    pub is_public: Option<bool>,
    pub country_code: Option<String>,
    pub avatar_url: Option<String>,
}

impl ProfileChange {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    fn body(&self) -> Value {
        let mut body = serde_json::Map::new();
        if let Some(display_name) = &self.display_name {
            body.insert("displayName".to_string(), json!(display_name.trim()));
        }
        if let Some(bio) = &self.bio {
            body.insert("bio".to_string(), json!(bio.trim()));
        }
        if let Some(is_public) = self.is_public {
            body.insert("isPublic".to_string(), json!(is_public));
        }
        // An empty value removes the field: the server takes `null` (or "")
        // and then leaves the field out of what it returns.
        if let Some(country_code) = &self.country_code {
            let code = country_code.trim().to_uppercase();
            body.insert("countryCode".to_string(), if code.is_empty() { Value::Null } else { json!(code) });
        }
        if let Some(avatar_url) = &self.avatar_url {
            let address = avatar_url.trim();
            body.insert("avatarUrl".to_string(), if address.is_empty() { Value::Null } else { json!(address) });
        }
        Value::Object(body)
    }
}

/// Periods the statistics endpoint accepts, as `(query value, label)`.
pub const STATISTICS_PERIODS: [(&str, &str); 5] = [
    ("all_time", "All time"),
    ("daily", "Today"),
    ("weekly", "This week"),
    ("monthly", "This month"),
    ("yearly", "This year"),
];

/// Game types the statistics endpoint accepts, as `(query value, label)`.
pub const STATISTICS_GAME_TYPES: [(&str, &str); 4] = [
    ("all", "All games"),
    ("cash", "Cash games"),
    ("tournament", "Tournaments"),
    ("sit_n_go", "Sit & go"),
];

/// What `/api/players/:id/statistics` had to say.
#[derive(Debug, Clone, PartialEq)]
pub enum Statistics {
    /// The server has recorded nothing for this player yet.
    None,
    /// Numeric statistics as `(label, value)` pairs, in the server's order.
    Recorded(Vec<(String, String)>),
    /// This backend has no statistics endpoint.
    Unsupported,
    /// The server answers, but not in a way a web page is allowed to read.
    Unreadable,
}

/// The browser was not allowed to complete the request (see `api::send`).
fn is_refused(error: &PokerError) -> bool {
    matches!(error, PokerError::GameError(message) if message == api::BROWSER_REFUSED_MESSAGE)
}

fn is_missing_endpoint(error: &PokerError) -> bool {
    matches!(error, PokerError::GameError(message) if message.contains("Endpoint not found")
        || message.starts_with("Request failed with status 404"))
}

/// Turn a statistics answer into display rows.
///
/// The current server sends `statistics` as a one-row list for the requested
/// period and game type; it is shown with fixed labels, and a selection with
/// nothing recorded gets no rows. Any other shape falls back to listing
/// every number and short string, skipping ids and timestamps.
///
/// Per the backend guide: `winRate` is big blinds per 100 hands (not a
/// percentage), `handsWonPercent` is the share of hands won, `vpip` and `pfr`
/// are percentages of `trackedHands`, and `tournamentPrizes` is a gross
/// payout that must never be added to the net `winnings`.
fn statistics_rows(value: &Value) -> Vec<(String, String)> {
    let inner = value.get("statistics").or_else(|| value.get("stats"));
    if let Some(rows) = inner.and_then(Value::as_array) {
        let text = |row: &Value, key: &str| row.get(key).and_then(Value::as_str).map(str::to_string);
        let wanted = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_string);
        let (period, game_type) = (
            wanted("period").unwrap_or_else(|| "all_time".to_string()),
            wanted("gameType").unwrap_or_else(|| "all".to_string()),
        );
        let row = rows
            .iter()
            .find(|row| {
                text(row, "period").as_deref() == Some(period.as_str())
                    && text(row, "gameType").as_deref() == Some(game_type.as_str())
            })
            .or_else(|| rows.first());
        let Some(row) = row else { return Vec::new() };
        let number = |key: &str| row.get(key).and_then(Value::as_f64);
        let hands = number("handsPlayed").unwrap_or(0.0);
        let events = number("tournamentsPlayed").unwrap_or(0.0);
        if hands <= 0.0 && events <= 0.0 {
            return Vec::new();
        }
        let whole = |n: f64| crate::utils::format::chips(n.round() as i64);
        let signed = |n: f64| crate::utils::format::signed_chips(n.round() as i64);
        let decimal = |n: f64| crate::utils::format::decimal(n);
        let mut out = vec![("Hands played".to_string(), whole(hands))];
        if let Some(won) = number("handsWon") {
            let share = number("handsWonPercent")
                .or_else(|| (hands > 0.0).then(|| won / hands * 100.0))
                .unwrap_or(0.0);
            out.push(("Hands won".to_string(), format!("{} ({}%)", whole(won), decimal(share))));
        }
        if let Some(winnings) = number("winnings") {
            out.push(("Net winnings (hands)".to_string(), signed(winnings)));
        }
        if let Some(rate) = number("winRate").or_else(|| number("bigBlindsPer100")) {
            let unit = text(row, "winRateUnit").unwrap_or_else(|| "BB/100".to_string());
            out.push(("Win rate".to_string(), format!("{} {}", decimal(rate), unit)));
        }
        if let Some(roi) = number("roi") {
            out.push(("Return on chips committed".to_string(), format!("{}%", decimal(roi))));
        }
        let tracked = number("trackedHands").unwrap_or(0.0);
        if tracked > 0.0 {
            let of_tracked = format!(" of {} tracked hands", whole(tracked));
            if let Some(vpip) = number("vpip") {
                out.push(("VPIP (paid to play pre-flop)".to_string(), format!("{}%{}", decimal(vpip), of_tracked)));
            }
            if let Some(pfr) = number("pfr") {
                out.push(("PFR (raised pre-flop)".to_string(), format!("{}%{}", decimal(pfr), of_tracked)));
            }
        }
        if let Some(seen) = number("showdowns") {
            out.push(("Showdowns".to_string(), whole(seen)));
            if let (Some(won), true) = (number("showdownWins"), seen > 0.0) {
                out.push(("Showdowns won".to_string(), format!("{} of {}", whole(won), whole(seen))));
            }
        }
        if game_type != "cash" || events > 0.0 {
            if let Some(played) = number("tournamentsPlayed") {
                out.push(("Tournaments played".to_string(), whole(played)));
            }
            if let Some(won) = number("tournamentsWon") {
                out.push(("Tournaments won (1st place)".to_string(), whole(won)));
            }
            if let Some(prizes) = number("tournamentPrizes") {
                out.push(("Tournament prizes (gross payouts)".to_string(), whole(prizes)));
            }
        }
        return out;
    }
    let object = inner.filter(|inner| inner.is_object()).unwrap_or(value);
    let Some(object) = object.as_object() else {
        return Vec::new();
    };
    object
        .iter()
        .filter(|(key, _)| {
            let key = key.to_lowercase();
            !(key.ends_with("id") || key.ends_with("at") || key == "timestamp" || key == "cached" || key == "period" || key == "gametype")
        })
        .filter_map(|(key, value)| {
            let shown = match value {
                Value::Number(number) => {
                    let number = number.as_f64()?;
                    if number.fract() == 0.0 {
                        crate::utils::format::chips(number as i64)
                    } else {
                        format!("{:.2}", number)
                    }
                }
                Value::String(text) if !text.is_empty() && text.len() <= 40 => text.clone(),
                _ => return None,
            };
            Some((crate::utils::format::field_label(key), shown))
        })
        .collect()
}

fn display_names() -> HashMap<String, String> {
    LocalStorage::get(DISPLAY_NAMES_KEY).unwrap_or_default()
}

fn saved_display_name(id: &Uuid) -> Option<String> {
    display_names()
        .remove(&id.to_string())
        .filter(|name| !name.trim().is_empty())
}

/// Set (or, with an empty name, clear) the display name used in this browser.
/// Other players always see the username.
pub fn set_display_name(name: &str) -> Option<User> {
    let mut user = stored_user()?;
    let name = name.trim();
    let mut names = display_names();
    if name.is_empty() || name == user.username {
        names.remove(&user.id.to_string());
        user.display_name = user.username.clone();
    } else {
        names.insert(user.id.to_string(), name.to_string());
        user.display_name = name.to_string();
    }
    let _ = LocalStorage::set(DISPLAY_NAMES_KEY, &names);
    store_user(&user);
    Some(user)
}

/// Sign in with a username or email. `remember` keeps the session across
/// browser restarts; otherwise it ends with the tab.
pub async fn login(username: &str, password: &str, remember: bool) -> Result<User, PokerError> {
    // The backend accepts either the username or the email in `username`.
    let body = json!({ "username": username.trim(), "password": password });
    let response: AuthResponse = api::post("/api/auth/login", &body, Auth::None).await?;
    Ok(start_session(response, remember, None).await)
}

/// How many characters an invitation code has.
pub const INVITE_CODE_LENGTH: usize = 32;

/// Check an invitation code as typed: `Ok(None)` when the field was left
/// empty, `Ok(Some(code))` for exactly 32 lowercase hexadecimal characters
/// (spaces around it, as a paste brings, are dropped), otherwise what is
/// wrong with it. Nothing is changed for the player: a code in capitals is
/// not the code they were given.
pub fn invite_code(typed: &str) -> Result<Option<String>, String> {
    let code = typed.trim();
    if code.is_empty() {
        return Ok(None);
    }
    let length = code.chars().count();
    if length != INVITE_CODE_LENGTH {
        return Err(format!("An invitation code has exactly {} characters; this has {}. Paste it exactly as you received it.", INVITE_CODE_LENGTH, length));
    }
    if !code.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')) {
        return Err("An invitation code uses only the digits 0 to 9 and the lower-case letters a to f. Paste it exactly as you received it.".to_string());
    }
    Ok(Some(code.to_string()))
}

/// The body of `POST /api/auth/register`. `inviteCode` is present only when
/// a code is used. (In open mode the server ignores an empty or unusable
/// code; in invitation mode an empty one is refused.)
fn register_body(username: &str, email: &str, password: &str, invite: Option<&str>) -> Value {
    let mut body = json!({
        "username": username.trim(),
        "email": email.trim(),
        "password": password,
    });
    if let Some(code) = invite.map(str::trim).filter(|code| !code.is_empty()) {
        body["inviteCode"] = json!(code);
    }
    body
}

/// Add the optional referral and offer codes to a registration body: each
/// only when present and well formed (an absent field is left out, never
/// sent empty). Like the invitation code they travel in the body only.
fn with_attribution(mut body: Value, attribution: &crate::services::referral_service::Attribution) -> Value {
    use crate::services::referral_service::{clean_campaign, clean_referral, CAMPAIGN_FIELD, REFERRAL_FIELD};
    if let Some(code) = attribution.referral.as_deref().and_then(clean_referral) {
        body[REFERRAL_FIELD] = json!(code);
    }
    if let Some(code) = attribution.campaign.as_deref().and_then(clean_campaign) {
        body[CAMPAIGN_FIELD] = json!(code);
    }
    body
}

/// Create an account and sign in. New accounts are remembered on this
/// device. The invitation code travels in the request body only: it is
/// never put in an address, in storage or in a log.
pub async fn register(
    username: &str,
    email: &str,
    password: &str,
    display_name: &str,
    invite: Option<&str>,
    attribution: &crate::services::referral_service::Attribution,
) -> Result<User, PokerError> {
    let body = with_attribution(register_body(username, email, password, invite), attribution);
    let response: AuthResponse = api::post("/api/auth/register", &body, Auth::None).await?;
    Ok(start_session(response, true, Some(display_name)).await)
}

async fn start_session(response: AuthResponse, remember: bool, display_name: Option<&str>) -> User {
    api::begin_session(&response.tokens, remember);
    let mut user = response.user.into_user(None);
    store_user(&user);
    if let Some(name) = display_name.map(str::trim).filter(|name| !name.is_empty()) {
        if let Some(named) = set_display_name(name) {
            user = named;
        }
        // Server-backed where profiles exist; browser-only otherwise.
        let change = ProfileChange { display_name: Some(name.to_string()), ..Default::default() };
        let _ = update_server_profile(&change).await;
    } else if let Ok(Some(profile)) = fetch_server_profile().await {
        if !profile.display_name.trim().is_empty() {
            user.display_name = profile.display_name.trim().to_string();
        }
    }
    if let Ok(wallet) = fetch_wallet().await {
        apply_wallet(&mut user, &wallet);
        store_user(&user);
    }
    user
}

pub fn stored_user() -> Option<User> {
    api::session_get::<User>(USER_KEY)
}

/// Save the user record of the current session and tell the app shell.
pub fn store_user(user: &User) {
    api::session_set(USER_KEY, user);
    api::session_changed();
}

/// True when a user record and an access token are both present.
pub fn is_signed_in() -> bool {
    stored_user().is_some() && api::access_token().is_some()
}

/// Tell the backend the session is over (best effort) and clear local state.
pub async fn logout() {
    if api::access_token().is_some() {
        let _: Result<Value, PokerError> =
            api::post("/api/auth/logout", &json!({}), Auth::Bearer).await;
    }
    // Also drops any "session expired" note a failed logout call left behind.
    api::sign_out();
}

/// The server allows about ten wallet requests a minute per player and
/// answers 500 beyond that, so reads are shared: one request serves the
/// header and the profile page, and a recent answer is reused.
const WALLET_FRESH_MS: f64 = 8_000.0;

thread_local! {
    static WALLET_CACHE: std::cell::RefCell<Option<(f64, Uuid, Wallet)>> =
        const { std::cell::RefCell::new(None) };
    static WALLET_READING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn cached_wallet() -> Option<Wallet> {
    let owner = stored_user()?.id;
    WALLET_CACHE.with(|cache| {
        cache
            .borrow()
            .as_ref()
            .filter(|(at, id, _)| *id == owner && js_sys::Date::now() - at < WALLET_FRESH_MS)
            .map(|(_, _, wallet)| wallet.clone())
    })
}

fn remember_wallet(wallet: &Wallet) {
    if let Some(user) = stored_user() {
        WALLET_CACHE.with(|cache| {
            *cache.borrow_mut() = Some((js_sys::Date::now(), user.id, wallet.clone()));
        });
    }
}

/// Drop the cached wallet without telling anyone (the shell's own re-reads).
pub fn drop_cached_wallet() {
    WALLET_CACHE.with(|cache| cache.borrow_mut().take());
}

/// Call after something that may have moved chips (leaving a table, a
/// tournament finishing, registering for one): the cached wallet is dropped
/// and the app shell is told to read it again, so the header updates in
/// place without a change of page.
pub fn forget_wallet() {
    WALLET_CACHE.with(|cache| cache.borrow_mut().take());
    api::notify(api::WALLET_EVENT);
}

/// Turn the server's generic wallet failures into something a player can act on.
fn wallet_error(error: PokerError) -> PokerError {
    match error {
        PokerError::GameError(message) if message.starts_with("Failed to get") => PokerError::GameError(
            "The server could not read the wallet just now. Try again in a minute.".to_string(),
        ),
        other => other,
    }
}

pub async fn fetch_wallet() -> Result<Wallet, PokerError> {
    // Wait for a read that is already under way instead of sending another.
    for _ in 0..50 {
        if !WALLET_READING.with(std::cell::Cell::get) {
            break;
        }
        gloo_timers::future::TimeoutFuture::new(100).await;
    }
    if let Some(wallet) = cached_wallet() {
        return Ok(wallet);
    }
    WALLET_READING.with(|reading| reading.set(true));
    let result = api::get("/api/wallet", Auth::Bearer).await;
    WALLET_READING.with(|reading| reading.set(false));
    let wallet = wallet_from(result.map_err(wallet_error)?)?;
    remember_wallet(&wallet);
    Ok(wallet)
}

/// Spendable chips from the wallet service (reserved chips excluded), if it
/// can be read.
pub async fn fetch_wallet_balance() -> Option<i64> {
    fetch_wallet().await.ok().map(|wallet| wallet.spendable())
}

/// Put a wallet reading on the stored user: `chips` is what can be spent,
/// `balance` the total including reserved chips.
fn apply_wallet(user: &mut User, wallet: &Wallet) {
    user.chips = wallet.spendable();
    user.balance = wallet.balance as i64;
    user.wallet_known = true;
}

/// Most recent wallet transactions, newest first.
pub async fn fetch_transactions() -> Result<Vec<WalletTransaction>, PokerError> {
    transactions_from(
        api::get("/api/wallet/transactions?limit=50", Auth::Bearer)
            .await
            .map_err(wallet_error)?,
    )
}

/// Add play chips to the bankroll (`POST /api/wallet/deposit`).
pub async fn deposit(amount: i64) -> Result<(), PokerError> {
    wallet_operation("/api/wallet/deposit", amount).await
}

/// Take play chips out of the bankroll (`POST /api/wallet/withdraw`).
pub async fn withdraw(amount: i64) -> Result<(), PokerError> {
    wallet_operation("/api/wallet/withdraw", amount).await
}

async fn wallet_operation(path: &str, amount: i64) -> Result<(), PokerError> {
    // The API models payment methods; for play chips "bank" is accepted by
    // both operations. The key makes an accidental double submit harmless.
    let body = json!({
        "amount": amount,
        "method": "bank",
        "idempotencyKey": Uuid::new_v4().to_string(),
    });
    let reply: Value = api::post(path, &body, Auth::Bearer).await?;
    if reply.get("newBalance").is_none() {
        // Unknown answer: make the next read ask the server.
        forget_wallet();
    }
    if let Some(balance) = reply.get("newBalance").and_then(Value::as_f64) {
        // The answer carries the new balance; no need to read the wallet again.
        let known = WALLET_CACHE.with(|cache| cache.borrow().as_ref().map(|(_, _, wallet)| wallet.clone()));
        match known {
            Some(mut wallet) => {
                wallet.balance = balance;
                remember_wallet(&wallet);
                if let Some(mut user) = stored_user() {
                    apply_wallet(&mut user, &wallet);
                    store_user(&user);
                }
            }
            // Reserved chips are unknown here: read the wallet next time.
            None => forget_wallet(),
        }
    }
    Ok(())
}

/// The server-side profile, or `None` on a backend without profiles.
pub async fn fetch_server_profile() -> Result<Option<ServerProfile>, PokerError> {
    // The same answer says what the player wears and whether others can
    // see it: share it instead of letting that be read separately.
    let ticket = crate::services::challenge_service::own_profile_read_begins();
    let answer = api::get::<Value>("/api/profiles/me", Auth::Bearer).await;
    crate::services::challenge_service::own_profile_read(ticket, answer.as_ref().ok());
    if answer.is_ok() {
        PROFILE_READ_FOR.with(|read| *read.borrow_mut() = stored_user().map(|user| user.id.to_string()));
    }
    let answer = answer.and_then(|value| {
        serde_json::from_value::<ServerProfile>(value).map_err(PokerError::SerializationError)
    });
    match answer {
        Ok(profile) => {
            PROFILES_MISSING.with(|missing| missing.set(false));
            adopt_display_name(&profile.display_name);
            Ok(Some(profile))
        }
        Err(error) if is_missing_endpoint(&error) => {
            PROFILES_MISSING.with(|missing| missing.set(true));
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// Change the server-side profile (`PUT /api/profiles/me`); only the given
/// fields are sent.
pub async fn update_server_profile(change: &ProfileChange) -> Result<ServerProfile, PokerError> {
    let profile: ServerProfile = api::put("/api/profiles/me", &change.body(), Auth::Bearer).await?;
    adopt_display_name(&profile.display_name);
    Ok(profile)
}

/// Remove the public profile (`DELETE /api/profiles/me`). The account and
/// wallet stay; the profile goes back to the username, an empty bio and
/// private. Returns the profile as the server now reports it.
pub async fn delete_server_profile() -> Result<Option<ServerProfile>, PokerError> {
    api::delete::<Value>("/api/profiles/me", Auth::Bearer).await?;
    if let Some(user) = stored_user() {
        set_display_name(&user.username);
    }
    fetch_server_profile().await
}

/// Use the server's display name in the header.
fn adopt_display_name(name: &str) {
    if let Some(user) = stored_user() {
        if !name.trim().is_empty() && user.display_name != name.trim() {
            set_display_name(name);
        }
    }
}

/// Statistics for one period and game type (see `STATISTICS_PERIODS` and
/// `STATISTICS_GAME_TYPES`). `player_id` `None` reads the signed-in player.
pub async fn fetch_statistics(
    player_id: Option<&Uuid>,
    period: &str,
    game_type: &str,
) -> Result<Statistics, PokerError> {
    let who = player_id.map(Uuid::to_string).unwrap_or_else(|| "me".to_string());
    let path = format!("/api/players/{}/statistics?period={}&gameType={}", who, period, game_type);
    match api::get::<Value>(&path, Auth::Bearer).await {
        Ok(value) => {
            let rows = statistics_rows(&value);
            Ok(if rows.is_empty() { Statistics::None } else { Statistics::Recorded(rows) })
        }
        Err(PokerError::GameError(message)) if message.contains("No statistics found") => {
            Ok(Statistics::None)
        }
        Err(error) if is_missing_endpoint(&error) => Ok(Statistics::Unsupported),
        Err(error) if is_refused(&error) => Ok(Statistics::Unreadable),
        Err(error) => Err(error),
    }
}

/// Re-read profile and wallet from the backend and update the stored user.
/// Fails with an authentication error when the session is no longer valid.
pub async fn refresh_stored_user() -> Result<User, PokerError> {
    let profile: BackendUser = api::get("/api/players/me", Auth::Bearer).await?;
    let mut user = profile.into_user(stored_user().as_ref());
    if let Ok(wallet) = fetch_wallet().await {
        apply_wallet(&mut user, &wallet);
    }
    // Pick up a display name changed on another device (best effort), once
    // per session: pages refresh the stored user often, and the profile
    // page reads the profile itself whenever it is opened.
    let me = Some(user.id.to_string());
    let unread = PROFILE_READ_FOR.with(|read| *read.borrow() != me);
    if unread && !PROFILES_MISSING.with(std::cell::Cell::get) {
        // Claimed before the request, so that two refreshes at once ask once.
        PROFILE_READ_FOR.with(|read| *read.borrow_mut() = me);
        match fetch_server_profile().await {
            Ok(Some(profile)) => {
                if !profile.display_name.trim().is_empty() {
                    user.display_name = profile.display_name.trim().to_string();
                }
            }
            Ok(None) => {}
            // Not read after all: the next refresh may try again.
            Err(_) => PROFILE_READ_FOR.with(|read| *read.borrow_mut() = None),
        }
    }
    // The session may have ended while the requests were in flight.
    if api::access_token().is_some() {
        store_user(&user);
    }
    Ok(user)
}

/// Change username and/or email (`PUT /api/players/me` accepts exactly these
/// two fields). Returns the stored user as the backend now has it.
pub async fn update_profile(username: Option<&str>, email: Option<&str>) -> Result<User, PokerError> {
    let mut body = serde_json::Map::new();
    if let Some(username) = username {
        body.insert("username".to_string(), json!(username.trim()));
    }
    if let Some(email) = email {
        body.insert("email".to_string(), json!(email.trim()));
    }
    let profile: BackendUser =
        api::put("/api/players/me", &Value::Object(body), Auth::Bearer).await?;
    let previous = stored_user();
    let mut user = profile.into_user(previous.as_ref());
    // A display name that only mirrored the old username follows the new one.
    let mirrored = previous
        .as_ref()
        .is_some_and(|before| before.display_name == before.username && before.username != user.username);
    if mirrored {
        user.display_name = user.username.clone();
        if !PROFILES_MISSING.with(std::cell::Cell::get) {
            let change = ProfileChange { display_name: Some(user.username.clone()), ..Default::default() };
            let _ = update_server_profile(&change).await;
        }
    }
    store_user(&user);
    Ok(user)
}

#[cfg(test)]
mod invite_tests {
    use super::*;

    #[test]
    fn an_invitation_code_is_exactly_32_lowercase_hex() {
        let code = "0123456789abcdef0123456789abcdef";
        assert_eq!(invite_code(code), Ok(Some(code.to_string())));
        assert_eq!(invite_code(&format!("  {}\n", code)), Ok(Some(code.to_string())), "a paste with spaces around it");
        assert_eq!(invite_code(""), Ok(None));
        assert_eq!(invite_code("   "), Ok(None), "left empty: no code");
        for wrong in [
            "0123456789abcdef0123456789abcde",   // 31
            "0123456789abcdef0123456789abcdef0", // 33
            "0123456789ABCDEF0123456789ABCDEF",  // capitals
            "0123456789abcdeg0123456789abcdef",  // g
            "0123456789abcdef 123456789abcdef",  // a space inside
            "0123456789abcdef-0123456789abcde",
            "xyz",
        ] {
            assert!(invite_code(wrong).is_err(), "{:?}", wrong);
        }
        assert!(invite_code("xyz").unwrap_err().contains("this has 3"));
        // The message never repeats the code.
        assert!(!invite_code("0123456789ABCDEF0123456789ABCDEF").unwrap_err().contains("ABCDEF"));
    }

    #[test]
    fn the_invite_key_is_left_out_when_no_code_is_used() {
        {
            use crate::services::referral_service::Attribution;
            let base = || register_body("pt_a", "a@example.com", "Secret12!x", None);
            let none = with_attribution(base(), &Attribution::default());
            assert!(none.get("referralCode").is_none() && none.get("campaignCode").is_none());
            let both = with_attribution(base(), &Attribution { referral: Some("0123456789ABCDEF0123".to_string()), campaign: Some(" spring ".to_string()) });
            assert_eq!(both["referralCode"], "0123456789abcdef0123");
            assert_eq!(both["campaignCode"], "SPRING");
            assert!(both.get("inviteCode").is_none());
            let one = with_attribution(base(), &Attribution { referral: None, campaign: Some("SPRING".to_string()) });
            assert!(one.get("referralCode").is_none());
        }
        let plain = register_body(" pt_a ", " a@example.com ", "Secret12!x", None);
        assert_eq!(plain, json!({"username": "pt_a", "email": "a@example.com", "password": "Secret12!x"}));
        assert!(plain.get("inviteCode").is_none());
        assert!(register_body("pt_a", "a@example.com", "Secret12!x", Some("")).get("inviteCode").is_none());
        assert!(register_body("pt_a", "a@example.com", "Secret12!x", Some("  ")).get("inviteCode").is_none());
        let with = register_body("pt_a", "a@example.com", "Secret12!x", Some("0123456789abcdef0123456789abcdef"));
        assert_eq!(with["inviteCode"], "0123456789abcdef0123456789abcdef");
        assert_eq!(with.as_object().unwrap().len(), 4);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wallet_in_both_shapes() {
        let old = json!({"playerId": "p", "balance": 10000, "currency": "USD", "frozen": 0});
        let new = json!({"wallet": {"playerId": "p", "balance": 50223.5, "currency": "CHIPS", "frozen": 200}, "cached": false});
        assert_eq!(wallet_from(old).unwrap().balance, 10000.0);
        let wallet = wallet_from(new).unwrap();
        assert_eq!((wallet.balance, wallet.frozen, wallet.currency.as_str()), (50223.5, 200.0, "CHIPS"));
    }

    #[test]
    fn transactions_in_both_shapes() {
        let old = json!([{"id": "a", "type": "deposit", "amount": 10000,
            "timestamp": "2026-12-27T14:13:23.497Z", "description": "Initial wallet balance"}]);
        let list = transactions_from(old).unwrap();
        assert_eq!(list[0].timestamp, "2026-12-27T14:13:23.497Z");
        assert_eq!(list[0].balance, None);

        let new = json!({"transactions": [
            {"id": "a", "type": "deposit", "amount": 500, "balance": 10500, "timestamp": 1798382972231i64, "description": "Deposit"},
            {"id": "b", "type": "withdrawal", "amount": -300, "balance": 10200, "timestamp": 1798382974032i64, "description": "Withdrawal"}
        ], "cached": false});
        let list = transactions_from(new).unwrap();
        assert_eq!(list[0].id, "b", "newest first");
        assert_eq!(list[0].amount, -300.0);
        assert_eq!(list[1].timestamp, "2026-12-27T14:49:32.231Z");
        assert_eq!(list[1].balance, Some(10500.0));
    }

    #[test]
    fn transaction_rows_with_names_and_split_balances() {
        use super::BalanceAfter;
        let list = transactions_from(json!({"transactions": [
            {"id":"1","type":"buy_in","amount":-1000,"timestamp":3,"balance":9000,"tableId":"e4288e6a","tableName":"pt hist",
             "tournament":false,"description":"Table buy-in · pt hist","totalBalance":10000,"frozenAmount":1000},
            {"id":"2","type":"cash_out","amount":200,"timestamp":2,"balance":9785,"tableId":"bf3d902c","tableName":"pt tour",
             "tournament":true,"description":"Tournament settlement · pt tour","totalBalance":9785,"frozenAmount":0},
            {"id":"3","type":"buy_in","amount":-500,"timestamp":1,"balance":10000,"tableId":"0f0f0f0f","description":"Table buy-in"},
            {"id":"4","type":"deposit","amount":7,"timestamp":0,"balance":9792,"description":"Deposit","totalBalance":9792,"frozenAmount":0}
        ]})).unwrap();
        assert_eq!(list[0].balance_after(), BalanceAfter::Split { spendable: 9000, reserved: 1000, total: 10000 });
        assert_eq!((list[0].label().as_str(), list[0].details().as_str()), ("Table buy-in", "Table: pt hist"));
        assert!(list[1].is_tournament());
        assert_eq!((list[1].label().as_str(), list[1].details().as_str()), ("Tournament settlement", "Tournament: pt tour"));
        // An older row: gross balance, no name, and no id shown in its place.
        assert_eq!(list[2].balance_after(), BalanceAfter::Gross(10000));
        assert_eq!((list[2].label().as_str(), list[2].details().as_str()), ("Buy-in", "Table buy-in"));
        assert_eq!((list[3].label().as_str(), list[3].details().as_str()), ("Deposit", ""));
    }

    #[test]
    fn profile_change_clears_with_null() {
        use super::ProfileChange;
        let change = ProfileChange { country_code: Some(" ".into()), avatar_url: Some(String::new()), ..Default::default() };
        assert_eq!(change.body(), json!({"countryCode": null, "avatarUrl": null}));
        let change = ProfileChange { country_code: Some("gb".into()), ..Default::default() };
        assert_eq!(change.body(), json!({"countryCode": "GB"}));
    }

    #[test]
    fn statistics_rows_from_server_list() {
        let none = json!({"statistics":[{"handsPlayed":0,"tournamentsPlayed":0,"period":"all_time","gameType":"all"}]});
        assert!(statistics_rows(&none).is_empty());

        // As returned by staging for a player with 7 hands and one tournament.
        let some = json!({"playerId":"p","statistics":[{"playerId":"p","handsPlayed":7,"handsWon":4,"winnings":-245,
            "winRate":-421.43,"roi":-49.49,"lastActiveAt":1798410355051i64,"trackedHands":7,"vpip":57.14,"pfr":28.57,
            "showdowns":5,"showdownWins":2,"tournamentsPlayed":1,"tournamentsWon":1,"tournamentPrizes":200,
            "winRateUnit":"BB/100","bigBlindsPer100":-421.43,"handsWonPercent":57.14,"period":"all_time","gameType":"all"}],
            "period":"all_time","gameType":"all"});
        let rows = statistics_rows(&some);
        let get = |label: &str| rows.iter().find(|(l, _)| l == label).map(|(_, v)| v.as_str());
        assert_eq!(rows[0], ("Hands played".to_string(), "7".to_string()));
        assert_eq!(get("Hands won"), Some("4 (57.14%)"));
        assert_eq!(get("Net winnings (hands)"), Some("−245"));
        assert_eq!(get("Win rate"), Some("−421.43 BB/100"));
        assert_eq!(get("Return on chips committed"), Some("−49.49%"));
        assert_eq!(get("VPIP (paid to play pre-flop)"), Some("57.14% of 7 tracked hands"));
        assert_eq!(get("PFR (raised pre-flop)"), Some("28.57% of 7 tracked hands"));
        assert_eq!(get("Showdowns"), Some("5"));
        assert_eq!(get("Showdowns won"), Some("2 of 5"));
        assert_eq!(get("Tournaments played"), Some("1"));
        assert_eq!(get("Tournaments won (1st place)"), Some("1"));
        // Prizes are their own row and are not folded into the winnings.
        assert_eq!(get("Tournament prizes (gross payouts)"), Some("200"));
    }

    #[test]
    fn statistics_rows_hide_tournament_rows_for_cash() {
        let cash = json!({"statistics":[{"handsPlayed":6,"handsWon":3,"winnings":-345,"winRate":-575,"roi":-87.34,
            "trackedHands":0,"vpip":0,"pfr":0,"showdowns":0,"showdownWins":0,"tournamentsPlayed":0,"tournamentsWon":0,
            "tournamentPrizes":0,"handsWonPercent":50,"period":"all_time","gameType":"cash"}],"period":"all_time","gameType":"cash"});
        let rows = statistics_rows(&cash);
        assert!(rows.iter().all(|(label, _)| !label.starts_with("Tournament")));
        assert!(rows.iter().all(|(label, _)| !label.starts_with("VPIP")), "no tracked hands, no VPIP");
        assert!(rows.contains(&("Win rate".to_string(), "−575 BB/100".to_string())));
        assert!(rows.contains(&("Showdowns".to_string(), "0".to_string())));
    }

    #[test]
    fn wallet_spendable_excludes_reserved() {
        let wallet = wallet_from(json!({"wallet": {"balance": 10007, "currency": "CHIPS", "frozen": 100}})).unwrap();
        assert_eq!((wallet.spendable(), wallet.reserved()), (9907, 100));
    }

    #[test]
    fn profile_change_sends_only_what_changed() {
        let change = ProfileChange { country_code: Some("gb".to_string()), is_public: Some(true), ..Default::default() };
        assert_eq!(change.body(), json!({"countryCode": "GB", "isPublic": true}));
        assert!(ProfileChange::default().is_empty());
    }

    #[test]
    fn server_profile_optional_fields() {
        let bare: ServerProfile = serde_json::from_value(json!({"playerId":"p","displayName":"x","bio":"","isPublic":false})).unwrap();
        assert_eq!((bare.country_code, bare.avatar_url), (None, None));
        let full: ServerProfile = serde_json::from_value(json!({"displayName":"x","countryCode":"US","avatarUrl":"https://example.com/a.png"})).unwrap();
        assert_eq!(full.country_code.as_deref(), Some("US"));
    }

    #[test]
    fn statistics_rows_skip_ids_and_dates() {
        let value = json!({"playerId": "x", "handsPlayed": 1200, "winRate": 0.4567, "updatedAt": "2026-01-01", "rank": "Gold"});
        let rows = statistics_rows(&value);
        assert!(rows.contains(&("Hands played".to_string(), "1,200".to_string())));
        assert!(rows.contains(&("Win rate".to_string(), "0.46".to_string())));
        assert!(rows.contains(&("Rank".to_string(), "Gold".to_string())));
        assert_eq!(rows.len(), 3);
        assert!(statistics_rows(&json!({"statistics": {"handsWon": 3}})).contains(&("Hands won".to_string(), "3".to_string())));
    }

    #[test]
    fn recognises_missing_endpoints() {
        assert!(is_missing_endpoint(&PokerError::GameError("Endpoint not found".to_string())));
        assert!(!is_missing_endpoint(&PokerError::GameError("Profile unavailable".to_string())));
        assert!(!is_missing_endpoint(&PokerError::NetworkError("x".to_string())));
    }
}
