// Safe reconciliation of interrupted cash-table joins and leaves.
//
// `POST /api/tables/{id}/join` takes no idempotency key, so a buy-in whose
// answer was lost cannot be repeated safely: the only safe route is to READ
// what the server holds. This module is the one place that posts a cash
// join or leave. It
//
// * claims the table with a small record BEFORE the request goes out (one
//   record per account and table; no secrets). A record that cannot be
//   written means nothing is sent. While a record exists nothing else is
//   sent for that table: no buy-in, no second leave;
// * serializes "may I?" + claim across the tabs of one browser (Web Locks;
//   a re-read after the write where the browser has none);
// * binds the request to the session that started it (player and token);
// * sorts the answer into definite (seated / refused) and not definite
//   (lost answer, 5xx without a code, an uncoded 409);
// * settles a not-definite one from reads tied to THIS table: the roster,
//   the live seat where the server keeps one, and the wallet's buy-in /
//   cash-out rows for the table. The wallet's held total is account-wide:
//   it can veto, never confirm;
// * believes "the request did nothing" only when the request is known to
//   have ended and two consecutive reads agree;
// * never sends a second join or leave by itself.
use std::cell::RefCell;
use std::collections::HashMap;

use gloo_storage::{LocalStorage, Storage};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::services::api::{self, Auth};
use crate::services::matchmaking_service::{self, MatchErrorKind, SeatState};
use crate::services::{auth_service, status_service, table_service};
use crate::types::PokerError;

/// Fired on `window` whenever an unresolved record changes (also when
/// another tab of this browser changed it).
pub const CHANGED_EVENT: &str = "primo-seat-unresolved";

/// The first layout: one book for whichever account wrote last. Read once
/// and moved to the per-account keys; never written again.
const V1_KEY: &str = "primo_seat_unresolved_v1";
/// One key per account and table: `<prefix><player id>:<table id>`.
const KEY_PREFIX: &str = "primo_seat_unresolved_v2:";
/// Waits before the automatic re-reads that follow the first read.
pub const REREAD_DELAYS_MS: [u32; 4] = [1_500, 2_000, 2_000, 4_000];
/// A request that ended without an answer may still be worked on by the
/// server for this long: "it did nothing" is not believed earlier.
pub const SETTLE_MS: f64 = 3_000.0;
/// A record whose request nobody saw end, in a browser without Web Locks
/// (no way to tell whether its page is still sending): treated as ended
/// only this long after it was started.
pub const NO_LOCK_WAIT_MS: f64 = 60_000.0;
/// The lock of a request in flight is taken a moment after the record is
/// written: a missing lock says "its page is gone" only after this long.
const LOCK_GRACE_MS: f64 = 2_000.0;

// ---------------------------------------------------------------------------
// The record
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// A buy-in (join, rebuy, sit back down with chips).
    Join,
    /// A leave or stand-up that returns the stack to the wallet.
    Leave,
}

/// What the previous read leaned to, kept so that two CONSECUTIVE reads
/// must agree before a request is taken to have done nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Lean {
    Absent,
    Seated,
}

/// One join or leave without a definite answer yet. Nothing secret.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Pending {
    pub table_id: String,
    pub kind: Kind,
    /// The buy-in the player confirmed (0 for a leave).
    pub amount: i64,
    /// Unix ms on this browser's clock.
    pub started_at: f64,
    /// A client-made id of this one player action. Every update and clear
    /// names it, so a read that belongs to one attempt never touches
    /// another. (The server does not know it.)
    pub attempt_id: String,
    /// Chips held for seats and entries before the request, when known.
    pub held_before: Option<i64>,
    /// The request ended in its page without a definite answer.
    #[serde(default)]
    pub ended: bool,
    /// When that was seen (Unix ms, this browser's clock).
    #[serde(default)]
    pub ended_at: Option<f64>,
    /// What the read before this one leaned to (see `Lean`).
    #[serde(default)]
    pub streak: Option<Lean>,
    /// When the read that set `streak` was started.
    #[serde(default)]
    pub streak_at: Option<f64>,
    /// Ids of this table's buy-in and cash-out rows in the wallet's
    /// history BEFORE the request (`None`: not read). A row that is not
    /// among them was made since.
    #[serde(default)]
    pub seen: Option<Vec<String>>,
    /// The account the record belongs to.
    #[serde(default)]
    pub player: String,
}

/// The v1 book (read for migration only).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct Book {
    player: String,
    entries: Vec<Pending>,
}

fn now() -> f64 {
    js_sys::Date::now()
}

fn player_id() -> Option<String> {
    auth_service::stored_user().map(|user| user.id.to_string())
}

fn key_for(player: &str, table_id: &str) -> String {
    format!("{}{}:{}", KEY_PREFIX, player, table_id)
}

/// `(player, table)` of one of our keys.
fn parse_key(key: &str) -> Option<(&str, &str)> {
    key.strip_prefix(KEY_PREFIX)?.split_once(':')
}

/// Where the entries of a v1 book go: under the account that wrote them
/// (which may not be the one signed in now), one key per table.
fn migration_of(book: Book) -> Vec<(String, Pending)> {
    let player = book.player;
    book.entries
        .into_iter()
        .map(|mut entry| {
            entry.player = player.clone();
            (key_for(&player, &entry.table_id), entry)
        })
        .collect()
}

/// Move a v1 book to the per-account keys. The v1 key is removed only
/// when every entry was written (an entry already there is kept as it is).
fn migrate_v1() {
    let Ok(book) = LocalStorage::get::<Book>(V1_KEY) else { return };
    let mut complete = true;
    for (key, entry) in migration_of(book) {
        if LocalStorage::get::<Pending>(&key).is_err() && LocalStorage::set(&key, &entry).is_err() {
            complete = false;
        }
    }
    if complete {
        LocalStorage::delete(V1_KEY);
    }
}

thread_local! {
    static RELAY: RefCell<Option<gloo_events::EventListener>> = const { RefCell::new(None) };
    /// This page's requests in flight, by attempt id, each with its lock
    /// once the browser has granted it.
    static FLIGHTS: RefCell<HashMap<String, Option<locks::Guard>>> = RefCell::new(HashMap::new());
}

/// Another tab's change of a record arrives as a `storage` event; pass it
/// on as `CHANGED_EVENT` when it is one of the current account's keys.
/// Installed once.
fn relay_other_tabs() {
    RELAY.with(|relay| {
        if relay.borrow().is_some() {
            return;
        }
        let Some(window) = web_sys::window() else { return };
        *relay.borrow_mut() = Some(gloo_events::EventListener::new(&window, "storage", |event| {
            let key = js_sys::Reflect::get(event, &"key".into()).ok().and_then(|key| key.as_string());
            let ours = match (key.as_deref().and_then(parse_key), player_id()) {
                (Some((player, _)), Some(me)) => player == me,
                _ => key.as_deref() == Some(V1_KEY),
            };
            if ours {
                api::notify(CHANGED_EVENT);
            }
        }));
    });
}

/// The freshest stored record of `player` at `table_id`.
fn stored(player: &str, table_id: &str) -> Option<Pending> {
    relay_other_tabs();
    migrate_v1();
    LocalStorage::get::<Pending>(&key_for(player, table_id)).ok()
}

/// The unresolved join or leave of this account at `table_id`, if any.
pub fn unresolved(table_id: &str) -> Option<Pending> {
    stored(&player_id()?, table_id)
}

/// Every unresolved join or leave of this account (for the lobby's lists),
/// oldest first.
pub fn all_unresolved() -> Vec<Pending> {
    relay_other_tabs();
    migrate_v1();
    let Some(me) = player_id() else { return Vec::new() };
    let storage = LocalStorage::raw();
    let mut entries: Vec<Pending> = (0..storage.length().unwrap_or(0))
        .filter_map(|index| storage.key(index).ok().flatten())
        .filter(|key| parse_key(key).is_some_and(|(player, _)| player == me))
        .filter_map(|key| LocalStorage::get::<Pending>(&key).ok())
        .collect();
    entries.sort_by(|a, b| a.started_at.total_cmp(&b.started_at));
    entries
}

/// Kept for callers of the first layout. Records are per account now and
/// are kept across a sign-out or a change of account (the other account's
/// unresolved buy-in still blocks when it signs in again), so there is
/// nothing to drop; other pages are told to look again.
pub fn account_changed() {
    api::notify(CHANGED_EVENT);
}

/// Write one record and make sure it is really there.
fn write(entry: &Pending) -> Result<(), ()> {
    let key = key_for(&entry.player, &entry.table_id);
    LocalStorage::set(&key, entry).map_err(|_| ())?;
    match LocalStorage::get::<Pending>(&key) {
        Ok(kept) if kept.attempt_id == entry.attempt_id => {
            api::notify(CHANGED_EVENT);
            Ok(())
        }
        _ => Err(()),
    }
}

/// What a compare-and-update does to the stored record: nothing unless it
/// is exactly the attempt named (pure).
fn updated(current: Option<Pending>, attempt_id: &str, change: impl FnOnce(&mut Pending)) -> Option<Pending> {
    let mut entry = current.filter(|entry| entry.attempt_id == attempt_id)?;
    change(&mut entry);
    Some(entry)
}

/// Change exactly the record of `attempt_id` (read fresh, never a copy
/// held from before). False when that record is not there any more or
/// could not be written.
fn update(player: &str, table_id: &str, attempt_id: &str, change: impl FnOnce(&mut Pending)) -> bool {
    match updated(stored(player, table_id), attempt_id, change) {
        Some(entry) => write(&entry).is_ok(),
        None => false,
    }
}

/// Remove exactly the record of `attempt_id`; any other record stays.
fn clear(player: &str, table_id: &str, attempt_id: &str) {
    if stored(player, table_id).is_some_and(|entry| entry.attempt_id == attempt_id) {
        LocalStorage::delete(key_for(player, table_id));
        api::notify(CHANGED_EVENT);
    }
    flight_end(attempt_id);
}

