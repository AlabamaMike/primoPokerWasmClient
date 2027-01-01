// Safe reconciliation of interrupted cash-table joins and leaves.
//
// `POST /api/tables/{id}/join` takes no idempotency key, so a buy-in whose
// answer was lost cannot be repeated safely: the only safe route is to READ
// what the server holds. This module is the one place that posts a cash
// join or leave. It
//
// * writes a small per-account record BEFORE the request goes out (table,
//   amount, start time, a client attempt id; no secrets), so that a reload
//   or a second tab knows a join may be under way;
// * sorts the answer into definite (seated / refused) and not definite
//   (lost answer, 5xx without a code, an uncoded 409);
// * settles a not-definite one from three reads, in this order: our live
//   seat (`currentSeat`), the table's own player list, the wallet
//   (spendable and held chips);
// * never sends a second join or leave by itself. While a record exists
//   `may_buy_in` refuses; the record goes only when the reads agree.
use std::cell::RefCell;

use gloo_storage::{LocalStorage, Storage};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::services::api::{self, Auth};
use crate::services::matchmaking_service::{self, MatchErrorKind, SeatState};
use crate::services::{auth_service, status_service, table_service};
use crate::types::PokerError;

/// Fired on `window` whenever the unresolved record changes (also when
/// another tab of this browser changed it).
pub const CHANGED_EVENT: &str = "primo-seat-unresolved";

const STORE_KEY: &str = "primo_seat_unresolved_v1";
/// Automatic re-reads after the first one, with these waits before each.
pub const REREAD_DELAYS_MS: [u32; 3] = [1_500, 3_000, 6_000];
/// "Not seated" is believed only this long after the request was started
/// (the server may still be working on it) ...
const SETTLE_MS: f64 = 3_000.0;
/// ... and this long when nobody saw the request end (a reload, or another
/// tab that is still sending it).
const IN_FLIGHT_MS: f64 = 10_000.0;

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

/// One join or leave without a definite answer yet. Nothing secret.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Pending {
    pub table_id: String,
    pub kind: Kind,
    /// The buy-in the player confirmed (0 for a leave).
    pub amount: i64,
    /// Unix ms on this browser's clock.
    pub started_at: f64,
    /// A client-made id of this one player action (for support; the server
    /// does not know it).
    pub attempt_id: String,
    /// Chips held for seats and entries before the request, when known.
    pub held_before: Option<i64>,
    /// The request ended in this browser (with or without an answer).
    #[serde(default)]
    pub ended: bool,
    /// At a table without a live-seat answer: one read after the settle
    /// time already found no seat and no chips held (a second must agree).
    #[serde(default)]
    pub absent_seen: bool,
}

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

/// The entries of `book` that belong to `player` (another account's book
/// counts as empty and is dropped at the next write).
fn entries_for(book: Option<Book>, player: Option<&str>) -> Vec<Pending> {
    match (book, player) {
        (Some(book), Some(player)) if book.player == player => book.entries,
        _ => Vec::new(),
    }
}

fn load() -> Vec<Pending> {
    relay_other_tabs();
    entries_for(LocalStorage::get::<Book>(STORE_KEY).ok(), player_id().as_deref())
}

fn store(entries: Vec<Pending>) {
    let Some(player) = player_id() else { return };
    if entries.is_empty() {
        LocalStorage::delete(STORE_KEY);
    } else {
        let _ = LocalStorage::set(STORE_KEY, &Book { player, entries });
    }
    api::notify(CHANGED_EVENT);
}

thread_local! {
    static RELAY: RefCell<Option<gloo_events::EventListener>> = const { RefCell::new(None) };
}

/// Another tab's change of the record arrives as a `storage` event; pass
/// it on as `CHANGED_EVENT`. Installed once.
fn relay_other_tabs() {
    RELAY.with(|relay| {
        if relay.borrow().is_some() {
            return;
        }
        let Some(window) = web_sys::window() else { return };
        *relay.borrow_mut() = Some(gloo_events::EventListener::new(&window, "storage", |event| {
            let key = js_sys::Reflect::get(event, &"key".into()).ok().and_then(|key| key.as_string());
            if key.as_deref() == Some(STORE_KEY) {
                api::notify(CHANGED_EVENT);
            }
        }));
    });
}

