// Support cases, the signed-out appeal, account security and email
// preferences (`/api/cases`, `/api/account/*`).
//
// Shapes recorded from the staging server (release 1cb168ac7b59):
//
// * `POST /cases {kind, subject, message, target?, game?}` answers
//   `{id, revision: 1, state: "open"}`. 400 "A different player is required"
//   (a report without `target`, or about yourself), 404 "Player not found",
//   400 "Invalid case", 429 `DAILY_CASE_LIMIT` "Daily case limit reached"
//   (ten a rolling day) with `Retry-After`/`error.retryAfter`: the seconds
//   until the oldest of the ten is a day old.
// * `GET /cases?limit=&offset=` answers a list of
//   `{id, kind, subject, game, target?, state, created, revision, updated}`
//   (times in Unix milliseconds; `target`, the reported player's id, only
//   on reports), most recently updated first, and next to `data` the
//   member `pagination: {limit, offset, hasMore, nextOffset}`.
// * `GET /cases/{id}` adds `events: [{revision, created, state, message,
//   author: "player" | "support"}]` in order. 404 "Case not found", 400
//   "Invalid case query" for an id that is not a UUID.
// * `POST /cases/{id} {revision, action: "reply" | "reopen", message}`
//   answers `{id, revision, state}`; 409 "Refresh this case" when the
//   revision is stale, when replying to a resolved case or reopening an
//   open one.
// * `POST /account/appeal` takes `{username, password}` (`username` may be
//   the username or the email) plus `{subject, message}` to open an appeal, `{id}` to read
//   it, `{id, revision, message}` to reply. 401 "Authentication required".
// * `GET /account/sessions` answers `{sessions: [{id, createdAt, expiresAt,
//   device, browser, current}], emailVerified, recoveryKeySet,
//   emailAvailable, emailRestricted}` with times as "YYYY-MM-DD HH:MM:SS" in
//   UTC. `device` (Desktop, Mobile, Tablet, Unknown) and `browser` (Chrome,
//   Firefox, Safari, Edge, Unknown) are what the signing-in browser claimed
//   about itself: hints, not facts.
// * Emailed codes and recovery keys are 48 hexadecimal characters. A code
//   that is not is refused with `INVALID_CODE_FORMAT`; a wrong, used or
//   expired one with `INVALID_OR_EXPIRED_CODE`; a weak new password with
//   `PASSWORD_POLICY` and the part of the rule that failed as the message.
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
    /// The reported player's id (reports only).
    #[serde(default)]
    pub target: Option<String>,
    /// The reported player's username, as the server names them.
    #[serde(default, rename = "targetUsername")]
    pub target_username: Option<String>,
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

/// One page of the list.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CasePage {
    pub cases: Vec<Case>,
    pub has_more: bool,
    /// The `offset` of the next page, when there is one.
    pub next_offset: Option<u32>,
}

/// Build a page from the list and the envelope's `pagination` member
/// (`{limit, offset, hasMore, nextOffset}`). A server that sends no
/// `pagination` is taken to have more exactly when the page came back full.
fn page_from(value: Value, pagination: Option<&Value>, offset: u32, page: usize) -> Result<CasePage, PokerError> {
    let list = match value.get("cases") {
        Some(list) if list.is_array() => list.clone(),
        _ => value,
    };
    let cases: Vec<Case> = serde_json::from_value(list).map_err(PokerError::SerializationError)?;
    let following = offset.saturating_add(cases.len() as u32);
    let (has_more, next_offset) = match pagination {
        Some(pagination) => {
            let next = pagination.get("nextOffset").and_then(Value::as_u64).map(|next| next as u32);
            let more = pagination.get("hasMore").and_then(Value::as_bool).unwrap_or(next.is_some());
            (more, more.then(|| next.unwrap_or(following)))
        }
        None => {
            let more = !cases.is_empty() && cases.len() >= page;
            (more, more.then_some(following))
        }
    };
    Ok(CasePage { cases, has_more, next_offset })
}