fn mark_ended(player: &str, table_id: &str, attempt_id: &str) {
    update(player, table_id, attempt_id, |entry| {
        if !entry.ended {
            entry.ended = true;
            entry.ended_at = Some(now());
            entry.streak = None;
            entry.streak_at = None;
        }
    });
    flight_end(attempt_id);
}

fn attempt_id() -> String {
    format!("{:x}-{:08x}", now() as u64, (js_sys::Math::random() * 4_294_967_295.0) as u32)
}

fn flight_lock(attempt_id: &str) -> String {
    format!("primo-seat-attempt:{}", attempt_id)
}

/// Take the attempt's lock for as long as its request is in flight in
/// this page: other pages read it as "still being sent", and the browser
/// frees it when this page goes away. The attempt counts as in flight here
/// from the first line on, lock or no lock.
async fn flight_hold(attempt_id: &str) {
    FLIGHTS.with(|flights| {
        flights.borrow_mut().entry(attempt_id.to_string()).or_insert(None);
    });
    let guard = locks::acquire(&flight_lock(attempt_id)).await;
    FLIGHTS.with(|flights| {
        // (Dropped again at once when the request ended meanwhile.)
        if let Some(slot) = flights.borrow_mut().get_mut(attempt_id) {
            *slot = guard;
        }
    });
}

fn flight_end(attempt_id: &str) {
    FLIGHTS.with(|flights| flights.borrow_mut().remove(attempt_id));
}

/// Why a claim was not made.
#[derive(Debug, Clone, PartialEq)]
pub enum NoClaim {
    /// A join or leave at this table has no definite result yet: nothing
    /// is sent; offer the read-only check.
    Taken(Pending),
    /// The record could not be written (storage full or switched off):
    /// without it a lost answer could not be recovered, so nothing is sent.
    NotRecorded,
    /// Nobody is signed in.
    SignedOut,
}

/// Said when the record of a request cannot be kept.
pub const NOT_RECORDED_TEXT: &str = "This browser could not save the note that protects you from being charged twice (its storage is full or switched off), so the request was not sent. Nothing was taken. Free some space or allow storage for this site, then try again.";

fn claim(player: &str, table_id: &str, kind: Kind, amount: i64) -> Result<Pending, NoClaim> {
    if let Some(existing) = stored(player, table_id) {
        return Err(NoClaim::Taken(existing));
    }
    let entry = Pending {
        table_id: table_id.to_string(),
        kind,
        amount,
        started_at: now(),
        attempt_id: attempt_id(),
        held_before: auth_service::stored_user().filter(|user| user.wallet_known).map(|user| (user.balance - user.chips).max(0)),
        ended: false,
        ended_at: None,
        streak: None,
        streak_at: None,
        seen: None,
        player: player.to_string(),
    };
    write(&entry).map_err(|_| NoClaim::NotRecorded)?;
    Ok(entry)
}

/// Claim `table_id` for a request that is about to be sent over a channel
/// this module does not own (the table socket's `stand_up`). Nothing may
/// be sent unless this returns `Ok`. The caller must then call `answered`
/// with the attempt id on the request's own definite answer, and
/// `unanswered` otherwise.
pub fn begin(table_id: &str, kind: Kind, amount: i64) -> Result<Pending, NoClaim> {
    let player = player_id().ok_or(NoClaim::SignedOut)?;
    let entry = claim(&player, table_id, kind, amount)?;
    let attempt = entry.attempt_id.clone();
    FLIGHTS.with(|flights| flights.borrow_mut().insert(attempt.clone(), None));
    wasm_bindgen_futures::spawn_local(async move { flight_hold(&attempt).await });
    Ok(entry)
}

/// The request of `attempt_id` got its own definite answer.
pub fn answered(table_id: &str, attempt_id: &str) {
    if let Some(player) = player_id() {
        clear(&player, table_id, attempt_id);
    }
}

/// The request of `attempt_id` ended without a definite answer.
pub fn unanswered(table_id: &str, attempt_id: &str) {
    if let Some(player) = player_id() {
        mark_ended(&player, table_id, attempt_id);
    }
}

// ---------------------------------------------------------------------------
// Web Locks (one browser, several tabs)
// ---------------------------------------------------------------------------

mod locks {
    use wasm_bindgen::prelude::*;
    use wasm_bindgen::JsCast;

    /// A held lock; released when dropped (or when the page goes away).
    pub struct Guard {
        release: Option<js_sys::Function>,
        _callback: Closure<dyn FnMut(JsValue) -> js_sys::Promise>,
    }

    impl Drop for Guard {
        fn drop(&mut self) {
            if let Some(release) = self.release.take() {
                let _ = release.call0(&JsValue::NULL);
            }
        }
    }

    fn manager() -> Option<JsValue> {
        let window = web_sys::window()?;
        let navigator = js_sys::Reflect::get(&window, &"navigator".into()).ok()?;
        let locks = js_sys::Reflect::get(&navigator, &"locks".into()).ok()?;
        (!locks.is_undefined() && !locks.is_null()).then_some(locks)
    }

    fn method(target: &JsValue, name: &str) -> Option<js_sys::Function> {
        js_sys::Reflect::get(target, &name.into()).ok()?.dyn_into().ok()
    }

    /// Wait for the exclusive lock `name`. `None` where the browser has no
    /// Web Locks.
    pub async fn acquire(name: &str) -> Option<Guard> {
        let locks = manager()?;
        let request = method(&locks, "request")?;
        let (sender, receiver) = futures::channel::oneshot::channel::<js_sys::Function>();
        let mut sender = Some(sender);
        let callback = Closure::wrap(Box::new(move |_lock: JsValue| -> js_sys::Promise {
            // The lock is held until this promise settles: hand its
            // `resolve` to the guard.
            let mut sender = sender.take();
            js_sys::Promise::new(&mut |resolve, _reject| {
                if let Some(sender) = sender.take() {
                    let _ = sender.send(resolve);
                }
            })
        }) as Box<dyn FnMut(JsValue) -> js_sys::Promise>);
        request.call2(&locks, &JsValue::from_str(name), callback.as_ref().unchecked_ref()).ok()?;
        let release = receiver.await.ok()?;
        Some(Guard { release: Some(release), _callback: callback })
    }

    /// Is the lock `name` held by any page of this browser? `None` where
    /// that cannot be asked.
    pub async fn held(name: &str) -> Option<bool> {
        let locks = manager()?;
        let promise: js_sys::Promise = method(&locks, "query")?.call0(&locks).ok()?.dyn_into().ok()?;
        let snapshot = wasm_bindgen_futures::JsFuture::from(promise).await.ok()?;
        let held = js_sys::Reflect::get(&snapshot, &"held".into()).ok()?;
        let held: js_sys::Array = held.dyn_into().ok()?;
        Some(held.iter().any(|lock| {
            js_sys::Reflect::get(&lock, &"name".into()).ok().and_then(|value| value.as_string()).as_deref() == Some(name)
        }))
    }
}

// ---------------------------------------------------------------------------
// The session a request belongs to
// ---------------------------------------------------------------------------

/// The text inside a JWT's payload (not verified; only read).
fn token_payload(token: &str) -> Option<String> {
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
    String::from_utf8(bytes).ok()
}

/// May a request started by `player` go out now with `token`, given who
/// is remembered as signed in (`current`)? Only when the remembered
/// account is still that player and the token is not another account's
/// (`userId` in its payload; a token that cannot be read is not trusted).
pub fn session_still(player: &str, current: Option<&str>, token: Option<&str>) -> bool {
    if current != Some(player) {
        return false;
    }
    let Some(payload) = token.and_then(token_payload) else { return false };
    serde_json::from_str::<Value>(&payload)
        .ok()
        .and_then(|claims| claims.get("userId").or_else(|| claims.get("sub")).and_then(Value::as_str).map(|id| id == player))
        .unwrap_or(false)
}

/// Said when the signed-in account changed under a request.
pub const SESSION_CHANGED_TEXT: &str = "The account signed in to this browser changed before the request was sent, so it was not sent. Nothing was taken.";

/// The token to send with, if the session is still the one that started.
fn bound_token(player: &str) -> Option<String> {
    let token = api::access_token();
    session_still(player, player_id().as_deref(), token.as_deref()).then_some(token).flatten()
}

// ---------------------------------------------------------------------------
// May a buy-in start?
// ---------------------------------------------------------------------------

