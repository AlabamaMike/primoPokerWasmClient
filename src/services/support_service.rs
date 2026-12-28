// Support cases, the signed-out appeal, account security and email
// preferences (`/api/cases`, `/api/account/*`).
//
// Shapes recorded from the staging server (release 730c577d2c11):
//
// * `POST /cases {kind, subject, message, target?, game?}` answers
//   `{id, revision: 1, state: "open"}`. 400 "A different player is required"
//   (a report without `target`, or about yourself), 404 "Player not found",
//   400 "Invalid case", 429 "Daily case limit reached" (ten a rolling day).
// * `GET /cases?limit=&offset=` answers a bare list of
//   `{id, kind, subject, game, state, created, revision, updated}` (times in
//   Unix milliseconds), most recently updated first, with no "has more"
//   marker and without the reported player.
// * `GET /cases/{id}` adds `events: [{revision, created, state, message,
//   author: "player" | "support"}]` in order. 404 "Case not found", 400
//   "Invalid case query" for an id that is not a UUID.
// * `POST /cases/{id} {revision, action: "reply" | "reopen", message}`
//   answers `{id, revision, state}`; 409 "Refresh this case" when the
//   revision is stale, when replying to a resolved case or reopening an
//   open one.
// * `POST /account/appeal` takes `{username, password}` (the username, not
//   the email) plus `{subject, message}` to open an appeal, `{id}` to read
//   it, `{id, revision, message}` to reply. 401 "Authentication required".
// * `GET /account/sessions` answers `{sessions: [{id, createdAt, expiresAt,
//   current}], emailVerified, recoveryKeySet, emailAvailable}` with times as
//   "YYYY-MM-DD HH:MM:SS" in UTC.
// * Emailed codes and recovery keys are 48 hexadecimal characters.
use serde::Deserialize;
use serde_json::{json, Value};

use crate::services::api::{self, Auth};
use crate::types::PokerError;

/// Cases per page of the list.
pub const CASE_PAGE: u32 = 20;

/// What a case is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CaseKind {
    #[default]
    Support,
    Report,
    Appeal,
}

impl CaseKind {
    pub const ALL: [CaseKind; 3] = [CaseKind::Support, CaseKind::Report, CaseKind::Appeal];

    pub fn wire(self) -> &'static str {
        match self {
            CaseKind::Support => "support",
            CaseKind::Report => "report",
            CaseKind::Appeal => "appeal",
        }
    }

    pub fn from_wire(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.wire() == text.trim().to_ascii_lowercase())
    }

    pub fn label(self) -> &'static str {
        match self {
            CaseKind::Support => "Help request",
            CaseKind::Report => "Player report",
            CaseKind::Appeal => "Appeal",
        }
    }
}

/// "Help request" for `support`; unknown kinds are shown as words.
pub fn kind_label(kind: &str) -> String {
    CaseKind::from_wire(kind)
        .map(|kind| kind.label().to_string())
        .unwrap_or_else(|| crate::utils::format::field_label(kind))
}