pub async fn list_cases(offset: u32) -> Result<CasePage, PokerError> {
    let path = format!("/api/cases?limit={}&offset={}", CASE_PAGE, offset);
    let (list, pagination) = api::get_paged::<Value>(&path, Auth::Bearer).await?;
    page_from(list, pagination.as_ref(), offset, CASE_PAGE as usize)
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

// ---------------------------------------------------------------------------
// Feedback (Phase 7B): `POST /api/feedback`
// ---------------------------------------------------------------------------
//
// Body: `{category, area, rating?, subject, message}` and nothing else: the
// server refuses unknown members, and the client never adds browser state,
// cards, tokens or logs by itself. The server sets the owner and its own
// release. Success is `{id, revision: 1, state: "open"}`: every accepted
// feedback opens ONE support case, read with `GET /api/cases/{id}` and
// counted in the same ten-a-day allowance as support cases.

pub const FEEDBACK_SUBJECT_MIN: usize = 3;
pub const FEEDBACK_SUBJECT_MAX: usize = 100;
pub const FEEDBACK_MESSAGE_MAX: usize = 2_000;

/// `(wire value, label, what it is for)`.
pub const FEEDBACK_CATEGORIES: [(&str, &str, &str); 3] = [
    ("bug", "Something is broken", "Something did not work the way it should."),
    ("idea", "An idea", "Something you would like added or changed."),
    ("experience", "How it felt", "What playing here is like for you, good or bad."),
];

/// `(wire value, label)`.
pub const FEEDBACK_AREAS: [(&str, &str); 7] = [
    ("lobby", "Lobby"),
    ("table", "Table"),
    ("tournament", "Tournaments"),
    ("club", "Clubs"),
    ("wallet", "Chips and wallet"),
    ("account", "Account"),
    ("other", "Something else"),
];

/// What the player wrote. Nothing here is filled in by the client.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Feedback {
    /// One of `FEEDBACK_CATEGORIES`, or empty while not chosen.
    pub category: String,
    /// One of `FEEDBACK_AREAS`, or empty while not chosen.
    pub area: String,
    /// 1 to 5, optional.
    pub rating: Option<u8>,
    pub subject: String,
    pub message: String,
}

impl Feedback {
    pub fn is_empty(&self) -> bool {
        self.category.is_empty() && self.area.is_empty() && self.rating.is_none() && self.subject.trim().is_empty() && self.message.trim().is_empty()
    }

    /// The first problem with one field (`category`, `area`, `rating`,
    /// `subject`, `message`: the server's own field names), by the server's
    /// rules: lengths are counted after trimming.
    pub fn check(&self, field: &str) -> Result<(), String> {
        match field {
            "category" if !FEEDBACK_CATEGORIES.iter().any(|(wire, ..)| *wire == self.category) => Err("Choose what kind of feedback this is".to_string()),
            "area" if !FEEDBACK_AREAS.iter().any(|(wire, _)| *wire == self.area) => Err("Choose the part of the game it is about".to_string()),
            "rating" if self.rating.is_some_and(|rating| !(1..=5).contains(&rating)) => Err("A rating is a whole number from 1 to 5".to_string()),
            "subject" => match self.subject.trim().chars().count() {
                0 => Err("Give your feedback a short subject".to_string()),
                short if short < FEEDBACK_SUBJECT_MIN => Err(format!("Use at least {} characters", FEEDBACK_SUBJECT_MIN)),
                long if long > FEEDBACK_SUBJECT_MAX => Err(format!("Use at most {} characters (this has {})", FEEDBACK_SUBJECT_MAX, long)),
                _ => Ok(()),
            },
            "message" => match self.message.trim().chars().count() {
                0 => Err("Write your message".to_string()),
                long if long > FEEDBACK_MESSAGE_MAX => Err(format!("Use at most 2,000 characters (this has {})", long)),
                _ => Ok(()),
            },
            _ => Ok(()),
        }
    }

    /// Every field with a problem, in form order.
    pub fn problems(&self) -> Vec<(&'static str, String)> {
        FEEDBACK_FIELDS.into_iter().filter_map(|field| self.check(field).err().map(|problem| (field, problem))).collect()
    }

