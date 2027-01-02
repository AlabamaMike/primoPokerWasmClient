// Thin HTTP client for the serverless backend.
//
// Every endpoint answers with the envelope
//   { "success": bool, "data": T, "error": { "code", "message" }, "timestamp" }
// Authenticated calls send the JWT access token as a Bearer header and, on a
// 401, refresh the token pair once and retry. When the session cannot be
// renewed it is cleared, which the app shell turns into a return to login.
//
// Session storage: with "Remember me" the tokens and user record live in
// localStorage; without it they live in sessionStorage and end with the tab.
use std::cell::{Cell, RefCell};

use futures::future::{FutureExt, LocalBoxFuture, Shared};
use gloo_net::http::{Request, RequestBuilder, Response};
use gloo_storage::{LocalStorage, SessionStorage, Storage};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config;
use crate::types::PokerError;

pub const TOKEN_KEY: &str = "primo_poker_token";
pub const REFRESH_TOKEN_KEY: &str = "primo_poker_refresh_token";
pub const USER_KEY: &str = "primo_poker_user";
/// One-shot message shown on the login page (for example after an expired session).
pub const NOTICE_KEY: &str = "primo_poker_notice";

/// Fired on `window` whenever the stored session (tokens or user) changes.
pub const SESSION_EVENT: &str = "primo-session";
/// Fired on `window` whenever the backend becomes reachable or unreachable.
pub const NETWORK_EVENT: &str = "primo-network";

pub const SESSION_EXPIRED_NOTICE: &str = "Your session has expired. Please sign in again.";

// Staff restrictions. A suspension or ban deletes the player's sessions on
// the server, after which every call (and the token refresh) answers
// `401 Session expired` and table sockets are told `account_restricted`
// and closed with code 4003. Signing in with the right password then
// answers `403 ACCOUNT_RESTRICTED` with `error.restriction`
// (`{type: "ban" | "suspension", expiresAt}`); a wrong password is still an
// ordinary `401`, so the restriction is only told to someone who knows it.

/// Shown on the login page when the server ended a session that had not run out.
pub const SESSION_REVOKED_NOTICE: &str = "The server ended this session before it ran out. That happens when the session is signed out from another device, when the password is reset, and when staff suspend or ban the account. Sign in again. If the account is restricted, signing in with the right password says so and for how long.";
/// Shown on the login page after a table socket was closed as restricted
/// without saying how.
pub const ACCOUNT_RESTRICTED_NOTICE: &str = "Your account has been suspended or banned by staff, and you have been signed out. Sign in with your password to see which and until when, or send an appeal below.";
/// Where the restriction a table reported waits for the login page.
const RESTRICTION_KEY: &str = "primo_poker_restriction";
/// WebSocket close code the table uses for a restricted account.
pub const RESTRICTED_CLOSE_CODE: u16 = 4003;

/// Shown when the server is up but the browser was not allowed to complete
/// a request to one endpoint (missing or failing CORS headers).
pub const BROWSER_REFUSED_MESSAGE: &str =
    "The poker server does not accept this request from a web page (its cross-origin settings block it).";
/// How long a refused endpoint is left alone before it is tried again.
const REFUSED_RETRY_MS: f64 = 30_000.0;

thread_local! {
    /// Endpoints the browser could not call although the server answers, with
    /// the time of the last attempt.
    static REFUSED_ENDPOINTS: RefCell<std::collections::HashMap<String, f64>> =
        RefCell::new(std::collections::HashMap::new());
    static SERVER_UNREACHABLE: Cell<bool> = const { Cell::new(false) };
    static SIGNED_OUT_BY_USER: Cell<bool> = const { Cell::new(false) };
    static REFRESH_IN_FLIGHT: RefCell<Option<Shared<LocalBoxFuture<'static, RefreshOutcome>>>> =
        const { RefCell::new(None) };
    /// What the server said about recent refusals beyond their message,
    /// newest first, found again by the message a `PokerError` carries.
    static ERROR_DETAILS: RefCell<Vec<(String, ErrorDetails)>> = const { RefCell::new(Vec::new()) };
}

/// How many refusals are remembered for `error_code` and its siblings.
const ERROR_DETAILS_KEPT: usize = 32;

/// A staff restriction as the server states it when it refuses a sign-in
/// (`error.restriction`) or closes a table (`account_restricted` frame).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Restriction {
    /// `"ban"` or `"suspension"`; anything else is shown as a restriction.
    pub kind: String,
    /// When a suspension ends, in milliseconds. `None`: until staff lift it.
    pub expires_at: Option<f64>,
}

/// The machine-readable part of an error envelope.
#[derive(Clone, Debug, Default, PartialEq)]
struct ErrorDetails {
    code: Option<String>,
    field: Option<String>,
    /// `error.reason`: the finer cause under one code (409 `SEASON_CONFLICT`).
    reason: Option<String>,
    retry_after: Option<u64>,
    limit: Option<u64>,
    /// `error.resetAt`: when a daily allowance starts again (Unix ms).
    reset_at: Option<f64>,
    restriction: Option<Restriction>,
    /// The HTTP status of the refusal (set for answers of this module).
    status: Option<u16>,
}

impl ErrorDetails {
    fn is_empty(&self) -> bool {
        *self == ErrorDetails::default()
    }
}