/// The unresolved join or leave of this account at `table_id`, if any.
pub fn unresolved(table_id: &str) -> Option<Pending> {
    load().into_iter().find(|entry| entry.table_id == table_id)
}

/// Every unresolved join or leave of this account (for the lobby's lists).
pub fn all_unresolved() -> Vec<Pending> {
    load()
}

/// Drop whatever another account left behind (call on sign-in/sign-out).
pub fn account_changed() {
    let kept = LocalStorage::get::<Book>(STORE_KEY).ok();
    if kept.is_some_and(|book| Some(book.player.as_str()) != player_id().as_deref()) {
        LocalStorage::delete(STORE_KEY);
        api::notify(CHANGED_EVENT);
    }
}

fn put(entry: Pending) {
    let mut entries = load();
    entries.retain(|kept| kept.table_id != entry.table_id);
    entries.push(entry);
    store(entries);
}

fn clear(table_id: &str) {
    let mut entries = load();
    let before = entries.len();
    entries.retain(|kept| kept.table_id != table_id);
    if entries.len() != before {
        store(entries);
    }
}

fn mark_ended(table_id: &str) {
    let mut entries = load();
    if let Some(entry) = entries.iter_mut().find(|entry| entry.table_id == table_id && !entry.ended) {
        entry.ended = true;
        store(entries);
    }
}

fn attempt_id() -> String {
    format!("{:x}-{:08x}", now() as u64, (js_sys::Math::random() * 4_294_967_295.0) as u32)
}

/// Record that a buy-in at `table_id` is about to be sent over a channel
/// this module does not own (the table socket's `join_table`). The caller
/// must call `answered` on the definite answer, and `settle` otherwise.
pub fn begin(table_id: &str, kind: Kind, amount: i64) -> Pending {
    let entry = Pending {
        table_id: table_id.to_string(),
        kind,
        amount,
        started_at: now(),
        attempt_id: attempt_id(),
        held_before: auth_service::stored_user().filter(|user| user.wallet_known).map(|user| (user.balance - user.chips).max(0)),
        ended: false,
        absent_seen: false,
    };
    put(entry.clone());
    entry
}

/// `begin` with the held chips read from the wallet just now (one read,
/// before the request goes out), so that the figure "from before" can be
/// trusted when the answer is lost.
async fn begin_fresh(table_id: &str, kind: Kind, amount: i64) -> Pending {
    // The record first: a reload during the read must find it.
    let mut entry = begin(table_id, kind, amount);
    auth_service::forget_wallet();
    entry.held_before = auth_service::fetch_wallet().await.ok().map(|wallet| wallet.reserved());
    put(entry.clone());
    entry
}

/// A definite answer arrived for the request recorded with `begin`.
pub fn answered(table_id: &str) {
    clear(table_id);
}

