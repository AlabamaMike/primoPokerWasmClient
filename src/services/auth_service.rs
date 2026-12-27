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
    /// Balance after the transaction, when the backend reports it.
    #[serde(default)]
    pub balance: Option<f64>,
    #[serde(default)]
    pub table_id: Option<String>,
    /// RFC 3339; older backends send that, newer ones send epoch milliseconds.
    #[serde(default, deserialize_with = "timestamp_text")]
    pub timestamp: String,
    #[serde(default)]
    pub description: String,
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
    #[serde(default)]
    pub balance: f64,
    #[serde(default)]
    pub currency: String,
    /// Chips currently committed to tables.
    #[serde(default)]
    pub frozen: f64,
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
}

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
/// The current server sends `statistics` as a list of rows per period and
/// game type; the all-time row for all games is shown with fixed labels, and
/// a player with no hands yet gets no rows. Any other shape falls back to
/// listing every number and short string, skipping ids and timestamps.
fn statistics_rows(value: &Value) -> Vec<(String, String)> {
    let inner = value.get("statistics").or_else(|| value.get("stats"));
    if let Some(rows) = inner.and_then(Value::as_array) {
        let text = |row: &Value, key: &str| row.get(key).and_then(Value::as_str).map(str::to_string);
        let row = rows
            .iter()
            .find(|row| text(row, "period").as_deref() == Some("all_time") && text(row, "gameType").as_deref() == Some("all"))
            .or_else(|| rows.first());
        let Some(row) = row else { return Vec::new() };
        let number = |key: &str| row.get(key).and_then(Value::as_f64);
        let hands = number("handsPlayed").unwrap_or(0.0);
        if hands <= 0.0 {
            return Vec::new();
        }
        let whole = |n: f64| crate::utils::format::chips(n.round() as i64);
        let mut out = vec![("Hands played".to_string(), whole(hands))];
        if let Some(won) = number("handsWon") {
            out.push(("Hands won".to_string(), format!("{} ({:.0}%)", whole(won), won / hands * 100.0)));
        }
        if let Some(winnings) = number("winnings") {
            out.push(("Net winnings".to_string(), whole(winnings)));
        }
        if let Some(rate) = number("bigBlindsPer100") {
            out.push(("Big blinds per 100 hands".to_string(), format!("{:.1}", rate)));
        }
        if number("trackedHands").unwrap_or(0.0) > 0.0 {
            if let Some(vpip) = number("vpip") {
                out.push(("Voluntarily put chips in".to_string(), format!("{:.0}%", vpip)));
            }
            if let Some(pfr) = number("pfr") {
                out.push(("Pre-flop raise".to_string(), format!("{:.0}%", pfr)));
            }
        }
        if let (Some(seen), Some(won)) = (number("showdowns"), number("showdownWins")) {
            if seen > 0.0 {
                out.push(("Showdowns won".to_string(), format!("{} of {}", whole(won), whole(seen))));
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

/// Create an account and sign in. New accounts are remembered on this device.
pub async fn register(
    username: &str,
    email: &str,
    password: &str,
    display_name: &str,
) -> Result<User, PokerError> {
    let body = json!({
        "username": username.trim(),
        "email": email.trim(),
        "password": password,
    });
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
        let _ = update_server_profile(Some(name), None, None).await;
    } else if let Ok(Some(profile)) = fetch_server_profile().await {
        if !profile.display_name.trim().is_empty() {
            user.display_name = profile.display_name.trim().to_string();
        }
    }
    if let Some(balance) = fetch_wallet_balance().await {
        user.balance = balance;
        user.chips = balance;
        user.wallet_known = true;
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

/// Make the next wallet read ask the server (after something that may have
/// moved chips, such as leaving a table).
pub fn forget_wallet() {
    WALLET_CACHE.with(|cache| cache.borrow_mut().take());
}

/// Turn the server's generic wallet failures into something a player can act on.
fn wallet_error(error: PokerError) -> PokerError {
    match error {
        PokerError::GameError(message) if message.starts_with("Failed to get") => PokerError::GameError(
            "The server is limiting how often the wallet can be read. Try again in a minute.".to_string(),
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

/// Bankroll from the wallet service, if it can be read.
pub async fn fetch_wallet_balance() -> Option<i64> {
    fetch_wallet().await.ok().map(|wallet| wallet.balance as i64)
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
        if let Some(mut wallet) = known {
            wallet.balance = balance;
            remember_wallet(&wallet);
        }
        if let Some(mut user) = stored_user() {
            user.balance = balance as i64;
            user.chips = balance as i64;
            user.wallet_known = true;
            store_user(&user);
        }
    }
    Ok(())
}

/// The server-side profile, or `None` on a backend without profiles.
pub async fn fetch_server_profile() -> Result<Option<ServerProfile>, PokerError> {
    match api::get::<ServerProfile>("/api/profiles/me", Auth::Bearer).await {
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
pub async fn update_server_profile(
    display_name: Option<&str>,
    bio: Option<&str>,
    is_public: Option<bool>,
) -> Result<ServerProfile, PokerError> {
    let mut body = serde_json::Map::new();
    if let Some(display_name) = display_name {
        body.insert("displayName".to_string(), json!(display_name.trim()));
    }
    if let Some(bio) = bio {
        body.insert("bio".to_string(), json!(bio.trim()));
    }
    if let Some(is_public) = is_public {
        body.insert("isPublic".to_string(), json!(is_public));
    }
    let profile: ServerProfile =
        api::put("/api/profiles/me", &Value::Object(body), Auth::Bearer).await?;
    adopt_display_name(&profile.display_name);
    Ok(profile)
}

/// Use the server's display name in the header.
fn adopt_display_name(name: &str) {
    if let Some(user) = stored_user() {
        if !name.trim().is_empty() && user.display_name != name.trim() {
            set_display_name(name);
        }
    }
}

pub async fn fetch_statistics(player_id: &Uuid) -> Result<Statistics, PokerError> {
    let path = format!("/api/players/{}/statistics", player_id);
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
    if let Some(balance) = fetch_wallet_balance().await {
        user.balance = balance;
        user.chips = balance;
        user.wallet_known = true;
    }
    // Pick up a display name changed on another device (best effort).
    if !PROFILES_MISSING.with(std::cell::Cell::get) {
        if let Ok(Some(profile)) = fetch_server_profile().await {
            if !profile.display_name.trim().is_empty() {
                user.display_name = profile.display_name.trim().to_string();
            }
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
            let _ = update_server_profile(Some(&user.username), None, None).await;
        }
    }
    store_user(&user);
    Ok(user)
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
    fn statistics_rows_from_server_list() {
        let none = serde_json::json!({"statistics":[{"handsPlayed":0,"period":"all_time","gameType":"all"}]});
        assert!(statistics_rows(&none).is_empty());
        let some = serde_json::json!({"statistics":[{"handsPlayed":11,"handsWon":4,"winnings":-63,"bigBlindsPer100":-50,"trackedHands":0,"showdowns":0,"showdownWins":0,"period":"all_time","gameType":"all"}]});
        let rows = statistics_rows(&some);
        assert_eq!(rows[0].0, "Hands played");
        assert_eq!(rows[1].1, "4 (36%)");
        assert_eq!(rows.len(), 4);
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