/// "Open" / "Resolved"; unknown states are shown as words.
pub fn state_label(state: &str) -> String {
    match state {
        "open" => "Open".to_string(),
        "resolved" => "Resolved".to_string(),
        other => crate::utils::format::field_label(other),
    }
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
pub struct CaseEvent {
    #[serde(default)]
    pub revision: u32,
    /// Unix milliseconds.
    #[serde(default)]
    pub created: f64,
    /// State of the case after this event.
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub message: String,
    /// `player` or `support`.
    #[serde(default)]
    pub author: String,
}

impl CaseEvent {
    pub fn from_support(&self) -> bool {
        self.author != "player"
    }
}

/// A case as the list shows it; `events` is filled only for a single case.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
pub struct Case {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub subject: String,
    /// The hand the case is about, if one was attached.
    #[serde(default)]
    pub game: Option<String>,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub created: f64,
    #[serde(default)]
    pub revision: u32,
    #[serde(default)]
    pub updated: f64,
    #[serde(default)]
    pub events: Vec<CaseEvent>,
}

impl Case {
    pub fn is_resolved(&self) -> bool {
        self.state == "resolved"
    }
}

/// RFC 3339 text for a Unix-millisecond time, for `format::timestamp`.
pub fn millis_text(millis: f64) -> String {
    chrono::DateTime::<chrono::Utc>::from_timestamp_millis(millis as i64)
        .map(|moment| moment.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
        .unwrap_or_default()
}

/// One page of the list. The server gives no "has more" marker, so one row
/// more than the page is requested and dropped again.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CasePage {
    pub cases: Vec<Case>,
    pub has_more: bool,
}

fn page_from(value: Value, page: usize) -> Result<CasePage, PokerError> {
    let list = match value.get("cases") {
        Some(list) if list.is_array() => list.clone(),
        _ => value,
    };
    let mut cases: Vec<Case> = serde_json::from_value(list).map_err(PokerError::SerializationError)?;
    let has_more = cases.len() > page;
    cases.truncate(page);
    Ok(CasePage { cases, has_more })
}

pub async fn list_cases(offset: u32) -> Result<CasePage, PokerError> {
    let path = format!("/api/cases?limit={}&offset={}", CASE_PAGE + 1, offset);
    page_from(api::get(&path, Auth::Bearer).await?, CASE_PAGE as usize)
}

fn is_missing_case(error: &PokerError) -> bool {
    matches!(error, PokerError::GameError(message)
        if message.contains("Case not found") || message.contains("Invalid case query"))
}

/// One case with its thread; `Ok(None)` when there is no such case of yours.
pub async fn get_case(id: &str) -> Result<Option<Case>, PokerError> {
    if uuid::Uuid::parse_str(id.trim()).is_err() {
        return Ok(None);
    }
    match api::get::<Case>(&format!("/api/cases/{}", id.trim()), Auth::Bearer).await {
        Ok(case) => Ok(Some(case)),
        Err(error) if is_missing_case(&error) => Ok(None),
        Err(error) => Err(error),
    }
}

/// What the server answers to a write: the case's new revision and state.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
pub struct CaseReceipt {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub revision: u32,
    #[serde(default)]
    pub state: String,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct NewCase {
    pub kind: CaseKind,
    pub subject: String,
    pub message: String,
    /// The player a report is about.
    pub target: Option<String>,
    pub game: Option<String>,
}

impl NewCase {
    fn body(&self) -> Value {
        let mut body = json!({
            "kind": self.kind.wire(),
            "subject": self.subject.trim(),
            "message": self.message.trim(),
        });
        if let Some(target) = &self.target {
            body["target"] = json!(target);
        }
        if let Some(game) = &self.game {
            body["game"] = json!(game);
        }
        body
    }
}

pub async fn create_case(case: &NewCase) -> Result<CaseReceipt, PokerError> {
    api::post("/api/cases", &case.body(), Auth::Bearer).await
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaseAction {
    Reply,
    Reopen,
}

impl CaseAction {
    fn wire(self) -> &'static str {
        match self {
            CaseAction::Reply => "reply",
            CaseAction::Reopen => "reopen",
        }
    }
}

pub async fn update_case(
    id: &str,
    revision: u32,
    action: CaseAction,
    message: &str,
) -> Result<CaseReceipt, PokerError> {
    let body = json!({ "revision": revision, "action": action.wire(), "message": message.trim() });
    api::post(&format!("/api/cases/{}", id), &body, Auth::Bearer).await
}

/// The case changed on the server since it was loaded (409).
pub fn is_stale(error: &PokerError) -> bool {
    matches!(error, PokerError::GameError(message) if message.contains("Refresh this case"))
}

/// The ten-a-day allowance of new cases is used up (429).
pub fn is_daily_limit(error: &PokerError) -> bool {
    matches!(error, PokerError::GameError(message) if message.contains("Daily case limit"))
}

/// Username and password for the signed-out appeal. Held in memory by the
/// open page only; never stored.
#[derive(Clone, PartialEq, Default)]
pub struct AppealLogin {
    pub username: String,
    pub password: String,
}

impl AppealLogin {
    fn body(&self) -> Value {
        json!({ "username": self.username.trim(), "password": self.password })
    }
}

/// The credentials were refused (401), as opposed to any other failure.
pub fn is_refused_login(error: &PokerError) -> bool {
    matches!(error, PokerError::AuthenticationError(_))
}

pub async fn appeal_open(login: &AppealLogin, subject: &str, message: &str) -> Result<CaseReceipt, PokerError> {
    let mut body = login.body();
    body["subject"] = json!(subject.trim());
    body["message"] = json!(message.trim());
    api::post("/api/account/appeal", &body, Auth::None).await
}

pub async fn appeal_read(login: &AppealLogin, id: &str) -> Result<Option<Case>, PokerError> {
    let mut body = login.body();
    body["id"] = json!(id);
    match api::post::<Value, Case>("/api/account/appeal", &body, Auth::None).await {
        Ok(case) => Ok(Some(case)),
        Err(error) if is_missing_case(&error) => Ok(None),
        Err(error) => Err(error),
    }
}

pub async fn appeal_reply(login: &AppealLogin, id: &str, revision: u32, message: &str) -> Result<CaseReceipt, PokerError> {
    let mut body = login.body();
    body["id"] = json!(id);
    body["revision"] = json!(revision);
    body["message"] = json!(message.trim());
    api::post("/api/account/appeal", &body, Auth::None).await
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionInfo {
    #[serde(default)]
    pub id: String,
    /// "YYYY-MM-DD HH:MM:SS" in UTC.
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub expires_at: String,
    /// The session this browser is using.
    #[serde(default)]
    pub current: bool,
}

/// The server's "YYYY-MM-DD HH:MM:SS" (UTC) as RFC 3339, for
/// `format::timestamp`; anything else is passed through.
pub fn sql_time_text(text: &str) -> String {
    match chrono::NaiveDateTime::parse_from_str(text.trim(), "%Y-%m-%d %H:%M:%S") {
        Ok(moment) => moment.and_utc().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        Err(_) => text.trim().to_string(),
    }
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountSecurity {
    #[serde(default)]
    pub sessions: Vec<SessionInfo>,
    #[serde(default)]
    pub email_verified: bool,
    #[serde(default)]
    pub recovery_key_set: bool,
    /// Whether this server can send email at all.
    #[serde(default)]
    pub email_available: bool,
}

pub async fn account_security() -> Result<AccountSecurity, PokerError> {
    api::get("/api/account/sessions", Auth::Bearer).await
}

/// Which sessions to end.
#[derive(Debug, Clone, PartialEq)]
pub enum Revoke {
    One(String),
    Others,
    All,
}

/// End sessions; answers how many were ended.
pub async fn revoke(which: &Revoke) -> Result<u32, PokerError> {
    let target = match which {
        Revoke::One(id) => id.as_str(),
        Revoke::Others => "others",
        Revoke::All => "all",
    };
    let value: Value = api::post("/api/account/revoke", &json!({ "sessionId": target }), Auth::Bearer).await?;
    Ok(value.get("revoked").and_then(Value::as_u64).unwrap_or(0) as u32)
}

/// The current password was not accepted (403 "Password required").
pub fn is_wrong_password(error: &PokerError) -> bool {
    matches!(error, PokerError::GameError(message) if message.contains("Password required"))
}

/// Issue a new offline recovery key (replacing any earlier one). The key is
/// returned once and must not be stored by the client.
pub async fn issue_recovery_key(password: &str) -> Result<String, PokerError> {
    let value: Value = api::post("/api/account/recovery-key", &json!({ "password": password }), Auth::Bearer).await?;
    value
        .get("recoveryKey")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| PokerError::GameError("The server did not return a recovery key".to_string()))
}

/// Ask for a verification code to be mailed to the account's address.
pub async fn request_verification(password: &str) -> Result<(), PokerError> {
    api::post::<Value, Value>("/api/account/verify", &json!({ "password": password }), Auth::Bearer)
        .await
        .map(|_| ())
}

pub async fn confirm_email(code: &str) -> Result<(), PokerError> {
    api::post::<Value, Value>("/api/account/confirm", &json!({ "code": code }), Auth::Bearer)
        .await
        .map(|_| ())
}

/// The code (or recovery key) was wrong, used or expired, or the new
/// password was not accepted: the server gives one answer for all of them.
pub fn is_invalid_code(error: &PokerError) -> bool {
    matches!(error, PokerError::GameError(message) if message.contains("Invalid request or expired code"))
}

/// This server cannot send email (503).
pub fn is_email_unavailable(error: &PokerError) -> bool {
    matches!(error, PokerError::GameError(message) if message.contains("Email delivery unavailable"))
}

pub async fn forgot_password(email: &str) -> Result<(), PokerError> {
    api::post::<Value, Value>("/api/account/forgot", &json!({ "email": email.trim() }), Auth::None)
        .await
        .map(|_| ())
}

pub async fn reset_password(code: &str, password: &str) -> Result<(), PokerError> {
    api::post::<Value, Value>("/api/account/reset", &json!({ "code": code, "password": password }), Auth::None)
        .await
        .map(|_| ())
}

/// Optional email: public staff updates to cases, and reminders before
/// scheduled tournaments. Both are off until the player turns them on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
pub struct EmailPreferences {
    #[serde(default)]
    pub support: bool,
    #[serde(default)]
    pub tournaments: bool,
}

pub async fn email_preferences() -> Result<EmailPreferences, PokerError> {
    api::get("/api/account/notifications", Auth::Bearer).await
}

pub async fn save_email_preferences(preferences: EmailPreferences) -> Result<EmailPreferences, PokerError> {
    let body = json!({ "support": preferences.support, "tournaments": preferences.tournaments });
    api::post("/api/account/notifications", &body, Auth::Bearer).await
}

/// The address has not been verified yet (409).
pub fn needs_verified_email(error: &PokerError) -> bool {
    matches!(error, PokerError::GameError(message) if message.contains("Verify your email first"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_case_list_and_detects_more() {
        let rows: Vec<Value> = (0..3)
            .map(|n| json!({"id": format!("id-{n}"), "kind": "report", "subject": "pt probe report",
                "game": if n == 0 { json!("6db7daa2-269b-402e-a62c-c8b57f2a1bdf") } else { Value::Null },
                "state": "open", "created": 1798488327288i64, "revision": 1, "updated": 1798488327288i64}))
            .collect();
        let page = page_from(Value::Array(rows.clone()), 2).unwrap();
        assert_eq!((page.cases.len(), page.has_more), (2, true));
        assert_eq!(page.cases[0].game.as_deref(), Some("6db7daa2-269b-402e-a62c-c8b57f2a1bdf"));
        assert_eq!(page.cases[1].game, None);
        let page = page_from(Value::Array(rows), 3).unwrap();
        assert_eq!((page.cases.len(), page.has_more), (3, false));
        assert!(page_from(json!([]), 20).unwrap().cases.is_empty());
    }

    #[test]
    fn reads_a_case_thread() {
        let case: Case = serde_json::from_value(json!({"id":"2d5758d7-7e33-4b57-a80b-1ded44aa5716","kind":"support",
            "subject":"pt probe case","game":null,"state":"resolved","created":1798488326506i64,"revision":3,"updated":1798488329000i64,
            "events":[{"revision":1,"created":1798488326506i64,"state":"open","message":"pt probe message","author":"player"},
                      {"revision":3,"created":1798488329000i64,"state":"resolved","message":"Done","author":"support"}]})).unwrap();
        assert!(case.is_resolved());
        assert_eq!(case.revision, 3);
        assert!(!case.events[0].from_support() && case.events[1].from_support());
        assert_eq!(millis_text(case.created), "2026-12-28T20:05:26Z");
        assert_eq!(kind_label(&case.kind), "Help request");
        assert_eq!(state_label(&case.state), "Resolved");
    }

    #[test]
    fn new_case_body_omits_what_is_not_set() {
        let case = NewCase { kind: CaseKind::Support, subject: " Hi there ".into(), message: " m ".into(), ..Default::default() };
        assert_eq!(case.body(), json!({"kind": "support", "subject": "Hi there", "message": "m"}));
        let case = NewCase { kind: CaseKind::Report, subject: "abc".into(), message: "m".into(),
            target: Some("t".into()), game: Some("g".into()) };
        assert_eq!(case.body(), json!({"kind": "report", "subject": "abc", "message": "m", "target": "t", "game": "g"}));
        assert_eq!(CaseKind::from_wire("APPEAL"), Some(CaseKind::Appeal));
        assert_eq!(CaseKind::from_wire("investigation"), None);
    }

    #[test]
    fn reads_account_security() {
        let security: AccountSecurity = serde_json::from_value(json!({"sessions":[
            {"id":"99403dfc-4dc8-44ff-bf9c-e41752c492ef","createdAt":"2026-12-28 20:05:25","expiresAt":"2027-01-04 20:05:25","current":true},
            {"id":"1a835fc8-7881-4396-8535-5cc74912a007","createdAt":"2026-12-28 12:47:24","expiresAt":"2027-01-04 12:47:24","current":false}],
            "emailVerified":false,"recoveryKeySet":true,"emailAvailable":true})).unwrap();
        assert!(security.sessions[0].current && !security.sessions[1].current);
        assert!(!security.email_verified && security.recovery_key_set && security.email_available);
        assert_eq!(sql_time_text(&security.sessions[0].created_at), "2026-12-28T20:05:25Z");
        assert_eq!(sql_time_text("2026-12-28T20:05:25Z"), "2026-12-28T20:05:25Z");
    }

    #[test]
    fn classifies_refusals() {
        let game = |text: &str| PokerError::GameError(text.to_string());
        assert!(is_stale(&game("Refresh this case")));
        assert!(is_daily_limit(&game("Daily case limit reached")));
        assert!(needs_verified_email(&game("Verify your email first")));
        assert!(is_wrong_password(&game("Password required")));
        assert!(is_invalid_code(&game("Invalid request or expired code")));
        assert!(is_email_unavailable(&game("Email delivery unavailable. Use a saved recovery key.")));
        assert!(is_refused_login(&PokerError::AuthenticationError("Authentication required".to_string())));
        assert!(!is_stale(&game("Case not found")));
    }
}