fn restriction_from(value: &Value) -> Option<Restriction> {
    let kind = value.get("type").and_then(Value::as_str)?.to_string();
    Some(Restriction { kind, expires_at: value.get("expiresAt").and_then(Value::as_f64) })
}

/// Read `error.code`, `error.field`, `error.retryAfter`, `error.limit` and
/// `error.restriction`. Old endpoints put the HTTP status in `code`
/// ("400", "409"); that says nothing the status does not, so it counts as
/// no code. `retry_after_header` is the `Retry-After` header, which wins.
fn error_details(value: &Value, retry_after_header: Option<u64>) -> ErrorDetails {
    let mut details = ErrorDetails { retry_after: retry_after_header, ..ErrorDetails::default() };
    let Some(error) = value.get("error") else { return details };
    // Table errors arrive as an envelope inside `error.message`.
    let nested = error
        .get("message")
        .and_then(Value::as_str)
        .and_then(|message| serde_json::from_str::<Value>(message).ok())
        .filter(Value::is_object)
        .map(|inner| error_details(&inner, None))
        .unwrap_or_default();
    let number = |key: &str| {
        error.get(key).and_then(|value| value.as_u64().or_else(|| value.as_f64().map(|n| n.max(0.0).ceil() as u64)))
    };
    details.code = error
        .get("code")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|code| !code.is_empty() && !code.bytes().all(|byte| byte.is_ascii_digit()))
        .map(str::to_string)
        .or(nested.code);
    details.field = error.get("field").and_then(Value::as_str).map(str::to_string).or(nested.field);
    details.reason = error
        .get("reason")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|reason| !reason.is_empty())
        .map(str::to_string)
        .or(nested.reason);
    details.retry_after = details.retry_after.or_else(|| number("retryAfter")).or(nested.retry_after);
    details.limit = number("limit").or(nested.limit);
    details.reset_at = error.get("resetAt").and_then(Value::as_f64).filter(|at| *at > 0.0).or(nested.reset_at);
    details.restriction = error.get("restriction").and_then(restriction_from).or(nested.restriction);
    details
}

fn remember_details(message: &str, details: ErrorDetails) {
    ERROR_DETAILS.with(|kept| {
        let mut kept = kept.borrow_mut();
        // A newer answer with the same words replaces what the older one said.
        kept.retain(|(known, _)| known != message);
        if !details.is_empty() {
            kept.insert(0, (message.to_string(), details));
            kept.truncate(ERROR_DETAILS_KEPT);
        }
    });
}

fn details_of(error: &PokerError) -> Option<ErrorDetails> {
    let message = match error {
        PokerError::GameError(message) | PokerError::AuthenticationError(message) => message,
        _ => return None,
    };
    ERROR_DETAILS.with(|kept| {
        kept.borrow().iter().find(|(known, _)| known == message).map(|(_, details)| details.clone())
    })
}

// The four readers below work on an error returned by `get`, `post`, `put`,
// `delete` or `get_paged` of this module. The error value itself only holds
// the message, so they look up what the latest refusal with that exact
// message said; ask right after the call failed. They answer `None` for
// errors made anywhere else and for answers that carry no such member.

/// The server's `error.code`, e.g. `"FRIENDSHIP_CONFLICT"`. `None` for old
/// answers whose code is only the HTTP status, and for uncoded errors.
pub fn error_code(error: &PokerError) -> Option<String> {
    details_of(error)?.code
}

/// The server's `error.field`: the input the refusal is about.
pub fn error_field(error: &PokerError) -> Option<String> {
    details_of(error)?.field
}

/// The server's `error.reason`: the finer cause under one code, e.g.
/// `NAME_TAKEN`, `OVERLAP` or `STATE_CHANGED` on 409 `SEASON_CONFLICT`.
pub fn error_reason(error: &PokerError) -> Option<String> {
    details_of(error)?.reason
}

/// Seconds to wait before trying again: the `Retry-After` header, or
/// `error.retryAfter` when the header is absent.
pub fn retry_after_seconds(error: &PokerError) -> Option<u64> {
    details_of(error)?.retry_after
}

/// The server's `error.limit`, e.g. the longest note it stores.
pub fn error_limit(error: &PokerError) -> Option<u64> {
    details_of(error)?.limit
}

/// The server's `error.resetAt` in Unix milliseconds: when the allowance a
/// refusal is about starts again (`DAILY_DEPOSIT_LIMIT`).
pub fn error_reset_at(error: &PokerError) -> Option<f64> {
    details_of(error)?.reset_at
}

/// The HTTP status of a refusal, e.g. `404` for an answer without a code.
pub fn error_status(error: &PokerError) -> Option<u16> {
    details_of(error)?.status
}

/// The restriction a refused sign-in states (`403 ACCOUNT_RESTRICTED`).
pub fn error_restriction(error: &PokerError) -> Option<Restriction> {
    details_of(error)?.restriction
}

/// How an attempt to renew the token pair ended.
#[derive(Clone, PartialEq)]
enum RefreshOutcome {
    Renewed,
    /// The server refused: the session is over.
    Rejected,
    /// The server could not be asked.
    Unreachable(String),
}