/// Why no buy-in can be started for a table now.
#[derive(Debug, Clone, PartialEq)]
pub enum Hold {
    /// A join or leave at this table has no definite result yet.
    Unresolved(Pending),
    /// Matchmaking has an attempt of its own without a definite result.
    Matchmaking(matchmaking_service::Blocked),
    /// Matchmaking funded a seat at this table: go to the table instead.
    SeatFunded,
    /// Maintenance or the financial freeze (the launch status says so).
    Launch(&'static str),
}

impl Hold {
    pub fn text(&self) -> String {
        match self {
            Hold::Unresolved(pending) if pending.kind == Kind::Leave => "Leaving this table has not been confirmed yet. Until the server's record is clear, no buy-in can be started here, so that no chips are counted twice.".to_string(),
            Hold::Unresolved(pending) => format!(
                "A buy-in of {} chips at this table has no definite answer yet. Until the server's record is clear, no new buy-in can be started here, so that you are never charged twice.",
                pending.amount
            ),
            Hold::Matchmaking(matchmaking_service::Blocked::UnresolvedAttempt(_)) => "An earlier Quick Seat of yours has no definite answer yet. Until it has, no new buy-in can be started, so that you are never charged twice. Check your seats and wallet in the lobby.".to_string(),
            Hold::Matchmaking(matchmaking_service::Blocked::UnresolvedMatch(_)) => "The server is still settling your last seat request. Until it has, no new buy-in can be started, so that you are never charged twice.".to_string(),
            Hold::SeatFunded => "A seat at this table is already paid for. Open the table; no new buy-in is needed.".to_string(),
            Hold::Launch(text) => text.to_string(),
        }
    }
}

/// The decision of `may_buy_in`, from its inputs (pure, for the tests).
pub fn hold_from(
    pending: Option<Pending>,
    launch: Option<&'static str>,
    matchmaking: Option<matchmaking_service::Blocked>,
    seat_funded: bool,
) -> Result<(), Hold> {
    if let Some(pending) = pending {
        return Err(Hold::Unresolved(pending));
    }
    if let Some(text) = launch {
        return Err(Hold::Launch(text));
    }
    if let Some(blocked) = matchmaking {
        return Err(Hold::Matchmaking(blocked));
    }
    if seat_funded {
        return Err(Hold::SeatFunded);
    }
    Ok(())
}

/// May a buy-in (join, rebuy, Quick Seat or Accept landing there) be
/// started for `table_id` now? Takes this module's record, matchmaking's
/// own unresolved attempt and funded seat, and the launch status into
/// account. Asks the server nothing.
pub fn may_buy_in(table_id: &str) -> Result<(), Hold> {
    hold_from(
        unresolved(table_id),
        status_service::funding_blocked(),
        matchmaking_service::funding_block(
            matchmaking_service::unresolved_attempt().as_ref(),
            matchmaking_service::status().as_ref(),
        ),
        matchmaking_service::funded_seat(table_id).is_some(),
    )
}

// ---------------------------------------------------------------------------
// Sorting an answer
// ---------------------------------------------------------------------------

/// What one answer to a join or leave request says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    /// 2xx: done.
    Done,
    /// A definite refusal: nothing was changed by this request.
    Refused,
    /// This request changed nothing, but the seat may be ours (join) or
    /// gone (leave) already: an uncoded 409 ("Already seated", "Player not
    /// at table", "Seat unavailable"...). Read the seat; never infer it
    /// from the message.
    Check,
    /// No definite answer: the request may or may not have been applied.
    Unknown,
}

/// `status`: the HTTP status, `None` when no answer arrived (network
/// error, timeout, an answer the browser refused to show). `coded`: the
/// refusal carries a real `error.code` (not just the status repeated).
pub fn sort_answer(status: Option<u16>, coded: bool) -> Answer {
    match status {
        Some(200..=299) => Answer::Done,
        Some(409) if !coded => Answer::Check,
        Some(400..=499) => Answer::Refused,
        // (503 MAINTENANCE is said before anything is reserved. A bare 500
        // "Failed to join table" may hide a seat that was taken.)
        Some(500..=599) if coded => Answer::Refused,
        _ => Answer::Unknown,
    }
}

fn sort_error(error: &PokerError) -> Answer {
    sort_answer(api::error_status(error), api::error_code(error).is_some())
}

// ---------------------------------------------------------------------------
// The reads and the decision
// ---------------------------------------------------------------------------

/// A yes/no fact that may not be known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tri {
    Yes,
    No,
    Unknown,
    /// The server keeps no live-seat answer for this kind of table (a
    /// private, password, club or community table: `currentSeat` says
    /// "absent" there whatever the truth). The table's list decides.
    NotApplicable,
}

/// What the wallet's history says about THIS table since the request was
/// claimed (its rows carry the table's id, unlike the held total).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Moved {
    /// Not known: the history was not read fresh, or there is no list
    /// from before the request to compare with.
    Unknown,
    /// No buy-in and no cash-out of this table since.
    Nothing,
    /// The newest one since is a buy-in of this many chips.
    BoughtIn(i64),
    /// The newest one since is a cash-out of this many chips.
    CashedOut(i64),
}

/// What the reads said.
#[derive(Debug, Clone, PartialEq)]
pub struct Facts {
    /// `currentSeat`: a funded seat of ours at the table.
    pub seat: Tri,
    /// The table's own list: our stack when we are in it, `Some(None)`
    /// when the table was read and does not list us, `None` when it was
    /// not read (an error, a 404, an answer that is not this table).
    pub listed: Option<Option<i64>>,
    /// Wallet: chips that can be spent, and chips held for seats/entries
    /// (for every table together).
    pub wallet: Option<(i64, i64)>,
    /// The wallet history's rows of this table since the request.
    pub moved: Moved,
    /// The server asked to wait this many seconds before asking again.
    pub retry_after: Option<u64>,
}

impl Facts {
    /// Plain words on what is known, for the player.
    pub fn text(&self) -> String {
        let seat = match (self.seat, self.listed) {
            (Tri::Yes, None) => "the server lists a seat of yours, but the table itself could not be read",
            (Tri::No, None) => "the server lists no live seat of yours, but the table itself could not be read",
            (_, None) => "the table could not be read",
            (Tri::No, Some(Some(_))) | (Tri::Yes, Some(None)) => "the server's two records of your seat disagree",
            (_, Some(Some(_))) => "the server lists a seat of yours at this table",
            (Tri::Unknown, Some(None)) => "the server could not say whether you have a seat at this table",
            (Tri::NotApplicable, Some(None)) => "the table does not list you as seated",
            (Tri::No, Some(None)) => "the server lists no seat of yours at this table",
        };
        let wallet = match self.wallet {
            Some((spendable, held)) => format!("Wallet: {} chips to spend, {} chips held for seats and entries", spendable, held),
            None => "Wallet: could not be read".to_string(),
        };
        let moved = match self.moved {
            Moved::BoughtIn(chips) => format!(" Wallet history: a buy-in of {} chips at this table since your request.", chips),
            Moved::CashedOut(chips) => format!(" Wallet history: a cash-out of {} chips from this table since your request.", chips),
            Moved::Nothing => " Wallet history: no buy-in or cash-out at this table since your request.".to_string(),
            Moved::Unknown => String::new(),
        };
        format!("Seat: {}. {}.{}", seat, wallet, moved)
    }
}

/// The result of a reconciliation.
#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    /// We own a funded seat. `stack`: the chips the server shows in it.
    /// `asked`: the amount of the recorded buy-in, when there was one.
    Seated { stack: i64, asked: Option<i64> },
    /// The table was read and has no seat of ours.
    NotSeated,
    /// The reads do not settle it (`why` in plain words); no buy-in.
    Unresolved { facts: Facts, why: &'static str },
}

pub const WHY_SEAT_UNKNOWN: &str = "The server could not say whether the seat is yours.";
pub const WHY_DISAGREE: &str = "The server's records of your seat do not agree yet.";
pub const WHY_WALLET_UNKNOWN: &str = "Your wallet could not be read.";
pub const WHY_NOT_HELD: &str = "A seat is listed for you, but no chips are held for it in your wallet.";
pub const WHY_HELD_NO_SEAT: &str = "No seat is listed for you, but your wallet shows chips taken for one.";
pub const WHY_TOO_EARLY: &str = "The request may still be on its way to the server.";
pub const WHY_CONFIRMING: &str = "This is being read a second time before it is believed.";
pub const WHY_TABLE_UNKNOWN: &str = "The table could not be read.";
pub const WHY_CHANGED: &str = "Another request for this table, or another account, came in while this was being checked.";
pub const WHY_SIGNED_OUT: &str = "Nobody is signed in.";

/// What one set of reads leans to, before time and repetition are asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reading {
    Seated(i64),
    Absent,
    Unclear(&'static str),
}

/// One set of reads, judged by itself.
///
/// | table list | live seat * | wallet / history of this table          | reading  |
/// |------------|-------------|------------------------------------------|----------|
/// | not read   | any         | any                                      | Unclear  |
/// | any        | unknown     | any                                      | Unclear  |
/// | any        | any         | wallet not read                          | Unclear  |
/// | our stack  | funded, n/a | chips held; newest row not a cash-out    | Seated   |
/// | our stack  | funded, n/a | nothing held, or newest row a cash-out   | Unclear  |
/// | our stack  | absent      | any                                      | Unclear  |
/// | not listed | absent, n/a | newest row of the table not a buy-in **  | Absent   |
/// | not listed | absent, n/a | newest row of the table is a buy-in      | Unclear  |
/// | not listed | funded      | any                                      | Unclear  |
///
/// * `currentSeat`, kept by the server for public cash tables only.
/// ** when the history could not be compared (`Moved::Unknown`) the held
///    total may only VETO: more held than before a join makes it Unclear.
///    It never confirms anything: it is one figure for every table.
pub fn reading(facts: &Facts, pending: Option<&Pending>) -> Reading {
    let Some(listed) = facts.listed else { return Reading::Unclear(WHY_TABLE_UNKNOWN) };
    if facts.seat == Tri::Unknown {
        return Reading::Unclear(WHY_SEAT_UNKNOWN);
    }
    let Some((_, held)) = facts.wallet else { return Reading::Unclear(WHY_WALLET_UNKNOWN) };
    match listed {
        Some(_) if facts.seat == Tri::No => Reading::Unclear(WHY_DISAGREE),
        Some(_) if held <= 0 => Reading::Unclear(WHY_NOT_HELD),
        Some(_) if matches!(facts.moved, Moved::CashedOut(_)) => Reading::Unclear(WHY_DISAGREE),
        Some(stack) => Reading::Seated(stack),
        None if facts.seat == Tri::Yes => Reading::Unclear(WHY_DISAGREE),
        None if matches!(facts.moved, Moved::BoughtIn(_)) => Reading::Unclear(WHY_HELD_NO_SEAT),
        None => {
            let more_held = pending.is_some_and(|p| p.kind == Kind::Join && p.held_before.is_some_and(|before| held > before));
            if facts.moved == Moved::Unknown && more_held {
                Reading::Unclear(WHY_HELD_NO_SEAT)
            } else {
                Reading::Absent
            }
        }
    }
}