    /// Exactly the documented members; `rating` is left out when not given.
    pub fn body(&self) -> Value {
        let mut body = json!({
            "category": self.category,
            "area": self.area,
            "subject": self.subject.trim(),
            "message": self.message.trim(),
        });
        if let Some(rating) = self.rating {
            body["rating"] = json!(rating);
        }
        body
    }

    /// The subject the support case gets (`[category/area] subject`), used
    /// to find the case again after an answer was lost.
    pub fn case_subject(&self) -> String {
        format!("[{}/{}] {}", self.category, self.area, self.subject.trim())
    }
}

/// The form's fields in order, by the server's names.
pub const FEEDBACK_FIELDS: [&str; 5] = ["category", "area", "rating", "subject", "message"];

/// Why a feedback was not accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FeedbackRefusal {
    /// 400 `INVALID_FEEDBACK` about one of `FEEDBACK_FIELDS`.
    Field(&'static str),
    /// 400 `INVALID_FEEDBACK` about the body as a whole (or a field this
    /// form does not have).
    Body,
    /// 429 `DAILY_CASE_LIMIT`, with the wait in seconds when the server said.
    DailyLimit(Option<u64>),
    /// 413 `PAYLOAD_TOO_LARGE`.
    TooLarge,
    /// 401: the session is over.
    SignedOut,
    /// One of the launch codes (maintenance): the sentence to show.
    Paused(&'static str),
    /// No answer, a timeout or a 5xx: it is not known whether a case was
    /// opened. The case list must be read before offering to send again.
    Unknown,
    /// Anything else, in the server's words.
    Other(String),
}

/// Sort a failed `POST /api/feedback` from what the answer carried.
pub fn feedback_refusal_from(code: Option<&str>, field: Option<&str>, status: Option<u16>, retry_after: Option<u64>, network: bool, message: &str) -> FeedbackRefusal {
    if let Some(text) = code.and_then(crate::services::status_service::explain) {
        return FeedbackRefusal::Paused(text);
    }
    match (code, status) {
        (Some("INVALID_FEEDBACK"), _) => match field.and_then(|named| FEEDBACK_FIELDS.into_iter().find(|known| *known == named)) {
            Some(field) => FeedbackRefusal::Field(field),
            None => FeedbackRefusal::Body,
        },
        (Some("DAILY_CASE_LIMIT"), _) => FeedbackRefusal::DailyLimit(retry_after),
        (Some("PAYLOAD_TOO_LARGE"), _) | (_, Some(413)) => FeedbackRefusal::TooLarge,
        (_, Some(401)) => FeedbackRefusal::SignedOut,
        (_, Some(status)) if status >= 500 => FeedbackRefusal::Unknown,
        // No HTTP answer at all (offline, a timeout, a dropped connection:
        // the API layer may word it in several ways): nothing is known.
        (None, None) => FeedbackRefusal::Unknown,
        (_, None) if network => FeedbackRefusal::Unknown,
        _ => FeedbackRefusal::Other(message.to_string()),
    }
}

/// Send the feedback. One accepted call opens one case, so this is never
/// repeated automatically.
pub async fn submit_feedback(feedback: &Feedback) -> Result<CaseReceipt, FeedbackRefusal> {
    match api::post::<Value, CaseReceipt>("/api/feedback", &feedback.body(), Auth::Bearer).await {
        Ok(receipt) if uuid::Uuid::parse_str(receipt.id.trim()).is_ok() => Ok(receipt),
        // Accepted, but the answer names no case: look in the list.
        Ok(_) => Err(FeedbackRefusal::Unknown),
        Err(error) => {
            let (network, message) = match &error {
                PokerError::NetworkError(message) => (true, message.clone()),
                PokerError::AuthenticationError(_) => return Err(FeedbackRefusal::SignedOut),
                PokerError::GameError(message) => (false, message.clone()),
                other => (false, other.to_string()),
            };
            let code = api::error_code(&error);
            if let Some(code) = &code {
                crate::services::status_service::rejected(code);
            }
            Err(feedback_refusal_from(
                code.as_deref(),
                api::error_field(&error).as_deref(),
                api::error_status(&error),
                api::retry_after_seconds(&error),
                network,
                &message,
            ))
        }
    }
}

/// After an answer was lost: the case this feedback opened, if the newest
/// cases include one with its subject that was created at or after
/// `sent_at` (Unix ms, with a minute's allowance for clocks). `Ok(None)`
/// means the list was read and it is not there.
pub async fn find_feedback_case(feedback: &Feedback, sent_at: f64) -> Result<Option<Case>, PokerError> {
    let page = list_cases(0).await?;
    Ok(pick_feedback_case(&page.cases, feedback, sent_at))
}

fn pick_feedback_case(cases: &[Case], feedback: &Feedback, sent_at: f64) -> Option<Case> {
    let subject = feedback.case_subject();
    cases.iter().filter(|case| case.subject == subject && case.created >= sent_at - 60_000.0).max_by(|a, b| a.created.total_cmp(&b.created)).cloned()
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
    api::error_code(error).as_deref() == Some("DAILY_CASE_LIMIT")
        || matches!(error, PokerError::GameError(message) if message.contains("Daily case limit"))
}

/// When the next case can be opened, from the server's retry time:
/// "in about 3 hours", "in about 25 minutes", "in less than a minute".
pub fn wait_text(seconds: u64) -> String {
    let plural = |count: u64, unit: &str| format!("in about {} {}{}", count, unit, if count == 1 { "" } else { "s" });
    if seconds < 60 {
        "in less than a minute".to_string()
    } else if seconds < 90 * 60 {
        plural(seconds.div_ceil(60), "minute")
    } else {
        plural(seconds.div_ceil(3600), "hour")
    }
}

/// Username (or email) and password for the signed-out appeal. Held in
/// memory by the open page only; never stored.
#[derive(Clone, PartialEq, Default)]
pub struct AppealLogin {
    /// The username or the email address; the server takes either here.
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
    /// Desktop, Mobile, Tablet or Unknown: what the browser claimed when it
    /// signed in. A hint only.
    #[serde(default)]
    pub device: String,
    /// Chrome, Firefox, Safari, Edge or Unknown. A hint only.
    #[serde(default)]
    pub browser: String,
    /// The session this browser is using.
    #[serde(default)]
    pub current: bool,
}

impl SessionInfo {
    /// "Chrome on Desktop", "Firefox", "Mobile", or `None` when the server
    /// recognised neither (sessions from before it kept these, and clients
    /// it does not know).
    pub fn client_hint(&self) -> Option<String> {
        let known = |text: &str| {
            let text = text.trim();
            (!text.is_empty() && !text.eq_ignore_ascii_case("unknown")).then(|| text.to_string())
        };
        match (known(&self.browser), known(&self.device)) {
            (Some(browser), Some(device)) => Some(format!("{} on {}", browser, device)),
            (Some(one), None) | (None, Some(one)) => Some(one),
            (None, None) => None,
        }
    }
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
    /// The server sends email only to approved test mailboxes (staging), so
    /// a code asked for here will probably never arrive.
    #[serde(default)]
    pub email_restricted: bool,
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

/// The current password was not accepted (`403 PASSWORD_REQUIRED`, field
/// `password`). The words are only the fallback for an answer without a code.
pub fn is_wrong_password(error: &PokerError) -> bool {
    api::error_code(error).as_deref() == Some("PASSWORD_REQUIRED")
        || matches!(error, PokerError::GameError(message) if message.contains("Password required"))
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

/// The code (or recovery key) was wrong, used or expired
/// (`INVALID_OR_EXPIRED_CODE`), or not 48 hexadecimal characters
/// (`INVALID_CODE_FORMAT`). The message texts are the fallback for an answer
/// without a code, including the single sentence older servers gave.
pub fn is_invalid_code(error: &PokerError) -> bool {
    matches!(api::error_code(error).as_deref(), Some("INVALID_OR_EXPIRED_CODE" | "INVALID_CODE_FORMAT"))
        || matches!(error, PokerError::GameError(message)
            if message.contains("Invalid or expired code")
                || message.contains("Expected 48 lowercase hexadecimal characters")
                || message.contains("Invalid request or expired code"))
}

/// The new password broke the server's rule (`PASSWORD_POLICY`); the
/// message names the part that failed.
pub fn is_password_policy(error: &PokerError) -> bool {
    api::error_code(error).as_deref() == Some("PASSWORD_POLICY")
        || (api::error_field(error).as_deref() == Some("password")
            && matches!(error, PokerError::GameError(message) if message.starts_with("Password must")))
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

/// The address has not been verified yet (`409 EMAIL_VERIFICATION_REQUIRED`).
/// The words are only the fallback for an answer without a code.
pub fn needs_verified_email(error: &PokerError) -> bool {
    api::error_code(error).as_deref() == Some("EMAIL_VERIFICATION_REQUIRED")
        || matches!(error, PokerError::GameError(message) if message.contains("Verify your email first"))
}

#[cfg(test)]
mod feedback_tests {
    use super::*;

    fn good() -> Feedback {
        Feedback {
            category: "bug".into(),
            area: "table".into(),
            rating: Some(3),
            subject: "Seat status after reconnect".into(),
            message: "I returned to the lobby and the table still showed my seat as reserved.".into(),
        }
    }

    #[test]
    fn feedback_is_checked_by_the_servers_rules() {
        assert!(good().problems().is_empty());
        assert!(Feedback { rating: None, ..good() }.problems().is_empty(), "the rating is optional");
        // Nothing chosen or written: every required field, in form order.
        let empty = Feedback::default();
        assert!(empty.is_empty());
        assert_eq!(empty.problems().iter().map(|(field, _)| *field).collect::<Vec<_>>(), ["category", "area", "subject", "message"]);
        // Values the server does not list.
        assert!(Feedback { category: "praise".into(), ..good() }.check("category").is_err());
        assert!(Feedback { area: "cashier".into(), ..good() }.check("area").is_err());
        for rating in [0, 6, 9] {
            assert!(Feedback { rating: Some(rating), ..good() }.check("rating").is_err(), "{}", rating);
        }
        for rating in 1..=5 {
            assert!(Feedback { rating: Some(rating), ..good() }.check("rating").is_ok());
        }
        // Lengths count after trimming, in characters.
        assert!(Feedback { subject: "  ab  ".into(), ..good() }.check("subject").is_err());
        assert!(Feedback { subject: " abc ".into(), ..good() }.check("subject").is_ok());
        assert!(Feedback { subject: "é".repeat(100), ..good() }.check("subject").is_ok());
        assert!(Feedback { subject: "é".repeat(101), ..good() }.check("subject").unwrap_err().contains("101"));
        assert!(Feedback { message: "   ".into(), ..good() }.check("message").is_err());
        assert!(Feedback { message: "x".into(), ..good() }.check("message").is_ok());
        assert!(Feedback { message: "x".repeat(2_000), ..good() }.check("message").is_ok());
        assert!(Feedback { message: format!(" {} ", "x".repeat(2_000)), ..good() }.check("message").is_ok());
        assert!(Feedback { message: "x".repeat(2_001), ..good() }.check("message").unwrap_err().contains("2001"));
        // Every documented value is offered.
        assert_eq!(FEEDBACK_CATEGORIES.map(|(wire, ..)| wire), ["bug", "idea", "experience"]);
        assert_eq!(FEEDBACK_AREAS.map(|(wire, _)| wire), ["lobby", "table", "tournament", "club", "wallet", "account", "other"]);
    }

    #[test]
    fn the_body_has_the_documented_members_and_nothing_else() {
        let body = Feedback { subject: "  Seat status  ".into(), message: "\n text \n".into(), ..good() }.body();
        let mut keys: Vec<_> = body.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        assert_eq!(keys, ["area", "category", "message", "rating", "subject"]);
        assert_eq!(body, json!({"category": "bug", "area": "table", "rating": 3, "subject": "Seat status", "message": "text"}));
        let unrated = Feedback { rating: None, ..good() }.body();
        assert!(unrated.get("rating").is_none(), "no rating: the member is left out, not null");
        assert_eq!(unrated.as_object().unwrap().len(), 4);
        assert_eq!(good().case_subject(), "[bug/table] Seat status after reconnect");
    }

    #[test]
    fn refusals_are_sorted_by_code_field_and_status() {
        let sort = |code, field, status, retry, network| feedback_refusal_from(code, field, status, retry, network, "words");
        for field in FEEDBACK_FIELDS {
            assert_eq!(sort(Some("INVALID_FEEDBACK"), Some(field), Some(400), None, false), FeedbackRefusal::Field(field));
        }
        assert_eq!(sort(Some("INVALID_FEEDBACK"), Some("body"), Some(400), None, false), FeedbackRefusal::Body);
        assert_eq!(sort(Some("INVALID_FEEDBACK"), Some("<b>x</b>"), Some(400), None, false), FeedbackRefusal::Body, "an unknown field name is never shown");
        assert_eq!(sort(Some("INVALID_FEEDBACK"), None, Some(400), None, false), FeedbackRefusal::Body);
        assert_eq!(sort(Some("DAILY_CASE_LIMIT"), None, Some(429), Some(7_200), false), FeedbackRefusal::DailyLimit(Some(7_200)));
        assert_eq!(sort(Some("PAYLOAD_TOO_LARGE"), None, Some(413), None, false), FeedbackRefusal::TooLarge);
        assert_eq!(sort(None, None, Some(413), None, false), FeedbackRefusal::TooLarge);
        assert_eq!(sort(None, None, Some(401), None, false), FeedbackRefusal::SignedOut);
        assert!(matches!(sort(Some("MAINTENANCE"), None, Some(503), None, false), FeedbackRefusal::Paused(text) if text.contains("Maintenance")));
        // Not known whether it arrived: a lost answer or a transient 503.
        assert_eq!(sort(None, None, Some(503), None, false), FeedbackRefusal::Unknown);
        assert_eq!(sort(None, None, None, None, true), FeedbackRefusal::Unknown);
        assert_eq!(sort(None, None, None, None, false), FeedbackRefusal::Unknown, "no status and no code: no answer came back");
        assert_eq!(sort(None, None, Some(405), None, false), FeedbackRefusal::Other("words".into()));
    }

    #[test]
    fn a_lost_answer_is_resolved_from_the_case_list() {
        let case = |id: &str, subject: &str, created: f64| Case { id: id.into(), subject: subject.into(), created, kind: "support".into(), state: "open".into(), ..Case::default() };
        let sent = 1_798_641_441_000.0;
        let cases = vec![
            case("new", "[bug/table] Seat status after reconnect", sent + 80.0),
            case("other", "[idea/other] Something else", sent + 90.0),
            case("old", "[bug/table] Seat status after reconnect", sent - 86_400_000.0),
        ];
        assert_eq!(pick_feedback_case(&cases, &good(), sent).map(|found| found.id), Some("new".to_string()));
        // Only yesterday's identical feedback: this one did not arrive.
        assert_eq!(pick_feedback_case(&cases[2..], &good(), sent), None);
        assert_eq!(pick_feedback_case(&[], &good(), sent), None);
        // The newest of two that match.
        let twice = vec![case("a", "[bug/table] Seat status after reconnect", sent + 5.0), case("b", "[bug/table] Seat status after reconnect", sent + 9.0)];
        assert_eq!(pick_feedback_case(&twice, &good(), sent).map(|found| found.id), Some("b".to_string()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_case_list_and_detects_more() {
        let rows: Vec<Value> = (0..3)
            .map(|n| json!({"id": format!("id-{n}"), "kind": "report", "subject": "pt probe report",
                "game": if n == 0 { json!("6db7daa2-269b-402e-a62c-c8b57f2a1bdf") } else { Value::Null },
                "target": "0c5a8a9e-3f39-4a5e-9d0c-0c9d2f3f6a11",
                "state": "open", "created": 1798488327288i64, "revision": 1, "updated": 1798488327288i64}))
            .collect();
        // The server says whether there is more, and where it starts.
        let more = json!({"limit": 3, "offset": 20, "hasMore": true, "nextOffset": 23});
        let page = page_from(Value::Array(rows.clone()), Some(&more), 20, 3).unwrap();
        assert_eq!((page.cases.len(), page.has_more, page.next_offset), (3, true, Some(23)));
        assert_eq!(page.cases[0].game.as_deref(), Some("6db7daa2-269b-402e-a62c-c8b57f2a1bdf"));
        assert_eq!(page.cases[1].game, None);
        assert_eq!(page.cases[0].target.as_deref(), Some("0c5a8a9e-3f39-4a5e-9d0c-0c9d2f3f6a11"));
        assert_eq!(page.cases[0].target_username, None);
        let named: Case = serde_json::from_value(json!({"id": "c", "kind": "report", "subject": "s", "game": null,
            "target": "0c5a8a9e-3f39-4a5e-9d0c-0c9d2f3f6a11", "targetUsername": "pt_bob", "state": "open",
            "created": 1.0, "revision": 1, "updated": 1.0}))
        .unwrap();
        assert_eq!(named.target_username.as_deref(), Some("pt_bob"));
        let last = json!({"limit": 3, "offset": 0, "hasMore": false, "nextOffset": null});
        let page = page_from(Value::Array(rows.clone()), Some(&last), 0, 3).unwrap();
        assert_eq!((page.cases.len(), page.has_more, page.next_offset), (3, false, None));
        // Without `pagination`: a full page may have more, a short one has not.
        let page = page_from(Value::Array(rows.clone()), None, 6, 3).unwrap();
        assert_eq!((page.has_more, page.next_offset), (true, Some(9)));
        let page = page_from(Value::Array(rows), None, 0, 20).unwrap();
        assert_eq!((page.cases.len(), page.has_more, page.next_offset), (3, false, None));
        assert!(!page_from(json!([]), None, 0, 20).unwrap().has_more);
    }

    #[test]
    fn words_the_wait_for_the_next_case() {
        assert_eq!(wait_text(1), "in less than a minute");
        assert_eq!(wait_text(61), "in about 2 minutes");
        assert_eq!(wait_text(60), "in about 1 minute");
        assert_eq!(wait_text(3 * 3600 - 5), "in about 3 hours");
        assert_eq!(wait_text(86_400), "in about 24 hours");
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
            {"id":"99403dfc-4dc8-44ff-bf9c-e41752c492ef","createdAt":"2026-12-28 20:05:25","expiresAt":"2027-01-04 20:05:25","device":"Desktop","browser":"Chrome","current":true},
            {"id":"1a835fc8-7881-4396-8535-5cc74912a007","createdAt":"2026-12-28 12:47:24","expiresAt":"2027-01-04 12:47:24","device":"Unknown","browser":"Unknown","current":false},
            {"id":"5b835fc8-7881-4396-8535-5cc74912a007","createdAt":"2026-12-28 12:47:24","expiresAt":"2027-01-04 12:47:24","device":"Mobile","browser":"Unknown","current":false},
            {"id":"6c835fc8-7881-4396-8535-5cc74912a007","createdAt":"2026-12-28 12:47:24","expiresAt":"2027-01-04 12:47:24","current":false}],
            "emailVerified":false,"recoveryKeySet":true,"emailAvailable":true,"emailRestricted":true})).unwrap();
        assert!(security.sessions[0].current && !security.sessions[1].current);
        assert!(!security.email_verified && security.recovery_key_set && security.email_available && security.email_restricted);
        assert_eq!(security.sessions[0].client_hint().as_deref(), Some("Chrome on Desktop"));
        assert_eq!(security.sessions[1].client_hint(), None);
        assert_eq!(security.sessions[2].client_hint().as_deref(), Some("Mobile"));
        assert_eq!(security.sessions[3].client_hint(), None);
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
        assert!(is_invalid_code(&game("Invalid or expired code")));
        assert!(is_invalid_code(&game("Expected 48 lowercase hexadecimal characters")));
        assert!(is_invalid_code(&game("Invalid request or expired code")));
        assert!(!is_invalid_code(&game("Password must contain at least one special character")));
        assert!(!is_password_policy(&game("Invalid or expired code")));
        assert!(is_email_unavailable(&game("Email delivery unavailable. Use a saved recovery key.")));
        assert!(is_refused_login(&PokerError::AuthenticationError("Authentication required".to_string())));
        assert!(!is_stale(&game("Case not found")));
    }
}