/// Fired on the window when chips may have moved and the wallet should be
/// read again (see `auth_service::forget_wallet`).
pub const WALLET_EVENT: &str = "primo-wallet";

pub(crate) fn notify(event_name: &str) {
    if let (Some(window), Ok(event)) = (web_sys::window(), web_sys::Event::new(event_name)) {
        let _ = window.dispatch_event(&event);
    }
}

/// True after the most recent request could not reach the backend at all.
pub fn server_unreachable() -> bool {
    SERVER_UNREACHABLE.with(Cell::get)
}

fn set_unreachable(unreachable: bool) {
    let changed = SERVER_UNREACHABLE.with(|flag| flag.replace(unreachable) != unreachable);
    if changed {
        notify(NETWORK_EVENT);
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Tokens {
    pub access_token: String,
    pub refresh_token: String,
}

/// Read a session value from whichever store holds the session.
pub fn session_get<T: DeserializeOwned>(key: &str) -> Option<T> {
    SessionStorage::get::<T>(key)
        .ok()
        .or_else(|| LocalStorage::get::<T>(key).ok())
}

/// Write a session value to the store that already holds the session
/// (localStorage unless the session was started without "Remember me").
pub fn session_set<T: Serialize>(key: &str, value: &T) {
    let tab_only = SessionStorage::get::<String>(TOKEN_KEY).is_ok();
    if tab_only {
        let _ = SessionStorage::set(key, value);
    } else {
        let _ = LocalStorage::set(key, value);
    }
}

pub fn access_token() -> Option<String> {
    session_get::<String>(TOKEN_KEY)
}

/// Start a session. `remember` keeps it across browser restarts.
pub fn begin_session(tokens: &Tokens, remember: bool) {
    SIGNED_OUT_BY_USER.with(|flag| flag.set(false));
    SessionStorage::delete(RESTRICTION_KEY);
    for key in [TOKEN_KEY, REFRESH_TOKEN_KEY, USER_KEY] {
        SessionStorage::delete(key);
        LocalStorage::delete(key);
    }
    if remember {
        let _ = LocalStorage::set(TOKEN_KEY, &tokens.access_token);
        let _ = LocalStorage::set(REFRESH_TOKEN_KEY, &tokens.refresh_token);
    } else {
        let _ = SessionStorage::set(TOKEN_KEY, &tokens.access_token);
        let _ = SessionStorage::set(REFRESH_TOKEN_KEY, &tokens.refresh_token);
    }
}

/// Replace the token pair of the current session, keeping its store.
pub fn store_tokens(tokens: &Tokens) {
    session_set(TOKEN_KEY, &tokens.access_token);
    session_set(REFRESH_TOKEN_KEY, &tokens.refresh_token);
}

pub fn clear_session() {
    let had_session = access_token().is_some() || session_get::<Value>(USER_KEY).is_some();
    for key in [TOKEN_KEY, REFRESH_TOKEN_KEY, USER_KEY] {
        SessionStorage::delete(key);
        LocalStorage::delete(key);
    }
    if had_session {
        notify(SESSION_EVENT);
    }
}

/// End the session because the user asked to (as opposed to it expiring).
pub fn sign_out() {
    SIGNED_OUT_BY_USER.with(|flag| flag.set(true));
    SessionStorage::delete(NOTICE_KEY);
    clear_session();
}

/// True when the last session ended with an explicit sign-out.
pub fn signed_out_by_user() -> bool {
    SIGNED_OUT_BY_USER.with(Cell::get)
}

/// Tell listeners (the app shell) that the stored session changed.
pub fn session_changed() {
    notify(SESSION_EVENT);
}

/// The session is no longer valid: drop it and leave a note for the login page.
fn expire_session() {
    if access_token().is_some() {
        let _ = SessionStorage::set(NOTICE_KEY, SESSION_EXPIRED_NOTICE);
    }
    clear_session();
}

/// The refresh token was refused for a session that simply ran out, as seen
/// by something other than a REST request (the notification socket).
pub fn session_expired() {
    expire_session();
}

/// The notification socket said `SESSION_REVOKED`: the server ended this
/// session (signed out elsewhere, password reset, or a staff restriction;
/// the frame does not say which, and the next sign-in does).
pub fn session_revoked() {
    end_session_with(SESSION_REVOKED_NOTICE);
}

/// End the session for a reason other than its natural expiry.
fn end_session_with(notice: &str) {
    if access_token().is_none() {
        return;
    }
    let _ = SessionStorage::set(NOTICE_KEY, notice);
    clear_session();
}

/// A table socket was closed with code 4003. The reason tells a restricted
/// account ("Account restricted") from a session that was revoked, for
/// example from the security settings on another device ("Session expired").
pub fn socket_refused(reason: &str) {
    if reason.eq_ignore_ascii_case("session expired") {
        end_session_with(SESSION_REVOKED_NOTICE);
    } else {
        account_restricted();
    }
}

/// A table socket was closed with `RESTRICTED_CLOSE_CODE`: the signed-in
/// player has been suspended or banned. Signs out; the shell then shows the
/// login page with the reason.
pub fn account_restricted() {
    end_session_with(ACCOUNT_RESTRICTED_NOTICE);
}

/// The table socket's `account_restricted` frame arrived: the signed-in
/// player has been suspended or banned. `kind` is the frame's
/// `restriction.type` (`"ban"` or `"suspension"`), `expires_at` its
/// `restriction.expiresAt` in milliseconds (`None` when it has no end).
/// Signs out; the login page then states the restriction, when it ends and
/// links to the appeal form. Safe to call before the 4003 close is handled:
/// the later `socket_refused`/`account_restricted` finds no session and
/// leaves this in place.
pub fn account_restricted_with(kind: &str, expires_at: Option<f64>) {
    if access_token().is_none() {
        return;
    }
    let restriction = Restriction { kind: kind.to_string(), expires_at };
    let _ = SessionStorage::set(RESTRICTION_KEY, &restriction);
    end_session_with(ACCOUNT_RESTRICTED_NOTICE);
}

/// Take the restriction left by `account_restricted_with`, if any.
pub fn take_restriction() -> Option<Restriction> {
    let restriction = SessionStorage::get::<Restriction>(RESTRICTION_KEY).ok();
    SessionStorage::delete(RESTRICTION_KEY);
    restriction
}

impl Restriction {
    /// "banned", "suspended" or, for a type this client does not know,
    /// "restricted".
    pub fn verb(&self) -> &'static str {
        match self.kind.to_ascii_lowercase().as_str() {
            "ban" | "banned" => "banned",
            "suspension" | "suspended" => "suspended",
            _ => "restricted",
        }
    }
}

/// Expiry (`exp`, in milliseconds) of a JWT, read without verifying it.
pub(crate) fn jwt_expiry_ms(token: &str) -> Option<f64> {
    let payload = token.split('.').nth(1)?;
    let mut bytes = Vec::with_capacity(payload.len());
    let (mut buffer, mut bits) = (0u32, 0u8);
    for character in payload.bytes() {
        let value = match character {
            b'A'..=b'Z' => character - b'A',
            b'a'..=b'z' => character - b'a' + 26,
            b'0'..=b'9' => character - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            b'=' => continue,
            _ => return None,
        };
        buffer = (buffer << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            bytes.push((buffer >> bits) as u8);
            buffer &= (1 << bits) - 1;
        }
    }
    let claims: Value = serde_json::from_slice(&bytes).ok()?;
    Some(claims.get("exp")?.as_f64()? * 1000.0)
}

/// Whether a refused token refresh means the server ended a session that
/// should still be alive (staff restriction), rather than one that ran out.
/// The server answers `401 Session expired` when the session row is gone;
/// a refresh token past its own lifetime fails differently, and is also
/// ruled out here by its expiry.
fn refresh_refusal_is_revocation(status: u16, message: Option<&str>, refresh_token: &str, now_ms: f64) -> bool {
    status == 401
        && message.is_some_and(|message| message.eq_ignore_ascii_case("Session expired"))
        && jwt_expiry_ms(refresh_token).is_none_or(|expiry| expiry > now_ms + 5_000.0)
}

/// Leave a one-shot note for the login page (see `take_notice`).
pub fn leave_notice(text: &str) {
    let _ = SessionStorage::set(NOTICE_KEY, text);
}

/// Take the one-shot login notice, if any.
pub fn take_notice() -> Option<String> {
    let notice = SessionStorage::get::<String>(NOTICE_KEY).ok();
    SessionStorage::delete(NOTICE_KEY);
    notice
}

#[derive(Clone, Copy, PartialEq)]
pub enum Auth {
    None,
    Bearer,
}

pub async fn get<T: DeserializeOwned>(path: &str, auth: Auth) -> Result<T, PokerError> {
    request::<(), T>("GET", path, None, auth).await
}

pub async fn post<B: Serialize, T: DeserializeOwned>(
    path: &str,
    body: &B,
    auth: Auth,
) -> Result<T, PokerError> {
    request("POST", path, Some(body), auth).await
}

pub async fn put<B: Serialize, T: DeserializeOwned>(
    path: &str,
    body: &B,
    auth: Auth,
) -> Result<T, PokerError> {
    request("PUT", path, Some(body), auth).await
}

/// `DELETE` without a body. A `204 No Content` answer deserialises into
/// `()` or `serde_json::Value`.
pub async fn delete<T: DeserializeOwned>(path: &str, auth: Auth) -> Result<T, PokerError> {
    request::<(), T>("DELETE", path, None, auth).await
}

async fn request<B: Serialize, T: DeserializeOwned>(
    method: &str,
    path: &str,
    body: Option<&B>,
    auth: Auth,
) -> Result<T, PokerError> {
    let value = request_envelope(method, path, body, auth).await?;
    let data = value.get("data").cloned().unwrap_or(value);
    serde_json::from_value(data).map_err(PokerError::SerializationError)
}

/// `GET` a list whose envelope carries `pagination` next to `data`
/// (`{limit, offset, hasMore, nextOffset}`). The second value is that
/// member, or `None` when the endpoint sent none.
pub async fn get_paged<T: DeserializeOwned>(path: &str, auth: Auth) -> Result<(T, Option<Value>), PokerError> {
    let value = request_envelope::<()>("GET", path, None, auth).await?;
    let pagination = value.get("pagination").filter(|value| value.is_object()).cloned();
    let data = value.get("data").cloned().unwrap_or(value);
    let data = serde_json::from_value(data).map_err(PokerError::SerializationError)?;
    Ok((data, pagination))
}

/// Send a request and return the whole answer (the envelope) on success.
async fn request_envelope<B: Serialize>(
    method: &str,
    path: &str,
    body: Option<&B>,
    auth: Auth,
) -> Result<Value, PokerError> {
    request_envelope_as(method, path, body, auth, None).await
}

/// `POST` with exactly the access token given, sent ONCE: the token is
/// not renewed and the request is not sent a second time after a 401
/// (which is then a plain refusal; the session is left alone). For a
/// request that must stay bound to the session that started it, whatever
/// another tab does to the remembered sign-in meanwhile.
pub async fn post_bound<B: Serialize, T: DeserializeOwned>(path: &str, body: &B, token: &str) -> Result<T, PokerError> {
    let value = request_envelope_as("POST", path, Some(body), Auth::Bearer, Some(token)).await?;
    let data = value.get("data").cloned().unwrap_or(value);
    serde_json::from_value(data).map_err(PokerError::SerializationError)
}

async fn request_envelope_as<B: Serialize>(
    method: &str,
    path: &str,
    body: Option<&B>,
    auth: Auth,
    bound: Option<&str>,
) -> Result<Value, PokerError> {
    if auth == Auth::Bearer && bound.is_none() && access_token().is_none() {
        expire_session();
        return Err(PokerError::AuthenticationError("Please sign in again".to_string()));
    }

    let token_used = access_token();
    let mut response = send(method, path, body, auth, bound).await?;

    if response.status() == 401 && auth == Auth::Bearer && bound.is_none() {
        // Another request may have renewed the tokens while this one was in
        // flight; only ask for new ones if the rejected token is still current.
        let renewal = if access_token() == token_used {
            refresh_tokens().await
        } else {
            Ok(())
        };
        match renewal {
            Ok(()) => response = send(method, path, body, auth, None).await?,
            // The server could not be asked; the session may still be fine.
            Err(PokerError::NetworkError(message)) => {
                return Err(PokerError::NetworkError(message))
            }
            Err(_) => {}
        }
        if response.status() == 401 {
            expire_session();
        }
    }

    let status = response.status();
    // Readable only when the server exposes the header to web pages.
    let retry_after = response
        .headers()
        .get("Retry-After")
        .and_then(|seconds| seconds.trim().parse::<u32>().ok());
    let text = response
        .text()
        .await
        .map_err(|e| PokerError::NetworkError(e.to_string()))?;
    let value: Value = serde_json::from_str(&text).unwrap_or(Value::Null);

    let succeeded = (200..300).contains(&status)
        && value.get("success").and_then(Value::as_bool).unwrap_or(true);
    if !succeeded {
        let stated = error_message(&value);
        // A 429 is normally a cooldown. The daily cap on new support cases
        // is a 429 too, but waiting a moment does not help there, so its
        // own message is kept.
        let daily = stated.as_deref().is_some_and(is_daily_limit)
            || value.pointer("/error/code").and_then(Value::as_str) == Some("DAILY_CASE_LIMIT");
        let message = if status == 429 && !daily {
            rate_limit_message(retry_after)
        } else {
            error_message(&value)
                .unwrap_or_else(|| format!("Request failed with status {}", status))
        };
        let mut details = error_details(&value, retry_after.map(u64::from));
        details.status = Some(status);
        remember_details(&message, details);
        return Err(if status == 401 {
            PokerError::AuthenticationError(message)
        } else {
            PokerError::GameError(message)
        });
    }

    LAST_SUCCESS.with(|last| last.set((status, retry_after)));
    Ok(value)
}

thread_local! {
    /// Status and `Retry-After` of the answer `request_envelope` returned
    /// last; read by `get_with_status` before anything else can run.
    static LAST_SUCCESS: Cell<(u16, Option<u32>)> = const { Cell::new((0, None)) };
}

/// A successful answer with what its status line and headers said.
#[derive(Debug, Clone, PartialEq)]
pub struct Answer {
    /// `200`, or `202` for "accepted, ask again".
    pub status: u16,
    /// The `Retry-After` header in seconds, when the server sent one.
    pub retry_after: Option<u32>,
    /// The envelope's `data`.
    pub data: Value,
}

/// `GET` for endpoints whose success has more than one status (a `202`
/// that says "preparing, repeat the request after `Retry-After`").
pub async fn get_with_status(path: &str, auth: Auth) -> Result<Answer, PokerError> {
    let value = request_envelope::<()>("GET", path, None, auth).await?;
    let (status, retry_after) = LAST_SUCCESS.with(Cell::get);
    let data = value.get("data").cloned().unwrap_or(value);
    Ok(Answer { status, retry_after, data })
}

async fn send<B: Serialize>(
    method: &str,
    path: &str,
    body: Option<&B>,
    auth: Auth,
    bound: Option<&str>,
) -> Result<Response, PokerError> {
    let url = format!("{}{}", config::api_base(), path);
    let mut builder: RequestBuilder = match method {
        "POST" => Request::post(&url),
        "PUT" => Request::put(&url),
        "DELETE" => Request::delete(&url),
        _ => Request::get(&url),
    };
    if auth == Auth::Bearer {
        let token = bound
            .map(str::to_string)
            .or_else(access_token)
            .ok_or_else(|| PokerError::AuthenticationError("Please sign in again".to_string()))?;
        builder = builder.header("Authorization", &format!("Bearer {}", token));
    }
    let request = match body {
        Some(body) => builder
            .json(body)
            .map_err(|e| PokerError::NetworkError(e.to_string()))?,
        None if method == "POST" || method == "PUT" => builder
            .json(&serde_json::json!({}))
            .map_err(|e| PokerError::NetworkError(e.to_string()))?,
        None => builder
            .build()
            .map_err(|e| PokerError::NetworkError(e.to_string()))?,
    };

    // A browser reports a request refused by the server's cross-origin rules
    // exactly like a dead connection. Tell the two apart with the health
    // endpoint, so one refused endpoint is not announced as "server down".
    let endpoint = path.split('?').next().unwrap_or(path).to_string();
    let now = js_sys::Date::now();
    let refused_at = REFUSED_ENDPOINTS.with(|map| map.borrow().get(&endpoint).copied());
    // Only reads are held back: they are what pages repeat by themselves.
    // A write is something the player asked for just now (often a retry of
    // the same request with the same idempotency key) and is always sent.
    if method == "GET" && refused_at.is_some_and(|at| now - at < REFUSED_RETRY_MS) {
        return Err(PokerError::GameError(BROWSER_REFUSED_MESSAGE.to_string()));
    }
    match request.send().await {
        Ok(response) => {
            REFUSED_ENDPOINTS.with(|map| map.borrow_mut().remove(&endpoint));
            set_unreachable(false);
            Ok(response)
        }
        Err(error) => {
            let server_answers = Request::get(&format!("{}/api/health", config::api_base()))
                .send()
                .await
                .is_ok();
            if server_answers {
                REFUSED_ENDPOINTS.with(|map| map.borrow_mut().insert(endpoint, now));
                set_unreachable(false);
                Err(PokerError::GameError(BROWSER_REFUSED_MESSAGE.to_string()))
            } else {
                set_unreachable(true);
                Err(PokerError::NetworkError(format!(
                    "Could not reach the poker server ({})",
                    error
                )))
            }
        }
    }
}

/// Send a request and keep the "server unreachable" flag up to date.
async fn deliver(request: Request) -> Result<Response, PokerError> {
    match request.send().await {
        Ok(response) => {
            set_unreachable(false);
            Ok(response)
        }
        Err(error) => {
            set_unreachable(true);
            Err(PokerError::NetworkError(format!(
                "Could not reach the poker server ({})",
                error
            )))
        }
    }
}

/// Exchange the stored refresh token for a new token pair. Requests that
/// fail at the same moment share one exchange, so a single-use refresh token
/// is never spent twice.
pub async fn refresh_tokens() -> Result<(), PokerError> {
    let shared = REFRESH_IN_FLIGHT.with(|slot| {
        slot.borrow_mut()
            .get_or_insert_with(|| {
                async {
                    let outcome = exchange_refresh_token().await;
                    REFRESH_IN_FLIGHT.with(|slot| slot.borrow_mut().take());
                    outcome
                }
                .boxed_local()
                .shared()
            })
            .clone()
    });
    match shared.await {
        RefreshOutcome::Renewed => Ok(()),
        RefreshOutcome::Rejected => {
            Err(PokerError::AuthenticationError("Session expired".to_string()))
        }
        RefreshOutcome::Unreachable(message) => Err(PokerError::NetworkError(message)),
    }
}

async fn exchange_refresh_token() -> RefreshOutcome {
    let Some(refresh_token) = session_get::<String>(REFRESH_TOKEN_KEY) else {
        return RefreshOutcome::Rejected;
    };
    let url = format!("{}/api/auth/refresh", config::api_base());
    let request = match Request::post(&url).json(&serde_json::json!({ "refreshToken": refresh_token })) {
        Ok(request) => request,
        Err(error) => return RefreshOutcome::Unreachable(error.to_string()),
    };
    let response = match deliver(request).await {
        Ok(response) => response,
        Err(error) => return RefreshOutcome::Unreachable(error.to_string()),
    };
    if !response.ok() {
        let status = response.status();
        let body = response.json::<Value>().await.unwrap_or(Value::Null);
        let message = error_message(&body);
        if refresh_refusal_is_revocation(status, message.as_deref(), &refresh_token, js_sys::Date::now()) {
            end_session_with(SESSION_REVOKED_NOTICE);
        }
        return RefreshOutcome::Rejected;
    }
    let tokens = response
        .json::<Value>()
        .await
        .ok()
        .and_then(|value| value.get("data").cloned())
        .and_then(|data| serde_json::from_value::<Tokens>(data).ok());
    match tokens {
        Some(tokens) => {
            store_tokens(&tokens);
            RefreshOutcome::Renewed
        }
        None => RefreshOutcome::Rejected,
    }
}

/// Pull a human-readable message out of an error envelope. Table errors are
/// relayed from the Durable Object as a JSON string inside `error.message`,
/// so unwrap one level of nesting when present.
/// What to tell a player after a `429 Too Many Requests`.
pub fn rate_limit_message(retry_after_seconds: Option<u32>) -> String {
    match retry_after_seconds {
        Some(1) => "Too many requests. Try again in 1 second.".to_string(),
        Some(seconds) if seconds < 120 => {
            format!("Too many requests. Try again in {} seconds.", seconds)
        }
        Some(seconds) => format!(
            "Too many requests. Try again in about {} minutes.",
            seconds.div_ceil(60)
        ),
        None => "Too many requests. Wait a moment and try again.".to_string(),
    }
}

/// A 429 that is a daily allowance rather than a short cooldown.
fn is_daily_limit(message: &str) -> bool {
    message.to_ascii_lowercase().contains("daily")
}

/// Whether an error is the rate-limit message above.
pub fn is_rate_limited(error: &PokerError) -> bool {
    matches!(error, PokerError::GameError(message) if message.starts_with("Too many requests"))
}

/// Per-field validation messages (`error.fields`), e.g. from the profile
/// service: `{"displayName": ["..."], "countryCode": ["..."]}`.
fn field_errors(error: &Value) -> Option<String> {
    let fields = error.get("fields")?.as_object()?;
    let parts: Vec<String> = fields
        .iter()
        .filter_map(|(field, messages)| {
            let first = match messages {
                Value::Array(list) => list.iter().find_map(Value::as_str)?,
                Value::String(text) => text.as_str(),
                _ => return None,
            };
            Some(format!("{}: {}", field, first))
        })
        .collect();
    (!parts.is_empty()).then(|| parts.join("; "))
}

fn error_message(value: &Value) -> Option<String> {
    let error = value.get("error")?;
    let message = match error {
        Value::String(s) => s.clone(),
        other => {
            let message = other.get("message")?.as_str()?.to_string();
            match field_errors(other) {
                Some(details) => format!("{} ({})", message, details),
                None => message,
            }
        }
    };
    if let Ok(inner) = serde_json::from_str::<Value>(&message) {
        if let Some(nested) = error_message(&inner) {
            return Some(nested);
        }
        if let Some(details) = inner.get("details").and_then(Value::as_str) {
            return Some(details.to_string());
        }
    }
    Some(message)
}

#[cfg(test)]
mod tests {
    use super::error_message;
    use serde_json::json;

    #[test]
    fn reads_plain_envelope_message() {
        let value = json!({"success": false, "error": {"code": "409", "message": "Username already exists"}});
        assert_eq!(error_message(&value).as_deref(), Some("Username already exists"));
    }

    #[test]
    fn appends_field_errors() {
        let value = json!({"success": false, "error": {"code": "INVALID_PROFILE", "message": "Invalid profile data",
            "fields": {"countryCode": ["Country code must be a valid ISO 3166-1 alpha-2 code"]}}});
        assert_eq!(
            error_message(&value).as_deref(),
            Some("Invalid profile data (countryCode: Country code must be a valid ISO 3166-1 alpha-2 code)")
        );
    }

    #[test]
    fn rate_limit_wording() {
        use super::{is_rate_limited, rate_limit_message};
        assert_eq!(rate_limit_message(Some(1)), "Too many requests. Try again in 1 second.");
        assert_eq!(rate_limit_message(Some(42)), "Too many requests. Try again in 42 seconds.");
        assert_eq!(rate_limit_message(Some(600)), "Too many requests. Try again in about 10 minutes.");
        assert!(is_rate_limited(&crate::types::PokerError::GameError(rate_limit_message(None))));
    }

    #[test]
    fn tells_a_revoked_session_from_an_expired_one() {
        use super::{jwt_expiry_ms, refresh_refusal_is_revocation};
        // {"userId":"u","sessionId":"s","tokenType":"refresh","exp":2000000000}
        let token = "eyJhbGciOiJIUzI1NiJ9.eyJ1c2VySWQiOiJ1Iiwic2Vzc2lvbklkIjoicyIsInRva2VuVHlwZSI6InJlZnJlc2giLCJleHAiOjIwMDAwMDAwMDB9.sig";
        assert_eq!(jwt_expiry_ms(token), Some(2_000_000_000_000.0));
        assert_eq!(jwt_expiry_ms("not a token"), None);
        let before = 1_900_000_000_000.0;
        let after = 2_000_000_001_000.0;
        assert!(refresh_refusal_is_revocation(401, Some("Session expired"), token, before));
        // The refresh token itself ran out: an ordinary expiry.
        assert!(!refresh_refusal_is_revocation(401, Some("Session expired"), token, after));
        assert!(!refresh_refusal_is_revocation(401, Some("\"exp\" claim timestamp check failed"), token, before));
        assert!(!refresh_refusal_is_revocation(500, Some("Session expired"), token, before));
        assert!(!refresh_refusal_is_revocation(401, None, token, before));
    }

    #[test]
    fn daily_limits_are_not_cooldowns() {
        assert!(super::is_daily_limit("Daily case limit reached"));
        assert!(!super::is_daily_limit("Too many sign-in attempts"));
    }

    #[test]
    fn reads_the_machine_readable_members() {
        use super::{error_details, Restriction};
        let coded = json!({"success": false, "error": {"code": "NOTE_TOO_LONG", "message": "Note too long", "field": "note", "limit": 500}});
        let details = error_details(&coded, None);
        assert_eq!(details.code.as_deref(), Some("NOTE_TOO_LONG"));
        assert_eq!(details.field.as_deref(), Some("note"));
        assert_eq!(details.limit, Some(500));
        assert_eq!(details.retry_after, None);
        // The HTTP status repeated as a code is no code.
        let old = json!({"success": false, "error": {"code": "409", "message": "Username already exists"}});
        assert!(error_details(&old, None).is_empty());
        assert!(error_details(&json!({"error": "Nope"}), None).is_empty());
        assert!(error_details(&json!(null), None).is_empty());
        // The header wins over the body; the body is used without it.
        let limited = json!({"error": {"code": "DAILY_CASE_LIMIT", "message": "Daily case limit reached", "retryAfter": 3600}});
        assert_eq!(error_details(&limited, None).retry_after, Some(3600));
        assert_eq!(error_details(&limited, Some(12)).retry_after, Some(12));
        let restricted = json!({"error": {"code": "ACCOUNT_RESTRICTED", "message": "Account restricted",
            "restriction": {"type": "suspension", "expiresAt": 1_900_000_000_000u64}, "appealPath": "/api/account/appeal"}});
        assert_eq!(
            error_details(&restricted, None).restriction,
            Some(Restriction { kind: "suspension".into(), expires_at: Some(1_900_000_000_000.0) })
        );
        let banned = json!({"error": {"code": "ACCOUNT_RESTRICTED", "message": "Account restricted", "restriction": {"type": "ban", "expiresAt": null}}});
        let ban = error_details(&banned, None).restriction.unwrap();
        assert_eq!((ban.verb(), ban.expires_at), ("banned", None));
        // A table error relayed inside the message keeps its code.
        let inner = json!({"success": false, "error": {"code": "TABLE_FULL", "message": "Table is full", "retryAfter": 10}}).to_string();
        let relayed = error_details(&json!({"error": {"code": "400", "message": inner}}), None);
        assert_eq!((relayed.code.as_deref(), relayed.retry_after), (Some("TABLE_FULL"), Some(10)));
    }

    #[test]
    fn reads_the_reason_under_a_code() {
        use super::{error_code, error_details, error_reason, remember_details};
        use crate::types::PokerError;
        let answer = json!({"success": false, "error": {"code": "SEASON_CONFLICT", "message": "Season dates overlap", "reason": "OVERLAP"}});
        let details = error_details(&answer, None);
        assert_eq!(details.reason.as_deref(), Some("OVERLAP"));
        remember_details("Season dates overlap", details);
        let error = PokerError::GameError("Season dates overlap".into());
        assert_eq!(error_code(&error).as_deref(), Some("SEASON_CONFLICT"));
        assert_eq!(error_reason(&error).as_deref(), Some("OVERLAP"));
        // Absent, empty or not text: none.
        assert_eq!(error_details(&json!({"error": {"code": "SEASON_CONFLICT", "message": "x"}}), None).reason, None);
        assert_eq!(error_details(&json!({"error": {"code": "SEASON_CONFLICT", "reason": " "}}), None).reason, None);
        assert_eq!(error_details(&json!({"error": {"code": "SEASON_CONFLICT", "reason": 7}}), None).reason, None);
        assert_eq!(error_reason(&PokerError::GameError("Something else entirely".into())), None);
    }

    #[test]
    fn finds_details_again_by_the_error_it_returned() {
        use super::{error_code, error_details, error_field, error_limit, remember_details, retry_after_seconds};
        use crate::types::PokerError;
        let answer = json!({"error": {"code": "PASSWORD_POLICY", "message": "Password must be at least 8 characters", "field": "password"}});
        remember_details("Password must be at least 8 characters", error_details(&answer, Some(7)));
        let error = PokerError::GameError("Password must be at least 8 characters".into());
        assert_eq!(error_code(&error).as_deref(), Some("PASSWORD_POLICY"));
        assert_eq!(error_field(&error).as_deref(), Some("password"));
        assert_eq!(retry_after_seconds(&error), Some(7));
        assert_eq!(error_limit(&error), None);
        // Unknown messages, and other kinds of error, have nothing.
        assert_eq!(error_code(&PokerError::GameError("Something else".into())), None);
        assert_eq!(error_code(&PokerError::NetworkError("Password must be at least 8 characters".into())), None);
        // The same words from an uncoded answer forget the older code.
        remember_details("Password must be at least 8 characters", error_details(&json!({"error": {"code": "400", "message": "x"}}), None));
        assert_eq!(error_code(&error), None);
    }

    #[test]
    fn reads_string_error() {
        assert_eq!(error_message(&json!({"error": "Nope"})).as_deref(), Some("Nope"));
    }

    #[test]
    fn unwraps_nested_table_error() {
        let inner = json!({"success": false, "error": "Player already at table"}).to_string();
        let value = json!({"success": false, "error": {"code": "400", "message": inner}});
        assert_eq!(error_message(&value).as_deref(), Some("Player already at table"));
        let inner = json!({"details": "Seat taken"}).to_string();
        let value = json!({"error": {"message": inner}});
        assert_eq!(error_message(&value).as_deref(), Some("Seat taken"));
    }

    #[test]
    fn missing_error_gives_none() {
        assert_eq!(error_message(&json!({"success": true})), None);
    }
}