/// The verdict of one read, and what the NEXT read must repeat for it to
/// count (`Some(lean)` with `WHY_CONFIRMING`).
///
/// `since_end`: how long ago the recorded request is known to have ended
/// (`None`: it may still be in flight). `repeated`: the read before this
/// one, made at least `REPEAT_GAP_MS` earlier, leaned the same way.
///
/// * no recorded request: the reading is the verdict.
/// * a join: Seated is believed at once (a seat that exists cannot be paid
///   for twice: the server refuses a second one at the same table). Absent
///   is believed only when the request has ended, `SETTLE_MS` have passed
///   and two consecutive reads agree.
/// * a leave: Absent is believed at once when the history shows this
///   table's cash-out; otherwise, and for "still seated", only when the
///   request has ended, `SETTLE_MS` have passed and two consecutive reads
///   agree.
pub fn conclude(facts: &Facts, pending: Option<&Pending>, since_end: Option<f64>, repeated: impl Fn(Lean) -> bool) -> (Verdict, Option<Lean>) {
    let unresolved = |why| Verdict::Unresolved { facts: facts.clone(), why };
    let read = reading(facts, pending);
    let Some(pending) = pending else {
        return (
            match read {
                Reading::Seated(stack) => Verdict::Seated { stack, asked: None },
                Reading::Absent => Verdict::NotSeated,
                Reading::Unclear(why) => unresolved(why),
            },
            None,
        );
    };
    let (lean, verdict) = match (read, pending.kind) {
        (Reading::Unclear(why), _) => return (unresolved(why), None),
        (Reading::Seated(stack), Kind::Join) => return (Verdict::Seated { stack, asked: Some(pending.amount) }, None),
        (Reading::Absent, Kind::Leave) if matches!(facts.moved, Moved::CashedOut(_)) => return (Verdict::NotSeated, None),
        (Reading::Seated(stack), Kind::Leave) => (Lean::Seated, Verdict::Seated { stack, asked: None }),
        (Reading::Absent, _) => (Lean::Absent, Verdict::NotSeated),
    };
    match since_end {
        Some(since) if since >= SETTLE_MS => {
            if repeated(lean) {
                (verdict, None)
            } else {
                (unresolved(WHY_CONFIRMING), Some(lean))
            }
        }
        _ => (unresolved(WHY_TOO_EARLY), None),
    }
}

/// Two reads count as two only when this far apart.
pub const REPEAT_GAP_MS: f64 = 1_000.0;

/// Did the read before one started at `read_started` lean to `lean`?
fn repeats(pending: &Pending, lean: Lean, read_started: f64) -> bool {
    pending.streak == Some(lean) && pending.streak_at.is_some_and(|at| read_started - at >= REPEAT_GAP_MS)
}

/// Is a request that nobody saw end over? `lock`: whether its page still
/// holds the attempt's lock (`None`: this browser cannot say).
pub fn flight_over(lock: Option<bool>, age_ms: f64) -> bool {
    match lock {
        Some(true) => false,
        Some(false) => age_ms >= LOCK_GRACE_MS,
        None => age_ms >= NO_LOCK_WAIT_MS,
    }
}

/// How long ago the recorded request is known to have ended; `None` while
/// it may still be in flight (in this page or another).
async fn ended_since(player: &str, pending: &Pending) -> Option<f64> {
    if pending.ended {
        return Some(now() - pending.ended_at.unwrap_or(pending.started_at));
    }
    if FLIGHTS.with(|flights| flights.borrow().contains_key(&pending.attempt_id)) {
        return None;
    }
    let lock = locks::held(&flight_lock(&pending.attempt_id)).await;
    if !flight_over(lock, now() - pending.started_at) {
        return None;
    }
    // Its page is gone: from now on it counts as ended.
    mark_ended(player, &pending.table_id, &pending.attempt_id);
    Some(0.0)
}

/// What one table lookup says for the reconciliation.
struct TableRead {
    /// `Some(Some(stack))`: we are in the table's list; `Some(None)`: the
    /// table was read and we are not in it; `None`: not read.
    listed: Option<Option<i64>>,
    /// The server keeps a live-seat answer (`currentSeat`) for this table:
    /// a public cash table only. `None` when the table was not read.
    live_seat: Option<bool>,
}

/// `currentSeat` is truthful for public cash tables only.
pub fn has_live_seat(snapshot: &crate::services::protocol::TableSnapshot) -> bool {
    snapshot.tournament.is_none()
        && snapshot.club_id.is_none()
        && snapshot.community_id.is_none()
        && snapshot.config.as_ref().is_some_and(|config| !config.is_private && !config.needs_password())
}

/// What a table lookup proves about our seat (pure). Only a snapshot of
/// this very table is evidence; "no such table", an unusable answer and
/// an error all leave the roster unknown.
fn roster_of(result: &Result<Option<crate::services::protocol::TableSnapshot>, PokerError>, me: &str) -> (Option<Option<i64>>, Option<bool>) {
    match result {
        Ok(Some(snapshot)) => (
            Some(snapshot.players.iter().find(|player| player.id == me).map(|player| player.chips)),
            Some(has_live_seat(snapshot)),
        ),
        _ => (None, None),
    }
}

async fn read_table(table_id: &str, me: &str) -> TableRead {
    let (listed, live_seat) = roster_of(&table_service::get_table(table_id).await, me);
    TableRead { listed, live_seat }
}

/// One buy-in or cash-out row of a table in the wallet's history.
#[derive(Debug, Clone, PartialEq)]
struct Row {
    id: String,
    buy_in: bool,
    amount: i64,
}

/// The buy-in and cash-out rows of `table_id` in one history answer,
/// newest first. `None` when the answer is not a fresh list (the server
/// marks an answer from its cache; that one may be behind).
fn table_rows(answer: &Value, table_id: &str) -> Option<Vec<Row>> {
    if answer.get("cached").and_then(Value::as_bool) != Some(false) {
        return None;
    }
    let list = answer.get("transactions")?.as_array()?;
    let mut rows: Vec<(f64, Row)> = Vec::new();
    for row in list {
        if row.get("tableId").and_then(Value::as_str) != Some(table_id) {
            continue;
        }
        let buy_in = match row.get("type").and_then(Value::as_str) {
            Some("buy_in") => true,
            Some("cash_out") => false,
            _ => continue,
        };
        // A row of the table that cannot be read fully: no evidence at all.
        let id = row.get("id").and_then(Value::as_str)?.to_string();
        let at = row.get("timestamp").and_then(Value::as_f64)?;
        let amount = row.get("amount").and_then(Value::as_f64)?.abs().round() as i64;
        rows.push((at, Row { id, buy_in, amount }));
    }
    rows.sort_by(|a, b| b.0.total_cmp(&a.0));
    Some(rows.into_iter().map(|(_, row)| row).collect())
}

/// What the table's rows say since the ones `seen` before the request.
fn moved_since(rows: Option<&[Row]>, seen: Option<&[String]>) -> Moved {
    let (Some(rows), Some(seen)) = (rows, seen) else { return Moved::Unknown };
    match rows.iter().find(|row| !seen.contains(&row.id)) {
        Some(row) if row.buy_in => Moved::BoughtIn(row.amount),
        Some(row) => Moved::CashedOut(row.amount),
        None => Moved::Nothing,
    }
}

/// The newest page of the wallet's history, for this table's rows.
async fn read_rows(table_id: &str) -> Option<Vec<Row>> {
    let answer: Value = api::get("/api/wallet/transactions?limit=50", Auth::Bearer).await.ok()?;
    table_rows(&answer, table_id)
}

async fn read_facts_with(table_id: &str, me: &str, pending: Option<&Pending>) -> Facts {
    let mut retry_after = None;
    // The table comes first: it says whether the live seat can be asked.
    let table = read_table(table_id, me).await;
    let seat = if table.live_seat == Some(false) {
        Tri::NotApplicable
    } else {
        match matchmaking_service::read_seat(table_id).await {
            Ok(read) => match read.seat.state {
                SeatState::Absent => Tri::No,
                state if state.funded() => Tri::Yes,
                _ => Tri::Unknown,
            },
            // A server without live seats: the table's list is all there is.
            Err(error) if error.kind == MatchErrorKind::Unsupported => Tri::NotApplicable,
            Err(error) => {
                if let MatchErrorKind::RateLimited(seconds) = error.kind {
                    retry_after = seconds;
                }
                Tri::Unknown
            }
        }
    };
    let wallet = match auth_service::fetch_wallet().await {
        Ok(wallet) => Some((wallet.spendable(), wallet.reserved())),
        Err(error) => {
            retry_after = retry_after.or(api::retry_after_seconds(&error));
            None
        }
    };
    let moved = match pending.and_then(|pending| pending.seen.as_deref()) {
        Some(seen) => moved_since(read_rows(table_id).await.as_deref(), Some(seen)),
        None => Moved::Unknown,
    };
    Facts { seat, listed: table.listed, wallet, moved, retry_after }
}

/// Read table, seat, wallet and (for a recorded request) the wallet's
/// rows of this table. Reads only.
pub async fn read_facts(table_id: &str) -> Facts {
    let me = player_id().unwrap_or_default();
    read_facts_with(table_id, &me, unresolved(table_id).as_ref()).await
}

fn nothing_known(why: &'static str) -> Verdict {
    Verdict::Unresolved { facts: Facts { seat: Tri::Unknown, listed: None, wallet: None, moved: Moved::Unknown, retry_after: None }, why }
}

/// Which record a finished set of reads may be applied to (pure). `before`:
/// the attempt the reads were started for; `after`: the attempt stored now.
/// `Ok(true)`: the same attempt; `Ok(false)`: no record (none before, or
/// it was settled elsewhere meanwhile); `Err`: a different attempt, which
/// these reads say nothing about.
pub fn same_attempt(before: Option<&str>, after: Option<&str>) -> Result<bool, ()> {
    match (before, after) {
        (Some(before), Some(after)) if before == after => Ok(true),
        (_, None) => Ok(false),
        _ => Err(()),
    }
}

/// One reconciliation of `table_id`: read, decide, and clear the record
/// when the result is definite. Sends no join and no leave. The account
/// and the attempt are fixed before the reads; only that exact record is
/// updated or cleared afterwards.
pub async fn reconcile(table_id: &str) -> Verdict {
    match player_id() {
        Some(player) => reconcile_as(&player, table_id).await,
        None => nothing_known(WHY_SIGNED_OUT),
    }
}