/// The request recorded with `begin` ended without a definite answer.
pub fn unanswered(table_id: &str) {
    mark_ended(table_id);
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

/// What the three reads said.
#[derive(Debug, Clone, PartialEq)]
pub struct Facts {
    /// `currentSeat`: a funded seat of ours at the table.
    pub seat: Tri,
    /// The table's own list: our stack when we are in it, `Some(None)`
    /// when we are not (or the table is gone), `None` when it was not read.
    pub listed: Option<Option<i64>>,
    /// Wallet: chips that can be spent, and chips held for seats/entries.
    pub wallet: Option<(i64, i64)>,
    /// The server asked to wait this many seconds before asking again.
    pub retry_after: Option<u64>,
}

impl Facts {
    /// Plain words on what is known, for the player.
    pub fn text(&self) -> String {
        let seat = match (self.seat, self.listed) {
            (Tri::Yes, _) | (Tri::Unknown, Some(Some(_))) | (Tri::NotApplicable, Some(Some(_))) => "the server lists a seat of yours at this table",
            (Tri::NotApplicable, Some(None)) => "the table does not list you as seated",
            (Tri::NotApplicable, None) => "the table could not be read",
            (Tri::No, Some(Some(_))) => "the server's two records of your seat disagree",
            (Tri::No, _) => "the server lists no seat of yours at this table",
            (Tri::Unknown, _) => "the server could not say whether you have a seat at this table",
        };
        let wallet = match self.wallet {
            Some((spendable, held)) => format!("wallet: {} chips to spend, {} chips held for seats and entries", spendable, held),
            None => "wallet: could not be read".to_string(),
        };
        format!("Seat: {}. {}.", seat, wallet.replacen('w', "W", 1))
    }
}

/// The result of a reconciliation.
#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    /// We own a funded seat. `stack`: the chips the server shows in it.
    /// `asked`: the amount of the recorded buy-in, when there was one.
    Seated { stack: i64, asked: Option<i64> },
    /// No seat of ours and no chips held for one.
    NotSeated,
    /// The reads do not settle it (`why` in plain words); no buy-in.
    Unresolved { facts: Facts, why: &'static str },
}

pub const WHY_SEAT_UNKNOWN: &str = "The server could not say whether the seat is yours.";
pub const WHY_DISAGREE: &str = "The server's records of your seat do not agree yet.";
pub const WHY_WALLET_UNKNOWN: &str = "Your wallet could not be read.";
pub const WHY_NOT_HELD: &str = "A seat is listed for you, but no chips are held for it in your wallet.";
pub const WHY_HELD_NO_SEAT: &str = "No seat is listed for you, but chips are still held in your wallet.";
pub const WHY_TOO_EARLY: &str = "The request may still be on its way to the server.";
pub const WHY_CONFIRMING: &str = "The table shows no seat of yours; this is being read a second time before it is believed.";
pub const WHY_TABLE_UNKNOWN: &str = "The table could not be read.";

/// The decision table. `pending`: the recorded request, if any; `age_ms`:
/// how long ago it was started.
///
/// | seat (currentSeat) | table list | wallet                         | verdict     |
/// |--------------------|------------|--------------------------------|-------------|
/// | funded             | our stack  | chips held (> 0)               | Seated      |
/// | funded             | our stack  | nothing held                   | Unresolved  |
/// | funded             | not listed / not read | any                 | Unresolved  |
/// | absent             | not listed | held no more than before       | NotSeated * |
/// | absent             | not listed | more held than before          | Unresolved  |
/// | absent             | our stack / not read | any                  | Unresolved  |
/// | unknown / failed   | any        | any                            | Unresolved  |
/// | any                | any        | not read                       | Unresolved  |
///
/// A private, password, club or community table has no live-seat answer
/// (`seat` is `NotApplicable`): its own list takes the seat's place, a
/// table that could not be read is Unresolved, and "not listed" makes
/// NotSeated only when a SECOND read after the settle time agrees.
///
/// * only once the request has had time to arrive (`SETTLE_MS`, or
///   `IN_FLIGHT_MS` when nobody saw it end); Unresolved until then.
///   Without a figure from before, "no more than before" means nothing
///   held at all.
pub fn decide(facts: &Facts, pending: Option<&Pending>, age_ms: f64) -> Verdict {
    let unresolved = |why| Verdict::Unresolved { facts: facts.clone(), why };
    let Some((_, held)) = facts.wallet else {
        return unresolved(if facts.seat == Tri::Unknown { WHY_SEAT_UNKNOWN } else { WHY_WALLET_UNKNOWN });
    };
    let seat = match (facts.seat, facts.listed) {
        (Tri::NotApplicable, Some(Some(_))) => Tri::Yes,
        (Tri::NotApplicable, Some(None)) => Tri::No,
        (Tri::NotApplicable, None) => return unresolved(WHY_TABLE_UNKNOWN),
        (seat, _) => seat,
    };
    match (seat, facts.listed) {
        (Tri::Unknown, _) => unresolved(WHY_SEAT_UNKNOWN),
        (Tri::Yes, Some(Some(stack))) => {
            if held > 0 {
                Verdict::Seated { stack, asked: pending.filter(|p| p.kind == Kind::Join).map(|p| p.amount) }
            } else {
                unresolved(WHY_NOT_HELD)
            }
        }
        (Tri::No, Some(None)) => {
            let before = pending.and_then(|p| p.held_before);
            // A leave releases chips: the figure from before it still
            // includes the seat, so only "nothing held" or "less than
            // before" shows the release.
            let released = match (pending.map(|p| p.kind), before) {
                (Some(Kind::Leave), Some(before)) => held == 0 || held < before,
                (_, Some(before)) => held <= before,
                (_, None) => held == 0,
            };
            if !released {
                return unresolved(WHY_HELD_NO_SEAT);
            }
            let wait = match pending {
                Some(p) if p.kind == Kind::Join && !p.ended => IN_FLIGHT_MS,
                Some(p) if p.kind == Kind::Join => SETTLE_MS,
                _ => 0.0,
            };
            if age_ms < wait {
                return unresolved(WHY_TOO_EARLY);
            }
            if facts.seat == Tri::NotApplicable && pending.is_some_and(|p| !p.absent_seen) {
                return unresolved(WHY_CONFIRMING);
            }
            Verdict::NotSeated
        }
        _ => unresolved(WHY_DISAGREE),
    }
}

/// What one table lookup says for the reconciliation.
struct TableRead {
    /// `Some(Some(stack))`: we are in the table's list; `Some(None)`: we
    /// are not, or the table does not exist (any more); `None`: the table
    /// could not be read.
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

async fn read_table(table_id: &str, me: &str) -> TableRead {
    match table_service::get_table(table_id).await {
        Ok(Some(snapshot)) => TableRead {
            listed: Some(snapshot.players.iter().find(|player| player.id == me).map(|player| player.chips)),
            live_seat: Some(has_live_seat(&snapshot)),
        },
        // No such table (any more): nobody is seated at it.
        Ok(None) => TableRead { listed: Some(None), live_seat: Some(true) },
        Err(error) if api::error_status(&error) == Some(404) => TableRead { listed: Some(None), live_seat: Some(true) },
        Err(_) => TableRead { listed: None, live_seat: None },
    }
}

/// Read table, seat and wallet (reads only). The table comes first: it
/// says whether the live seat can be asked for at all.
pub async fn read_facts(table_id: &str) -> Facts {
    let me = player_id().unwrap_or_default();
    let mut retry_after = None;
    let table = read_table(table_id, &me).await;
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
    Facts { seat, listed: table.listed, wallet, retry_after }
}

/// One reconciliation of `table_id`: read, decide, and clear the record
/// when the result is definite. Sends no join and no leave.
pub async fn reconcile(table_id: &str) -> Verdict {
    // (A wallet figure from before the request would only mislead.)
    auth_service::forget_wallet();
    let facts = read_facts(table_id).await;
    let pending = unresolved(table_id);
    let age = pending.as_ref().map_or(f64::MAX, |pending| now() - pending.started_at);
    let verdict = decide(&facts, pending.as_ref(), age);
    if matches!(verdict, Verdict::Unresolved { why, .. } if why == WHY_CONFIRMING) {
        // The first of the two reads that must agree.
        let mut entries = load();
        if let Some(entry) = entries.iter_mut().find(|entry| entry.table_id == table_id) {
            entry.absent_seen = true;
            store(entries);
        }
    }
    if !matches!(verdict, Verdict::Unresolved { .. }) {
        clear(table_id);
        if verdict == Verdict::NotSeated {
            matchmaking_service::forget_funded_seat(table_id);
        }
        api::notify(api::WALLET_EVENT);
    }
    verdict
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
    let mut tries = 0;
    loop {
        let verdict = reconcile(table_id).await;
        let Verdict::Unresolved { facts, .. } = &verdict else { return verdict };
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
    /// Definitely not seated; nothing was taken. `error`: the refusal.
    Refused(PokerError),
    /// Not sent: a buy-in may not start now.
    Held(Hold),
    /// No definite result after the automatic reads. No buy-in was or
    /// will be resent; `reconcile` can be asked again.
    Unresolved { facts: Facts, why: &'static str },
}

/// Buy in at a cash table: the ONE place that posts the join. One call is
/// one player action and sends at most one request; a lost answer is
/// settled by reading, never by sending again.
pub async fn join(table_id: &str, buy_in: i64, password: Option<&str>) -> JoinEnd {
    if let Err(hold) = may_buy_in(table_id) {
        return JoinEnd::Held(hold);
    }
    begin_fresh(table_id, Kind::Join, buy_in).await;
    let body = match password.filter(|password| !password.is_empty()) {
        Some(password) => json!({ "buyIn": buy_in, "password": password }),
        None => json!({ "buyIn": buy_in }),
    };
    let result: Result<Value, PokerError> = api::post(&format!("/api/tables/{}/join", table_id), &body, Auth::Bearer).await;
    let answer = match &result {
        Ok(_) => Answer::Done,
        Err(error) => sort_error(error),
    };
    match (answer, result) {
        (Answer::Done, Ok(data)) => {
            clear(table_id);
            table_service::remember_table(table_id);
            auth_service::forget_wallet();
            JoinEnd::Seated { stack: data.get("chipCount").and_then(Value::as_i64), by_answer: true }
        }
        (Answer::Refused, Err(error)) => {
            clear(table_id);
            JoinEnd::Refused(error)
        }
        (answer, result) => {
            mark_ended(table_id);
            match settle(table_id).await {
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
pub const NOT_TAKEN_TEXT: &str = "The buy-in did not go through: the server has no seat for you here and holds none of your chips for one. Nothing was taken. You can buy in again.";

/// How a leave (cash-out) ended.
#[derive(Debug)]
pub enum LeaveEnd {
    /// The seat is gone and the chips are released. `returned`: the stack
    /// the server said it paid back, when its own answer arrived.
    Left { returned: Option<i64> },
    /// Definitely still seated; the server refused (`error`).
    Refused(PokerError),
    /// The reads show the seat is still ours (the leave did not arrive).
    /// Nothing was resent: the player decides.
    StillSeated { stack: i64 },
    /// Not confirmed after the automatic reads; nothing was resent.
    Unresolved { facts: Facts, why: &'static str },
}

/// Leave a cash table: sends the leave once. A lost answer, or a 409 "not
/// at table", is confirmed by reading the seat and the wallet before
/// anything says the chips are back.
pub async fn leave(table_id: &str) -> LeaveEnd {
    begin_fresh(table_id, Kind::Leave, 0).await;
    let result = table_service::post_leave(table_id).await;
    let answer = match &result {
        Ok(_) => Answer::Done,
        Err(error) => sort_error(error),
    };
    match (answer, result) {
        (Answer::Done, Ok(data)) => {
            clear(table_id);
            table_service::forget_table(table_id);
            matchmaking_service::forget_funded_seat(table_id);
            auth_service::forget_wallet();
            LeaveEnd::Left { returned: data.get("cashedOut").and_then(Value::as_i64) }
        }
        (Answer::Refused, Err(error)) => {
            clear(table_id);
            LeaveEnd::Refused(error)
        }
        (_, _) => {
            mark_ended(table_id);
            settle_leave(table_id).await
        }
    }
}

/// Settle an unconfirmed leave by reading (no leave is sent).
pub async fn settle_leave(table_id: &str) -> LeaveEnd {
    match settle(table_id).await {
        Verdict::NotSeated => {
            table_service::forget_table(table_id);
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
        Pending { table_id: "t1".into(), kind, amount, started_at: 0.0, attempt_id: "a".into(), held_before, ended, absent_seen: false }
    }

    fn facts(seat: Tri, listed: Option<Option<i64>>, wallet: Option<(i64, i64)>) -> Facts {
        Facts { seat, listed, wallet, retry_after: None }
    }

    fn why(verdict: Verdict) -> &'static str {
        match verdict {
            Verdict::Unresolved { why, .. } => why,
            other => panic!("expected unresolved, got {:?}", other),
        }
    }

    const LATE: f64 = 60_000.0;

    #[test]
    fn only_a_definite_answer_is_taken_as_one() {
        assert_eq!(sort_answer(Some(200), false), Answer::Done);
        // Refusals that say nothing was changed.
        for status in [400, 401, 403, 404, 429] {
            assert_eq!(sort_answer(Some(status), false), Answer::Refused, "{}", status);
        }
        assert_eq!(sort_answer(Some(409), true), Answer::Refused); // TEAM_FULL, SEAT_CHANGED
        assert_eq!(sort_answer(Some(503), true), Answer::Refused); // MAINTENANCE
        // "Already seated" / "Player not at table" come as an uncoded 409:
        // the seat is read, the message is not trusted.
        assert_eq!(sort_answer(Some(409), false), Answer::Check);
        // A bare 500 may hide a seat that was taken; no answer at all.
        assert_eq!(sort_answer(Some(500), false), Answer::Unknown);
        assert_eq!(sort_answer(Some(502), false), Answer::Unknown);
        assert_eq!(sort_answer(None, false), Answer::Unknown);
    }

    #[test]
    fn a_seat_with_its_chips_held_is_seated() {
        let join = pending(Kind::Join, 300, Some(0), true);
        let verdict = decide(&facts(Tri::Yes, Some(Some(300)), Some((9_700, 300))), Some(&join), 100.0);
        assert_eq!(verdict, Verdict::Seated { stack: 300, asked: Some(300) });
        // The stack is the server's, also when play has moved it since.
        let verdict = decide(&facts(Tri::Yes, Some(Some(285)), Some((9_700, 300))), Some(&join), LATE);
        assert_eq!(verdict, Verdict::Seated { stack: 285, asked: Some(300) });
        // Without a record (a page opened on a seat we hold): the same.
        assert_eq!(decide(&facts(Tri::Yes, Some(Some(300)), Some((9_700, 300))), None, f64::MAX), Verdict::Seated { stack: 300, asked: None });
    }

    #[test]
    fn a_seat_without_chips_held_stays_unresolved() {
        let join = pending(Kind::Join, 300, Some(0), true);
        assert_eq!(why(decide(&facts(Tri::Yes, Some(Some(300)), Some((10_000, 0))), Some(&join), LATE)), WHY_NOT_HELD);
    }

    #[test]
    fn reads_that_disagree_stay_unresolved() {
        let join = pending(Kind::Join, 300, Some(0), true);
        // Seat says yes, the table does not list us (or was not read).
        assert_eq!(why(decide(&facts(Tri::Yes, Some(None), Some((9_700, 300))), Some(&join), LATE)), WHY_DISAGREE);
        assert_eq!(why(decide(&facts(Tri::Yes, None, Some((9_700, 300))), Some(&join), LATE)), WHY_DISAGREE);
        // Seat says no, the table lists us (or was not read).
        assert_eq!(why(decide(&facts(Tri::No, Some(Some(300)), Some((9_700, 300))), Some(&join), LATE)), WHY_DISAGREE);
        assert_eq!(why(decide(&facts(Tri::No, None, Some((10_000, 0))), Some(&join), LATE)), WHY_DISAGREE);
    }

    #[test]
    fn no_seat_and_nothing_held_is_not_seated_once_the_request_had_time() {
        let join = pending(Kind::Join, 300, Some(0), true);
        let clean = facts(Tri::No, Some(None), Some((10_000, 0)));
        assert_eq!(why(decide(&clean, Some(&join), 500.0)), WHY_TOO_EARLY);
        assert_eq!(decide(&clean, Some(&join), SETTLE_MS), Verdict::NotSeated);
        // Nobody saw the request end (reload, other tab): wait longer.
        let flying = pending(Kind::Join, 300, Some(0), false);
        assert_eq!(why(decide(&clean, Some(&flying), 5_000.0)), WHY_TOO_EARLY);
        assert_eq!(decide(&clean, Some(&flying), IN_FLIGHT_MS), Verdict::NotSeated);
        // No record at all: nothing to wait for.
        assert_eq!(decide(&clean, None, f64::MAX), Verdict::NotSeated);
    }

    #[test]
    fn chips_held_elsewhere_do_not_block_but_new_ones_do() {
        // 500 were held for another seat before the join: back to that
        // figure means this join took nothing.
        let join = pending(Kind::Join, 300, Some(500), true);
        assert_eq!(decide(&facts(Tri::No, Some(None), Some((9_500, 500))), Some(&join), LATE), Verdict::NotSeated);
        // More held than before and no seat: absent but chips pending.
        assert_eq!(why(decide(&facts(Tri::No, Some(None), Some((9_200, 800))), Some(&join), LATE)), WHY_HELD_NO_SEAT);
        // No figure from before: anything held is unexplained.
        let blind = pending(Kind::Join, 300, None, true);
        assert_eq!(why(decide(&facts(Tri::No, Some(None), Some((9_700, 300))), Some(&blind), LATE)), WHY_HELD_NO_SEAT);
        assert_eq!(decide(&facts(Tri::No, Some(None), Some((10_000, 0))), Some(&blind), LATE), Verdict::NotSeated);
    }

    #[test]
    fn an_unknown_seat_or_wallet_stays_unresolved() {
        let join = pending(Kind::Join, 300, Some(0), true);
        assert_eq!(why(decide(&facts(Tri::Unknown, Some(Some(300)), Some((9_700, 300))), Some(&join), LATE)), WHY_SEAT_UNKNOWN);
        assert_eq!(why(decide(&facts(Tri::Unknown, Some(None), Some((10_000, 0))), Some(&join), LATE)), WHY_SEAT_UNKNOWN);
        assert_eq!(why(decide(&facts(Tri::Yes, Some(Some(300)), None), Some(&join), LATE)), WHY_WALLET_UNKNOWN);
        assert_eq!(why(decide(&facts(Tri::No, Some(None), None), Some(&join), LATE)), WHY_WALLET_UNKNOWN);
        assert_eq!(why(decide(&facts(Tri::Unknown, None, None), Some(&join), LATE)), WHY_SEAT_UNKNOWN);
    }

    #[test]
    fn a_leave_is_confirmed_by_the_seat_and_the_released_chips() {
        // 300 were held (this seat) before the leave.
        let leave = pending(Kind::Leave, 0, Some(300), true);
        assert_eq!(decide(&facts(Tri::No, Some(None), Some((10_000, 0))), Some(&leave), 100.0), Verdict::NotSeated);
        // Seat gone but the chips still held: not "chips returned" yet.
        assert_eq!(why(decide(&facts(Tri::No, Some(None), Some((9_700, 300))), Some(&leave), LATE)), WHY_HELD_NO_SEAT);
        // Another seat's 500 stay held; this seat's 300 were released.
        let two = pending(Kind::Leave, 0, Some(800), true);
        assert_eq!(decide(&facts(Tri::No, Some(None), Some((9_500, 500))), Some(&two), LATE), Verdict::NotSeated);
        // The leave never arrived: still seated, and nothing is resent.
        assert_eq!(decide(&facts(Tri::Yes, Some(Some(300)), Some((9_700, 300))), Some(&leave), LATE), Verdict::Seated { stack: 300, asked: None });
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
    fn another_accounts_record_is_not_ours() {
        let book = Book { player: "p1".into(), entries: vec![pending(Kind::Join, 300, None, false)] };
        assert_eq!(entries_for(Some(book.clone()), Some("p1")).len(), 1);
        assert!(entries_for(Some(book.clone()), Some("p2")).is_empty());
        assert!(entries_for(Some(book), None).is_empty());
        assert!(entries_for(None, Some("p1")).is_empty());
    }

    #[test]
    fn the_record_holds_nothing_secret() {
        let text = serde_json::to_string(&pending(Kind::Join, 300, Some(0), false)).unwrap();
        for word in ["password", "token", "key", "card"] {
            assert!(!text.contains(word), "{}", text);
        }
    }

    #[test]
    fn automatic_reads_are_few_and_wait_as_the_server_asks() {
        assert_eq!(reread_delay(0, None), Some(1_500));
        assert_eq!(reread_delay(2, None), Some(6_000));
        assert_eq!(reread_delay(3, None), None);
        assert_eq!(reread_delay(0, Some(10)), Some(10_000));
        assert_eq!(reread_delay(1, Some(600)), Some(60_000));
    }

    #[test]
    fn what_is_known_is_said_in_plain_words() {
        let text = facts(Tri::No, Some(None), Some((9_700, 300))).text();
        assert_eq!(text, "Seat: the server lists no seat of yours at this table. Wallet: 9700 chips to spend, 300 chips held for seats and entries.");
        assert!(facts(Tri::Unknown, None, None).text().contains("could not say"));
        assert!(facts(Tri::Unknown, None, None).text().contains("Wallet: could not be read"));
    }
    // -- Tables without a live-seat answer (private, club, community) --

    const NA: Tri = Tri::NotApplicable;

    #[test]
    fn without_a_live_seat_the_tables_list_and_the_held_chips_say_seated() {
        let join = pending(Kind::Join, 100, Some(0), true);
        assert_eq!(decide(&facts(NA, Some(Some(100)), Some((9_900, 100))), Some(&join), 100.0), Verdict::Seated { stack: 100, asked: Some(100) });
        assert_eq!(decide(&facts(NA, Some(Some(100)), Some((9_900, 100))), None, f64::MAX), Verdict::Seated { stack: 100, asked: None });
        // Listed, but nothing held for it.
        assert_eq!(why(decide(&facts(NA, Some(Some(100)), Some((10_000, 0))), Some(&join), LATE)), WHY_NOT_HELD);
    }

    #[test]
    fn without_a_live_seat_not_listed_needs_a_second_read() {
        let mut join = pending(Kind::Join, 100, Some(0), true);
        let clean = facts(NA, Some(None), Some((10_000, 0)));
        // Too early: the request may still arrive.
        assert_eq!(why(decide(&clean, Some(&join), 500.0)), WHY_TOO_EARLY);
        // First read after the settle time: not believed yet.
        assert_eq!(why(decide(&clean, Some(&join), SETTLE_MS)), WHY_CONFIRMING);
        // The second read agrees.
        join.absent_seen = true;
        assert_eq!(decide(&clean, Some(&join), SETTLE_MS + 1_500.0), Verdict::NotSeated);
        // Nothing was in doubt (no record): one read is enough.
        assert_eq!(decide(&clean, None, f64::MAX), Verdict::NotSeated);
    }

    #[test]
    fn without_a_live_seat_anything_else_stays_unresolved() {
        let mut join = pending(Kind::Join, 100, Some(0), true);
        join.absent_seen = true;
        // Not listed, but more chips held than before the join.
        assert_eq!(why(decide(&facts(NA, Some(None), Some((9_900, 100))), Some(&join), LATE)), WHY_HELD_NO_SEAT);
        // The table could not be read: "absent" is never assumed.
        assert_eq!(why(decide(&facts(NA, None, Some((10_000, 0))), Some(&join), LATE)), WHY_TABLE_UNKNOWN);
        assert_eq!(why(decide(&facts(NA, None, Some((9_900, 100))), Some(&join), LATE)), WHY_TABLE_UNKNOWN);
        // The wallet could not be read.
        assert_eq!(why(decide(&facts(NA, Some(Some(100)), None), Some(&join), LATE)), WHY_WALLET_UNKNOWN);
        assert_eq!(why(decide(&facts(NA, Some(None), None), Some(&join), LATE)), WHY_WALLET_UNKNOWN);
    }

    #[test]
    fn without_a_live_seat_a_leave_is_confirmed_the_same_way() {
        let mut leave = pending(Kind::Leave, 0, Some(100), true);
        let gone = facts(NA, Some(None), Some((10_000, 0)));
        assert_eq!(why(decide(&gone, Some(&leave), 100.0)), WHY_CONFIRMING);
        leave.absent_seen = true;
        assert_eq!(decide(&gone, Some(&leave), 1_600.0), Verdict::NotSeated);
        // Not listed, chips still held: not "chips returned".
        assert_eq!(why(decide(&facts(NA, Some(None), Some((9_900, 100))), Some(&leave), LATE)), WHY_HELD_NO_SEAT);
        // Still listed: the leave never arrived.
        assert_eq!(decide(&facts(NA, Some(Some(100)), Some((9_900, 100))), Some(&leave), LATE), Verdict::Seated { stack: 100, asked: None });
    }

    #[test]
    fn only_a_public_cash_table_has_a_live_seat() {
        use crate::services::protocol::TableSnapshot;
        let table = |extra: &str| -> TableSnapshot {
            serde_json::from_str(&format!(r#"{{"tableId":"t1","config":{{"id":"t1","name":"n","gameType":"texas_holdem","bettingStructure":"no_limit","gameFormat":"cash","maxPlayers":6,"minBuyIn":100,"maxBuyIn":1000,"smallBlind":5,"bigBlind":10{}}},"players":[]{}}}"#, extra, "")).unwrap()
        };
        assert!(has_live_seat(&table("")));
        assert!(!has_live_seat(&table(r#","isPrivate":true"#)));
        assert!(!has_live_seat(&table(r#","requiresPassword":true"#)));
        let mut club = table("");
        club.club_id = Some("c1".into());
        assert!(!has_live_seat(&club));
        let mut community = table("");
        community.community_id = Some("g1".into());
        assert!(!has_live_seat(&community));
    }

}