async fn reconcile_as(player: &str, table_id: &str) -> Verdict {
    if !still(player) {
        return nothing_known(WHY_CHANGED);
    }
    let player = player.to_string();
    let before = stored(&player, table_id);
    let read_started = now();
    // (A wallet figure from before the request would only mislead.)
    auth_service::forget_wallet();
    let since_end = match &before {
        Some(pending) => ended_since(&player, pending).await,
        None => None,
    };
    let facts = read_facts_with(table_id, &player, before.as_ref()).await;
    if player_id().as_deref() != Some(player.as_str()) {
        return Verdict::Unresolved { facts, why: WHY_CHANGED };
    }
    // The freshest record, not the copy from before the reads.
    let current = stored(&player, table_id);
    let pending = match same_attempt(before.as_ref().map(|p| p.attempt_id.as_str()), current.as_ref().map(|p| p.attempt_id.as_str())) {
        Ok(true) => current,
        Ok(false) => None,
        Err(()) => return Verdict::Unresolved { facts, why: WHY_CHANGED },
    };
    let (verdict, lean) = conclude(&facts, pending.as_ref(), since_end, |lean| pending.as_ref().is_some_and(|p| repeats(p, lean, read_started)));
    if let Some(pending) = &pending {
        let attempt = pending.attempt_id.as_str();
        if matches!(verdict, Verdict::Unresolved { .. }) {
            // Two CONSECUTIVE reads must agree: anything else starts over.
            if pending.streak != lean {
                update(&player, table_id, attempt, |entry| {
                    entry.streak = lean;
                    entry.streak_at = lean.map(|_| read_started);
                });
            }
        } else {
            clear(&player, table_id, attempt);
        }
    }
    if !matches!(verdict, Verdict::Unresolved { .. }) {
        if verdict == Verdict::NotSeated {
            matchmaking_service::forget_funded_seat(table_id);
        }
        api::notify(api::WALLET_EVENT);
    }
    verdict
}

/// One check asked for by the player ("Check again"): one read, and the
/// second read at once when the first only lacks its repetition.
pub async fn check(table_id: &str) -> Verdict {
    let verdict = reconcile(table_id).await;
    if !matches!(&verdict, Verdict::Unresolved { why, .. } if *why == WHY_CONFIRMING) {
        return verdict;
    }
    gloo_timers::future::TimeoutFuture::new(REPEAT_GAP_MS as u32 + 200).await;
    reconcile(table_id).await
}

/// The wait before automatic re-read number `tries` (0-based), or `None`
/// when the automatic reads are used up. A server's `Retry-After` is
/// honoured (capped at a minute).
pub fn reread_delay(tries: usize, retry_after: Option<u64>) -> Option<u32> {
    let base = *REREAD_DELAYS_MS.get(tries)?;
    Some(base.max(retry_after.map_or(0, |seconds| seconds.min(60) as u32 * 1_000)))
}

/// Reconcile, re-reading a few times with growing waits while the result
/// is not definite. Ends Unresolved when the automatic reads are used up;
/// the player can then ask again (`reconcile`).
pub async fn settle(table_id: &str) -> Verdict {
    match player_id() {
        Some(player) => settle_as(&player, table_id).await,
        None => nothing_known(WHY_SIGNED_OUT),
    }
}

/// `settle` for the account that started (never for whoever signed in since).
async fn settle_as(player: &str, table_id: &str) -> Verdict {
    let mut tries = 0;
    loop {
        let verdict = reconcile_as(player, table_id).await;
        let Verdict::Unresolved { facts, why } = &verdict else { return verdict };
        if *why == WHY_CHANGED || *why == WHY_SIGNED_OUT {
            return verdict;
        }
        let Some(delay) = reread_delay(tries, facts.retry_after) else { return verdict };
        tries += 1;
        gloo_timers::future::TimeoutFuture::new(delay).await;
    }
}

// ---------------------------------------------------------------------------
// Join and leave
// ---------------------------------------------------------------------------

/// How a buy-in ended.
#[derive(Debug)]
pub enum JoinEnd {
    /// Seated. `stack`: the chips in the seat as the server said.
    /// `by_answer`: the join's own answer said so (otherwise the reads
    /// did, after a lost answer or for a seat we already held).
    Seated { stack: Option<i64>, by_answer: bool },
    /// Definitely not seated; nothing was taken. `error`: the refusal (the
    /// server's, or this browser's reason for not sending at all).
    Refused(PokerError),
    /// Not sent: a buy-in may not start now.
    Held(Hold),
    /// No definite result after the automatic reads. No buy-in was or
    /// will be resent; `reconcile` can be asked again.
    Unresolved { facts: Facts, why: &'static str },
}

fn not_sent(text: &str) -> PokerError {
    PokerError::GameError(text.to_string())
}

/// Said when the record was replaced before the request could go out.
pub const CLAIM_LOST_TEXT: &str = "Another tab started a request for this table at the same moment, so this one was not sent. Nothing was taken.";

fn claim_lock(player: &str) -> String {
    format!("primo-seat-claim:{}", player)
}

/// Why a request was not started.
enum NoStart {
    Held(Hold),
    Taken(Pending),
    NotSent(&'static str),
}

/// "May I?" and the claim as ONE step for every tab of this browser: under
/// the account's Web Lock where there is one; otherwise the claim is
/// written, a short wait lets a competing tab's write land, and only the
/// record that is still there goes on. On success the attempt's own lock
/// is held (its request counts as in flight).
async fn start(player: &str, table_id: &str, kind: Kind, amount: i64) -> Result<Pending, NoStart> {
    let serial = locks::acquire(&claim_lock(player)).await;
    if player_id().as_deref() != Some(player) {
        return Err(NoStart::NotSent(SESSION_CHANGED_TEXT));
    }
    if kind == Kind::Join {
        may_buy_in(table_id).map_err(|hold| match hold {
            Hold::Unresolved(pending) => NoStart::Taken(pending),
            hold => NoStart::Held(hold),
        })?;
    }
    let entry = claim(player, table_id, kind, amount).map_err(|refusal| match refusal {
        NoClaim::Taken(pending) => NoStart::Taken(pending),
        NoClaim::NotRecorded => NoStart::NotSent(NOT_RECORDED_TEXT),
        NoClaim::SignedOut => NoStart::NotSent(SESSION_CHANGED_TEXT),
    })?;
    flight_hold(&entry.attempt_id).await;
    if serial.is_none() {
        let wait = 150 + (js_sys::Math::random() * 100.0) as u32;
        gloo_timers::future::TimeoutFuture::new(wait).await;
        match stored(player, table_id) {
            Some(kept) if kept.attempt_id == entry.attempt_id => {}
            Some(other) => {
                flight_end(&entry.attempt_id);
                return Err(NoStart::Taken(other));
            }
            None => {
                flight_end(&entry.attempt_id);
                return Err(NoStart::NotSent(CLAIM_LOST_TEXT));
            }
        }
    }
    Ok(entry)
}

/// The figures from before the request, read after the claim (nothing
/// else can start for the table meanwhile): chips held, and the ids of
/// this table's buy-in and cash-out rows in the wallet's history.
async fn baseline(player: &str, entry: &Pending) {
    auth_service::forget_wallet();
    let (wallet, rows) = futures::join!(auth_service::fetch_wallet(), read_rows(&entry.table_id));
    if player_id().as_deref() != Some(player) {
        // Whatever was read belongs to another account.
        return;
    }
    let held = wallet.ok().map(|wallet| wallet.reserved());
    let seen = rows.map(|rows| rows.into_iter().map(|row| row.id).collect::<Vec<_>>());
    update(player, &entry.table_id, &entry.attempt_id, |stored| {
        stored.held_before = held.or(stored.held_before);
        stored.seen = seen;
    });
}

/// The last look before the request leaves: the session must still be the
/// one that pressed, and the stored record must still be this attempt.
/// Returns the token to send with (sent once, never renewed mid-request).
async fn clearance(player: &str, entry: &Pending) -> Result<String, &'static str> {
    // A token about to run out is renewed BEFORE the request, because the
    // request itself is never sent twice.
    let expiring = api::access_token().and_then(|token| api::jwt_expiry_ms(&token)).is_some_and(|expiry| expiry - now() < 30_000.0);
    if expiring && player_id().as_deref() == Some(player) {
        let _ = api::refresh_tokens().await;
    }
    let token = bound_token(player).ok_or(SESSION_CHANGED_TEXT)?;
    match stored(player, &entry.table_id) {
        Some(kept) if kept.attempt_id == entry.attempt_id => Ok(token),
        _ => Err(CLAIM_LOST_TEXT),
    }
}

/// Still the session that pressed? (Before this browser's caches of the
/// signed-in account are touched.)
fn still(player: &str) -> bool {
    player_id().as_deref() == Some(player)
}

/// Buy in at a cash table: the ONE place that posts the join. One call is
/// one player action and sends at most one request; a lost answer is
/// settled by reading, never by sending again.
pub async fn join(table_id: &str, buy_in: i64, password: Option<&str>) -> JoinEnd {
    let Some(player) = player_id() else {
        return JoinEnd::Refused(PokerError::AuthenticationError("Please sign in again".to_string()));
    };
    let entry = match start(&player, table_id, Kind::Join, buy_in).await {
        Ok(entry) => entry,
        Err(NoStart::Held(hold)) => return JoinEnd::Held(hold),
        Err(NoStart::Taken(pending)) => return JoinEnd::Held(Hold::Unresolved(pending)),
        Err(NoStart::NotSent(text)) => return JoinEnd::Refused(not_sent(text)),
    };
    let attempt = entry.attempt_id.as_str();
    baseline(&player, &entry).await;
    let token = match clearance(&player, &entry).await {
        Ok(token) => token,
        Err(text) => {
            // Nothing was sent: this attempt's own record (only) goes.
            clear(&player, table_id, attempt);
            return JoinEnd::Refused(not_sent(text));
        }
    };
    let body = match password.filter(|password| !password.is_empty()) {
        Some(password) => json!({ "buyIn": buy_in, "password": password }),
        None => json!({ "buyIn": buy_in }),
    };
    let result: Result<Value, PokerError> = api::post_bound(&format!("/api/tables/{}/join", table_id), &body, &token).await;
    let answer = match &result {
        Ok(_) => Answer::Done,
        Err(error) => sort_error(error),
    };
    match (answer, result) {
        (Answer::Done, Ok(data)) => {
            clear(&player, table_id, attempt);
            if still(&player) {
                table_service::remember_table(table_id);
                auth_service::forget_wallet();
            }
            JoinEnd::Seated { stack: data.get("chipCount").and_then(Value::as_i64), by_answer: true }
        }
        (Answer::Refused, Err(error)) => {
            clear(&player, table_id, attempt);
            JoinEnd::Refused(error)
        }
        (answer, result) => {
            mark_ended(&player, table_id, attempt);
            match settle_as(&player, table_id).await {
                Verdict::Seated { stack, .. } => {
                    table_service::remember_table(table_id);
                    JoinEnd::Seated { stack: Some(stack), by_answer: false }
                }
                Verdict::NotSeated => JoinEnd::Refused(match (answer, result) {
                    // The refusal itself (an uncoded 409) is the reason.
                    (Answer::Check, Err(error)) => error,
                    _ => PokerError::NetworkError(NOT_TAKEN_TEXT.to_string()),
                }),
                Verdict::Unresolved { facts, why } => JoinEnd::Unresolved { facts, why },
            }
        }
    }
}

/// Said when a lost join turned out not to have happened.
pub const NOT_TAKEN_TEXT: &str = "The buy-in did not go through: the server was read twice and has no seat for you here and no buy-in for this table. Nothing was taken. You can buy in again.";

/// How a leave (cash-out) ended.
#[derive(Debug)]
pub enum LeaveEnd {
    /// The seat is gone. `returned`: the stack the server said it paid
    /// back, when its own answer arrived.
    Left { returned: Option<i64> },
    /// Definitely still seated; the leave was refused (`error`: by the
    /// server, or by this browser, which then sent nothing).
    Refused(PokerError),
    /// The reads show the seat is still ours (the leave did not arrive, or
    /// none was sent because an earlier request had to be checked first).
    /// Nothing was resent: the player decides.
    StillSeated { stack: i64 },
    /// Not confirmed after the automatic reads; nothing was resent.
    Unresolved { facts: Facts, why: &'static str },
}

/// Leave a cash table: sends the leave once, and only when no other
/// request for the table is unresolved (then it only reads). A lost
/// answer, or a 409 "not at table", is confirmed by reading the table
/// before anything says the chips are back.
pub async fn leave(table_id: &str) -> LeaveEnd {
    let Some(player) = player_id() else {
        return LeaveEnd::Refused(PokerError::AuthenticationError("Please sign in again".to_string()));
    };
    let entry = match start(&player, table_id, Kind::Leave, 0).await {
        Ok(entry) => entry,
        // An earlier join or leave here has no result yet: a cash-out sent
        // on top of it could not be told apart from it. Read only.
        Err(NoStart::Taken(_)) => return leave_end(&player, table_id, settle_as(&player, table_id).await),
        Err(NoStart::Held(hold)) => return LeaveEnd::Refused(not_sent(&hold.text())),
        Err(NoStart::NotSent(text)) => return LeaveEnd::Refused(not_sent(text)),
    };
    let attempt = entry.attempt_id.as_str();
    baseline(&player, &entry).await;
    let token = match clearance(&player, &entry).await {
        Ok(token) => token,
        Err(text) => {
            clear(&player, table_id, attempt);
            return LeaveEnd::Refused(not_sent(text));
        }
    };
    let result: Result<Value, PokerError> = api::post_bound(&format!("/api/tables/{}/leave", table_id), &json!({}), &token).await;
    let answer = match &result {
        Ok(_) => Answer::Done,
        Err(error) => sort_error(error),
    };
    match (answer, result) {
        (Answer::Done, Ok(data)) => {
            clear(&player, table_id, attempt);
            if still(&player) {
                table_service::forget_table(table_id);
                matchmaking_service::forget_funded_seat(table_id);
                auth_service::forget_wallet();
            }
            LeaveEnd::Left { returned: data.get("cashedOut").and_then(Value::as_i64) }
        }
        (Answer::Refused, Err(error)) => {
            clear(&player, table_id, attempt);
            LeaveEnd::Refused(error)
        }
        (_, _) => {
            mark_ended(&player, table_id, attempt);
            leave_end(&player, table_id, settle_as(&player, table_id).await)
        }
    }
}

/// Settle an unconfirmed leave by reading (no leave is sent).
pub async fn settle_leave(table_id: &str) -> LeaveEnd {
    let player = player_id().unwrap_or_default();
    leave_end(&player, table_id, settle(table_id).await)
}

fn leave_end(player: &str, table_id: &str, verdict: Verdict) -> LeaveEnd {
    match verdict {
        Verdict::NotSeated => {
            if still(player) {
                table_service::forget_table(table_id);
            }
            LeaveEnd::Left { returned: None }
        }
        Verdict::Seated { stack, .. } => LeaveEnd::StillSeated { stack },
        Verdict::Unresolved { facts, why } => LeaveEnd::Unresolved { facts, why },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pending(kind: Kind, amount: i64, held_before: Option<i64>, ended: bool) -> Pending {
        Pending {
            table_id: "t1".into(),
            kind,
            amount,
            started_at: 0.0,
            attempt_id: "a1".into(),
            held_before,
            ended,
            ended_at: ended.then_some(0.0),
            streak: None,
            streak_at: None,
            seen: None,
            player: "p1".into(),
        }
    }

    fn facts(seat: Tri, listed: Option<Option<i64>>, wallet: Option<(i64, i64)>) -> Facts {
        Facts { seat, listed, wallet, moved: Moved::Unknown, retry_after: None }
    }

    fn moved(mut facts: Facts, moved: Moved) -> Facts {
        facts.moved = moved;
        facts
    }

    /// One read; `since`: ms since the request ended (None: in flight);
    /// `again`: the read before leaned the same way.
    fn one(facts: &Facts, pending: Option<&Pending>, since: Option<f64>, again: bool) -> Verdict {
        conclude(facts, pending, since, |_| again).0
    }

    fn why(verdict: Verdict) -> &'static str {
        match verdict {
            Verdict::Unresolved { why, .. } => why,
            other => panic!("expected unresolved, got {:?}", other),
        }
    }

    const LATE: Option<f64> = Some(60_000.0);

    #[test]
    fn only_a_definite_answer_is_taken_as_one() {
        assert_eq!(sort_answer(Some(200), false), Answer::Done);
        for status in [400, 401, 403, 404, 429] {
            assert_eq!(sort_answer(Some(status), false), Answer::Refused, "{}", status);
        }
        assert_eq!(sort_answer(Some(409), true), Answer::Refused);
        assert_eq!(sort_answer(Some(503), true), Answer::Refused);
        assert_eq!(sort_answer(Some(409), false), Answer::Check);
        assert_eq!(sort_answer(Some(500), false), Answer::Unknown);
        assert_eq!(sort_answer(Some(502), false), Answer::Unknown);
        assert_eq!(sort_answer(None, false), Answer::Unknown);
    }

    // ---- storage: one key per account and table (682) ----

    #[test]
    fn every_account_has_its_own_keys() {
        assert_eq!(key_for("p1", "t1"), "primo_seat_unresolved_v2:p1:t1");
        assert_ne!(key_for("p1", "t1"), key_for("p2", "t1"));
        assert_eq!(parse_key(&key_for("p1", "t1")), Some(("p1", "t1")));
        assert_eq!(parse_key("primo_seat_unresolved_v1"), None);
        assert_eq!(parse_key("something_else:p1:t1"), None);
    }

    #[test]
    fn an_old_book_moves_to_the_account_that_wrote_it() {
        let mut second = pending(Kind::Leave, 0, Some(300), true);
        second.table_id = "t2".into();
        let mut first = pending(Kind::Join, 300, None, false);
        first.player = String::new(); // v1 entries carried no player
        let book = Book { player: "p9".into(), entries: vec![first, second] };
        let moved = migration_of(book);
        assert_eq!(moved.len(), 2);
        assert_eq!(moved[0].0, "primo_seat_unresolved_v2:p9:t1");
        assert_eq!(moved[1].0, "primo_seat_unresolved_v2:p9:t2");
        // Whoever is signed in now, the record stays with p9 and still blocks p9.
        assert!(moved.iter().all(|(_, entry)| entry.player == "p9"));
        assert_eq!(moved[0].1.kind, Kind::Join);
        assert_eq!(moved[0].1.amount, 300);
    }

    #[test]
    fn a_v1_record_reads_with_the_new_fields_empty() {
        let old = r#"{"table_id":"t1","kind":"join","amount":300,"started_at":5.0,"attempt_id":"a1","held_before":0,"ended":true,"absent_seen":true}"#;
        let entry: Pending = serde_json::from_str(old).unwrap();
        assert!(entry.ended && entry.ended_at.is_none() && entry.streak.is_none() && entry.seen.is_none());
    }

    // ---- only the exact attempt is touched (818) ----

    #[test]
    fn an_update_names_its_attempt_and_touches_no_other() {
        let stored = pending(Kind::Join, 300, None, false);
        let same = updated(Some(stored.clone()), "a1", |entry| entry.ended = true).unwrap();
        assert!(same.ended);
        // Attempt B is stored; a read that belongs to attempt A changes nothing.
        let mut other = stored.clone();
        other.attempt_id = "b2".into();
        assert_eq!(updated(Some(other), "a1", |entry| entry.ended = true), None);
        assert_eq!(updated(None, "a1", |entry| entry.ended = true), None);
    }

    #[test]
    fn reads_of_one_attempt_say_nothing_about_another() {
        assert_eq!(same_attempt(Some("a1"), Some("a1")), Ok(true));
        assert_eq!(same_attempt(None, None), Ok(false));
        // Settled in another tab while we were reading: no record any more.
        assert_eq!(same_attempt(Some("a1"), None), Ok(false));
        // A new attempt appeared, or replaced ours: these reads are not about it.
        assert_eq!(same_attempt(Some("a1"), Some("b2")), Err(()));
        assert_eq!(same_attempt(None, Some("b2")), Err(()));
    }

    // ---- the session a request belongs to (713) ----

    fn token_for(user: &str) -> String {
        // header.payload.signature with a base64url payload
        let payload = format!(r#"{{"userId":"{}","exp":1}}"#, user);
        let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let mut out = String::new();
        for chunk in payload.as_bytes().chunks(3) {
            let n = chunk.iter().fold(0u32, |n, b| (n << 8) | u32::from(*b)) << (8 * (3 - chunk.len()));
            for i in 0..=chunk.len() {
                out.push(alphabet[((n >> (18 - 6 * i)) & 63) as usize] as char);
            }
        }
        format!("h.{}.s", out)
    }

    #[test]
    fn a_request_goes_out_only_for_the_session_that_pressed() {
        let mine = token_for("p1");
        assert!(session_still("p1", Some("p1"), Some(&mine)));
        // Another tab signed in as someone else: the remembered account, the token, or both changed.
        assert!(!session_still("p1", Some("p2"), Some(&token_for("p2"))));
        assert!(!session_still("p1", Some("p1"), Some(&token_for("p2"))));
        assert!(!session_still("p1", Some("p2"), Some(&mine)));
        // Signed out, or a token that cannot be read: not trusted.
        assert!(!session_still("p1", None, None));
        assert!(!session_still("p1", Some("p1"), None));
        assert!(!session_still("p1", Some("p1"), Some("not-a-token")));
    }

    // ---- the roster (784) ----

    fn table(extra: &str, players: &str) -> crate::services::protocol::TableSnapshot {
        serde_json::from_str(&format!(r#"{{"tableId":"t1","config":{{"id":"t1","name":"n","gameType":"texas_holdem","bettingStructure":"no_limit","gameFormat":"cash","maxPlayers":6,"minBuyIn":100,"maxBuyIn":1000,"smallBlind":5,"bigBlind":10{}}},"players":[{}]}}"#, extra, players)).unwrap()
    }

    #[test]
    fn only_a_read_table_says_who_is_not_listed() {
        let player = r#"{"id":"p1","username":"a","chips":300,"position":0,"status":"active"}"#;
        assert_eq!(roster_of(&Ok(Some(table("", player))), "p1"), (Some(Some(300)), Some(true)));
        assert_eq!(roster_of(&Ok(Some(table("", player))), "p2"), (Some(None), Some(true)));
        assert_eq!(roster_of(&Ok(Some(table("", ""))), "p1"), (Some(None), Some(true)));
        // A 404, an answer that is not this table, any error: the roster is
        // unknown, never "not listed".
        assert_eq!(roster_of(&Ok(None), "p1"), (None, None));
        let not_found = PokerError::GameError("Table not found".into());
        assert_eq!(roster_of(&Err(not_found), "p1"), (None, None));
        assert_eq!(roster_of(&Err(PokerError::NetworkError("offline".into())), "p1"), (None, None));
    }

    #[test]
    fn an_unread_table_never_settles_anything() {
        let join = pending(Kind::Join, 300, Some(0), true);
        let leave = pending(Kind::Leave, 0, Some(300), true);
        for seat in [Tri::No, Tri::Yes, Tri::NotApplicable, Tri::Unknown] {
            for row in [Moved::Unknown, Moved::Nothing, Moved::CashedOut(300), Moved::BoughtIn(300)] {
                let unread = moved(facts(seat, None, Some((10_000, 0))), row);
                for record in [None, Some(&join), Some(&leave)] {
                    assert_eq!(why(one(&unread, record, LATE, true)), WHY_TABLE_UNKNOWN, "{:?} {:?}", seat, row);
                }
            }
        }
    }

    // ---- the wallet's rows of this table (726) ----

    fn history(cached: bool, rows: &str) -> Value {
        serde_json::from_str(&format!(r#"{{"transactions":[{}],"cached":{}}}"#, rows, cached)).unwrap()
    }

    const BUY_T1: &str = r#"{"id":"r2","tableId":"t1","type":"buy_in","amount":-300,"timestamp":2000}"#;
    const OUT_T1: &str = r#"{"id":"r3","tableId":"t1","type":"cash_out","amount":280,"timestamp":3000}"#;
    const BUY_T2: &str = r#"{"id":"r4","tableId":"t2","type":"buy_in","amount":-500,"timestamp":4000}"#;
    const DEPOSIT: &str = r#"{"id":"r1","type":"deposit","amount":10000,"timestamp":1000}"#;

    #[test]
    fn only_rows_of_this_table_count_and_only_from_a_fresh_answer() {
        let rows = table_rows(&history(false, &[BUY_T2, BUY_T1, DEPOSIT].join(",")), "t1").unwrap();
        assert_eq!(rows, vec![Row { id: "r2".into(), buy_in: true, amount: 300 }]);
        // Newest first whatever the order sent.
        let rows = table_rows(&history(false, &[BUY_T1, OUT_T1].join(",")), "t1").unwrap();
        assert_eq!(rows.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(), ["r3", "r2"]);
        // An answer from the server's cache may be behind: no evidence.
        assert_eq!(table_rows(&history(true, BUY_T1), "t1"), None);
        assert_eq!(table_rows(&serde_json::json!({ "transactions": [] }), "t1"), None);
        assert_eq!(table_rows(&serde_json::json!({ "cached": false }), "t1"), None);
        // A row of the table that cannot be read fully: no evidence either.
        assert_eq!(table_rows(&history(false, r#"{"tableId":"t1","type":"buy_in","amount":-300}"#), "t1"), None);
    }

    #[test]
    fn a_release_somewhere_else_is_not_a_row_of_this_table() {
        let seen = vec!["r2".to_string()];
        let row = |list: &[&str]| table_rows(&history(false, &list.join(",")), "t1");
        // Nothing new at t1, whatever happened at t2.
        assert_eq!(moved_since(row(&[BUY_T2, BUY_T1]).as_deref(), Some(&seen)), Moved::Nothing);
        assert_eq!(moved_since(row(&[OUT_T1, BUY_T1]).as_deref(), Some(&seen)), Moved::CashedOut(280));
        assert_eq!(moved_since(row(&[BUY_T1]).as_deref(), Some(&[])), Moved::BoughtIn(300));
        // No list from before, or no fresh answer now: unknown.
        assert_eq!(moved_since(row(&[BUY_T1]).as_deref(), None), Moved::Unknown);
        assert_eq!(moved_since(None, Some(&seen)), Moved::Unknown);
    }

    // ---- the decision ----

    #[test]
    fn a_listed_seat_with_chips_held_is_seated_at_once_for_a_join() {
        let join = pending(Kind::Join, 300, Some(0), false);
        for seat in [Tri::Yes, Tri::NotApplicable] {
            let seated = facts(seat, Some(Some(300)), Some((9_700, 300)));
            // Even while the request may be in flight: a seat that exists cannot be paid for twice.
            assert_eq!(one(&seated, Some(&join), None, false), Verdict::Seated { stack: 300, asked: Some(300) });
            assert_eq!(one(&seated, None, None, false), Verdict::Seated { stack: 300, asked: None });
        }
        let unfunded = facts(Tri::Yes, Some(Some(300)), Some((10_000, 0)));
        assert_eq!(why(one(&unfunded, Some(&join), LATE, true)), WHY_NOT_HELD);
        assert_eq!(why(one(&facts(Tri::No, Some(Some(300)), Some((9_700, 300))), Some(&join), LATE, true)), WHY_DISAGREE);
        assert_eq!(why(one(&facts(Tri::Yes, Some(None), Some((9_700, 300))), Some(&join), LATE, true)), WHY_DISAGREE);
    }

    #[test]
    fn a_join_is_not_taken_back_before_it_ended_and_two_reads_agree() {
        let clean = moved(facts(Tri::No, Some(None), Some((10_000, 0))), Moved::Nothing);
        // 755: however old the record, a request nobody saw end stays held.
        let flying = pending(Kind::Join, 300, Some(0), false);
        assert_eq!(why(one(&clean, Some(&flying), None, true)), WHY_TOO_EARLY);
        let ended = pending(Kind::Join, 300, Some(0), true);
        assert_eq!(why(one(&clean, Some(&ended), Some(SETTLE_MS - 1.0), true)), WHY_TOO_EARLY);
        // 845: the first qualifying read only asks for a second one.
        assert_eq!(conclude(&clean, Some(&ended), LATE, |_| false), (Verdict::Unresolved { facts: clean.clone(), why: WHY_CONFIRMING }, Some(Lean::Absent)));
        assert_eq!(conclude(&clean, Some(&ended), LATE, |lean| lean == Lean::Absent), (Verdict::NotSeated, None));
        // The same on a table without a live seat.
        let private = moved(facts(Tri::NotApplicable, Some(None), Some((10_000, 0))), Moved::Nothing);
        assert_eq!(why(one(&private, Some(&ended), LATE, false)), WHY_CONFIRMING);
        assert_eq!(one(&private, Some(&ended), LATE, true), Verdict::NotSeated);
        // No recorded request: the read is the answer.
        assert_eq!(one(&clean, None, None, false), Verdict::NotSeated);
    }

    #[test]
    fn a_contradicting_read_starts_the_count_again() {
        // conclude() asks for a repeat only with a lean; every other
        // unresolved read carries none, which clears the stored streak.
        let ended = pending(Kind::Join, 300, Some(0), true);
        let clean = facts(Tri::No, Some(None), Some((10_000, 0)));
        assert_eq!(conclude(&clean, Some(&ended), LATE, |_| false).1, Some(Lean::Absent));
        for contradiction in [
            facts(Tri::Unknown, Some(None), Some((10_000, 0))),
            facts(Tri::No, None, Some((10_000, 0))),
            facts(Tri::No, Some(None), None),
            facts(Tri::Yes, Some(None), Some((10_000, 0))),
            moved(facts(Tri::No, Some(None), Some((9_700, 300))), Moved::BoughtIn(300)),
        ] {
            let (verdict, lean) = conclude(&contradiction, Some(&ended), LATE, |_| true);
            assert!(matches!(verdict, Verdict::Unresolved { .. }));
            assert_eq!(lean, None);
        }
        // The stored streak counts only for the same lean, and only from a read made later.
        let mut kept = ended.clone();
        kept.streak = Some(Lean::Absent);
        kept.streak_at = Some(10_000.0);
        assert!(repeats(&kept, Lean::Absent, 10_000.0 + REPEAT_GAP_MS));
        assert!(!repeats(&kept, Lean::Absent, 10_500.0)); // two tabs reading at once are one read
        assert!(!repeats(&kept, Lean::Seated, 20_000.0));
        assert!(!repeats(&ended, Lean::Absent, 20_000.0));
    }

    #[test]
    fn the_held_total_can_veto_but_never_confirm() {
        let ended = pending(Kind::Join, 300, Some(500), true);
        // 726: chips held for ANOTHER table are released (500 -> 0) while our
        // join landed (+300): held 300 <= 500 proved nothing. The history's
        // row of this table does.
        let landed = moved(facts(Tri::NotApplicable, Some(None), Some((9_700, 300))), Moved::BoughtIn(300));
        assert_eq!(why(one(&landed, Some(&ended), LATE, true)), WHY_HELD_NO_SEAT);
        // With the history known, chips held elsewhere do not block...
        let elsewhere = moved(facts(Tri::No, Some(None), Some((9_000, 1_000))), Moved::Nothing);
        assert_eq!(one(&elsewhere, Some(&ended), LATE, true), Verdict::NotSeated);
        // ...without it, more held than before a join is a veto.
        let unknown = facts(Tri::No, Some(None), Some((9_000, 1_000)));
        assert_eq!(why(one(&unknown, Some(&ended), LATE, true)), WHY_HELD_NO_SEAT);
        let same = facts(Tri::No, Some(None), Some((9_500, 500)));
        assert_eq!(one(&same, Some(&ended), LATE, true), Verdict::NotSeated);
        // Nothing held never makes a listed seat "seated", and never skips the two reads.
        assert_eq!(why(one(&same, Some(&ended), LATE, false)), WHY_CONFIRMING);
    }

    #[test]
    fn an_unknown_seat_or_wallet_stays_unresolved() {
        let join = pending(Kind::Join, 300, Some(0), true);
        assert_eq!(why(one(&facts(Tri::Unknown, Some(None), Some((10_000, 0))), Some(&join), LATE, true)), WHY_SEAT_UNKNOWN);
        assert_eq!(why(one(&facts(Tri::No, Some(None), None), Some(&join), LATE, true)), WHY_WALLET_UNKNOWN);
        assert_eq!(why(one(&facts(Tri::Yes, Some(Some(300)), None), None, LATE, true)), WHY_WALLET_UNKNOWN);
    }

    #[test]
    fn a_leave_is_confirmed_by_the_table_not_by_the_held_total() {
        let leave = pending(Kind::Leave, 0, Some(800), true);
        // Not listed and this table's cash-out in the history: left, at once.
        let paid = moved(facts(Tri::NotApplicable, Some(None), Some((9_500, 500))), Moved::CashedOut(300));
        assert_eq!(one(&paid, Some(&leave), None, false), Verdict::NotSeated);
        // 726: the held total dropped (another table paid out) but we are
        // still listed: not "left".
        let other_release = moved(facts(Tri::NotApplicable, Some(Some(300)), Some((9_700, 300))), Moved::Nothing);
        assert!(!matches!(one(&other_release, Some(&leave), None, true), Verdict::NotSeated));
        // Not listed, no row: two reads after the end.
        let gone = moved(facts(Tri::No, Some(None), Some((9_200, 800))), Moved::Nothing);
        assert_eq!(why(one(&gone, Some(&leave), None, true)), WHY_TOO_EARLY);
        assert_eq!(why(one(&gone, Some(&leave), LATE, false)), WHY_CONFIRMING);
        assert_eq!(one(&gone, Some(&leave), LATE, true), Verdict::NotSeated);
        // A cash-out row but still listed: the records disagree.
        let odd = moved(facts(Tri::NotApplicable, Some(Some(300)), Some((9_700, 300))), Moved::CashedOut(300));
        assert_eq!(why(one(&odd, Some(&leave), LATE, true)), WHY_DISAGREE);
    }

    #[test]
    fn a_seat_that_is_still_funded_does_not_end_a_leave_in_flight() {
        // 755: the cash-out may be on its way; "still seated" would reopen Leave.
        let seated = facts(Tri::Yes, Some(Some(300)), Some((9_700, 300)));
        let flying = pending(Kind::Leave, 0, Some(300), false);
        assert_eq!(why(one(&seated, Some(&flying), None, true)), WHY_TOO_EARLY);
        let ended = pending(Kind::Leave, 0, Some(300), true);
        assert_eq!(why(one(&seated, Some(&ended), Some(100.0), true)), WHY_TOO_EARLY);
        assert_eq!(conclude(&seated, Some(&ended), LATE, |_| false).1, Some(Lean::Seated));
        assert_eq!(one(&seated, Some(&ended), LATE, true), Verdict::Seated { stack: 300, asked: None });
    }

    #[test]
    fn a_request_counts_as_in_flight_while_its_page_holds_the_lock() {
        assert!(!flight_over(Some(true), 3_600_000.0));
        assert!(!flight_over(Some(false), LOCK_GRACE_MS - 1.0)); // the lock is taken a moment after the record
        assert!(flight_over(Some(false), LOCK_GRACE_MS));
        // A browser that cannot say: only after a long wait.
        assert!(!flight_over(None, NO_LOCK_WAIT_MS - 1.0));
        assert!(flight_over(None, NO_LOCK_WAIT_MS));
    }

    #[test]
    fn an_unresolved_request_closes_the_buy_in_before_anything_else() {
        let join = pending(Kind::Join, 300, Some(0), true);
        assert_eq!(hold_from(Some(join.clone()), None, None, false), Err(Hold::Unresolved(join.clone())));
        assert_eq!(hold_from(Some(join.clone()), Some("maintenance"), None, true), Err(Hold::Unresolved(join)));
        assert_eq!(hold_from(None, Some("maintenance"), None, false), Err(Hold::Launch("maintenance")));
        assert_eq!(hold_from(None, None, None, true), Err(Hold::SeatFunded));
        assert_eq!(hold_from(None, None, None, false), Ok(()));
        let leave = pending(Kind::Leave, 0, Some(300), true);
        assert!(Hold::Unresolved(leave).text().starts_with("Leaving this table has not been confirmed"));
        assert!(!Hold::SeatFunded.text().contains('$'));
    }

    #[test]
    fn the_record_holds_nothing_secret() {
        let mut entry = pending(Kind::Join, 300, Some(0), false);
        entry.seen = Some(vec!["r1".into()]);
        let text = serde_json::to_string(&entry).unwrap();
        for word in ["password", "token", "key", "card"] {
            assert!(!text.contains(word), "{}", text);
        }
        for text in [NOT_RECORDED_TEXT, SESSION_CHANGED_TEXT, CLAIM_LOST_TEXT, NOT_TAKEN_TEXT] {
            assert!(!text.contains('$'));
        }
    }

    #[test]
    fn automatic_reads_are_few_and_wait_as_the_server_asks() {
        assert_eq!(reread_delay(0, None), Some(1_500));
        assert_eq!(reread_delay(REREAD_DELAYS_MS.len() - 1, None), Some(4_000));
        assert_eq!(reread_delay(REREAD_DELAYS_MS.len(), None), None);
        assert_eq!(reread_delay(0, Some(10)), Some(10_000));
        assert_eq!(reread_delay(1, Some(600)), Some(60_000));
        // Enough reads in one go for "ended, settle time, two reads apart".
        let total: u32 = REREAD_DELAYS_MS.iter().sum();
        assert!(f64::from(total) > SETTLE_MS + 2.0 * REPEAT_GAP_MS);
    }

    #[test]
    fn what_is_known_is_said_in_plain_words() {
        let text = facts(Tri::Yes, Some(Some(300)), Some((9_700, 300))).text();
        assert_eq!(text, "Seat: the server lists a seat of yours at this table. Wallet: 9700 chips to spend, 300 chips held for seats and entries.");
        assert!(facts(Tri::No, None, None).text().contains("the table itself could not be read"));
        assert!(facts(Tri::NotApplicable, None, None).text().starts_with("Seat: the table could not be read. Wallet: could not be read."));
        assert!(facts(Tri::NotApplicable, Some(None), Some((1, 0))).text().contains("does not list you"));
        let with_row = moved(facts(Tri::No, Some(None), Some((9_700, 300))), Moved::BoughtIn(300)).text();
        assert!(with_row.ends_with("Wallet history: a buy-in of 300 chips at this table since your request."), "{}", with_row);
        assert!(!with_row.contains('$'));
    }

    #[test]
    fn only_a_public_cash_table_has_a_live_seat() {
        assert!(has_live_seat(&table("", "")));
        assert!(!has_live_seat(&table(r#","isPrivate":true"#, "")));
        assert!(!has_live_seat(&table(r#","requiresPassword":true"#, "")));
        let mut club = table("", "");
        club.club_id = Some("c1".into());
        assert!(!has_live_seat(&club));
        let mut community = table("", "");
        community.community_id = Some("g1".into());
        assert!(!has_live_seat(&community));
    }
}
