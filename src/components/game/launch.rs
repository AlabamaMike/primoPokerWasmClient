//! Phase 7 at the table: the socket's refusals, the launch controls
//! (maintenance, freeze, capacity, features), seat priority and the move
//! of a lone player to a busier table. The decisions are plain functions
//! here so they can be tested without a browser; `mod.rs` acts on them.
//!
//! Money rules this file keeps: a refused or unanswered funding step is
//! never repeated by the page; while the server's last funding attempt is
//! unresolved no new buy-in can be started; a seat that matchmaking funded
//! is never bought into a second time.

use std::cell::RefCell;

use gloo_timers::callback::Timeout;
use yew::prelude::*;
use yew_router::scope_ext::RouterScopeExt;

use super::{now, Away, ClubGone, GameMsg, GamePage, SatOut, Stage, Stand};
use crate::services::matchmaking_service::{self, Blocked, LastMatch, MatchState};
use crate::services::protocol::Refusal;
use crate::services::{api, auth_service, status_service, table_service};
use crate::types::{AppRoute, PokerError};

/// What the page does about a refusal. None of them connects again by
/// itself without a check in between.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NextStep {
    /// Ask the server whether the sign-in still holds (this renews the
    /// tokens when it can), then connect once more or go to the sign-in page.
    CheckSignIn,
    /// The session is over: clear it and go to the sign-in page.
    SignIn,
    /// Show that the table cannot be opened; no connection, no lookup loop.
    TableGone,
    /// Show the finished event through one lookup; no connection.
    EventOver,
}

pub(crate) fn next_step(refusal: Refusal) -> NextStep {
    match refusal {
        Refusal::AuthRequired | Refusal::TokenExpired => NextStep::CheckSignIn,
        Refusal::SessionRevoked => NextStep::SignIn,
        Refusal::TableUnavailable => NextStep::TableGone,
        Refusal::TournamentClosed => NextStep::EventOver,
    }
}

/// One plain sentence for the table's own log or notice.
pub(crate) fn refusal_text(refusal: Refusal) -> &'static str {
    match refusal {
        Refusal::AuthRequired => "The table did not accept your sign-in. Checking it with the server before connecting again.",
        Refusal::TokenExpired => "Your session ran out. Renewing it before connecting again.",
        Refusal::SessionRevoked => "This session was signed out (from here, another device or a password change). Sign in again to continue.",
        Refusal::TableUnavailable => "This table cannot be opened: it does not exist, or it is not open to you.",
        Refusal::TournamentClosed => "This tournament is over, so its tables are closed.",
    }
}

/// What a close without the frame before it calls for (the frame was
/// lost): `Some` when the code alone asks for a check before any new
/// connection. 4001 and 4003 are about the sign-in; a bare 4000 is about
/// the table and is answered by looking the table up again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Revalidate {
    SignIn,
    Table,
}

pub(crate) fn revalidate_for(code: u16) -> Option<Revalidate> {
    match code {
        4001 | 4003 => Some(Revalidate::SignIn),
        4000 => Some(Revalidate::Table),
        _ => None,
    }
}

/// What the player was doing when the table answered with a gate code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Asked {
    /// Sitting down or buying in.
    Seat,
    /// Buying more chips at a seat, or sitting back down.
    Rebuy,
    /// Sending a chat line.
    Chat,
}

pub(crate) const SEAT_HELD_TEXT: &str = "This seat is held for a player who was waiting for it, so you cannot take it right now. No chips were taken. Join the waitlist for this table from the lobby to be offered the next free seat.";

/// The sentence for a gate code, or `None` when `code` is not one. For
/// `MAINTENANCE` the server's own text is the staff's message and is added
/// when it says more than the shared sentence.
pub(crate) fn gate_text(code: &str, asked: Asked, server_message: &str) -> Option<String> {
    let shared = match code {
        "SEAT_HELD" => return Some(SEAT_HELD_TEXT.to_string()),
        "FEATURE_DISABLED" if asked == Asked::Chat => status_service::Feature::Chat.off_text(),
        "FEATURE_DISABLED" => "This is switched off for now. No chips were taken.",
        _ => status_service::explain(code)?,
    };
    let said = server_message.trim();
    let generic = ["", "maintenance", "table is settling for maintenance"];
    if code == "MAINTENANCE" && !generic.contains(&said.to_ascii_lowercase().as_str()) {
        return Some(format!("{} The staff's note: \"{}\"", shared, said));
    }
    if code == "MAINTENANCE" && said.eq_ignore_ascii_case("table is settling for maintenance") {
        return Some(format!("{} This table is settling its seats for the maintenance, so nobody can sit down here until it is over.", shared));
    }
    if code == "FINANCIAL_FREEZE" && asked != Asked::Chat {
        return Some(format!("{} Nothing was taken for this {}.", shared, if asked == Asked::Rebuy { "rebuy" } else { "buy-in" }));
    }
    Some(shared.to_string())
}

/// Why a NEW buy-in or rebuy cannot be started now, from what is known
/// without asking the server: active maintenance, the freeze, or a funding
/// attempt whose result is not known yet (that one must be resolved by
/// reading status, tables and wallet, never by paying again).
pub(crate) fn funding_hold_from(launch: Option<&'static str>, blocked: Option<&Blocked>) -> Option<String> {
    if let Some(text) = launch {
        return Some(text.to_string());
    }
    blocked.map(|blocked| match blocked {
        Blocked::UnresolvedAttempt(_) => "An earlier Quick Seat of yours has no definite answer yet. Until it has, no new buy-in can be started, so that you are never charged twice. Check your seats and wallet in the lobby.".to_string(),
        Blocked::UnresolvedMatch(_) => "The server is still settling your last seat request. Until it has, no new buy-in can be started, so that you are never charged twice.".to_string(),
    })
}

pub(crate) fn funding_hold() -> Option<String> {
    let blocked = matchmaking_service::funding_block(
        matchmaking_service::unresolved_attempt().as_ref(),
        matchmaking_service::status().as_ref(),
    );
    funding_hold_from(status_service::funding_blocked(), blocked.as_ref())
}

// ---------------------------------------------------------------------------
// The move of a lone player to a busier table (cash consolidation).
// ---------------------------------------------------------------------------

/// Where the page stands with a move away from this table.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum MoveState {
    /// Seated, or away for a reason of our own.
    Idle,
    /// The table released our seat without our asking. `checks`: how often
    /// the server's record has been read for it. `known`: the id of the
    /// last funding attempt known before the seat was released.
    Released { checks: u8, known: Option<String> },
    /// The move is known: the page is going to the destination.
    Going { table_id: String },
}

/// What the server's record (`lastMatch`) says about a seat released here.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum MoveVerdict {
    /// Moved: the seat and the stack are at `table_id`.
    Go { table_id: String, seat_index: Option<u32>, chips: Option<u64> },
    /// The move is recorded but not finished or its result is unknown: read
    /// again; no buy-in meanwhile.
    Unsettled,
    /// The move ended without a seat after this one was released: the
    /// chips are in the wallet.
    Failed { code: Option<String> },
    /// Nothing recorded for this table: the seat was released for another
    /// reason (a long disconnection, maintenance).
    NotAMove,
}

/// Read the server's last funding attempt for a seat released at `source`.
/// An attempt already known before the release (`known`) is an older one.
pub(crate) fn verdict(source: &str, known: Option<&str>, last: Option<&LastMatch>) -> MoveVerdict {
    let Some(last) = last else { return MoveVerdict::NotAMove };
    if last.source_table_id.as_deref() != Some(source) || known == Some(last.id.as_str()) {
        return MoveVerdict::NotAMove;
    }
    match last.state {
        MatchState::Seated if !last.table_id.is_empty() => {
            MoveVerdict::Go { table_id: last.table_id.clone(), seat_index: last.seat_index, chips: last.buy_in }
        }
        MatchState::Cancelled | MatchState::Failed => MoveVerdict::Failed { code: last.code.clone() },
        _ => MoveVerdict::Unsettled,
    }
}

/// How often the record is read for an unsettled move before the page
/// stops asking by itself (the player can ask again).
pub(crate) const MOVE_CHECKS: u8 = 8;

/// What to do next about a released seat.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum MoveStep {
    /// Go to the destination table and connect there.
    Go { table_id: String, seat_index: Option<u32>, chips: Option<u64> },
    /// Read the record again in a moment.
    ReadAgain,
    /// Stop reading; say the move is unresolved and keep funding closed.
    GiveUp,
    /// Say the move did not complete and the chips are in the wallet.
    Failed { code: Option<String> },
    /// Not a move: treat as an ordinary lost seat.
    Ordinary,
    /// Nothing to do (not waiting on a move).
    Nothing,
}

/// The `table_moved` frame arrived on this (the source) table's socket.
/// It is acted on in any state but `Going`: the frame is the server saying
/// where the seat is.
pub(crate) fn on_frame(state: &MoveState, here: &str, source: &str, table_id: &str, seat_index: Option<i64>) -> (MoveState, MoveStep) {
    let foreign = !source.is_empty() && source != here;
    if matches!(state, MoveState::Going { .. }) || foreign || table_id.is_empty() || table_id == here {
        return (state.clone(), MoveStep::Nothing);
    }
    (
        MoveState::Going { table_id: table_id.to_string() },
        MoveStep::Go { table_id: table_id.to_string(), seat_index: seat_index.and_then(|seat| u32::try_from(seat).ok()), chips: None },
    )
}

/// The server's record was read (or could not be: `read_ok` false).
pub(crate) fn on_record(state: &MoveState, here: &str, read_ok: bool, last: Option<&LastMatch>) -> (MoveState, MoveStep) {
    let MoveState::Released { checks, known } = state else { return (state.clone(), MoveStep::Nothing) };
    let checks = checks.saturating_add(1);
    let again = |checks: u8| {
        if checks >= MOVE_CHECKS {
            (MoveState::Released { checks, known: known.clone() }, MoveStep::GiveUp)
        } else {
            (MoveState::Released { checks, known: known.clone() }, MoveStep::ReadAgain)
        }
    };
    if !read_ok {
        return again(checks);
    }
    match verdict(here, known.as_deref(), last) {
        MoveVerdict::Go { table_id, seat_index, chips } => {
            (MoveState::Going { table_id: table_id.clone() }, MoveStep::Go { table_id, seat_index, chips })
        }
        MoveVerdict::Unsettled => again(checks),
        MoveVerdict::Failed { code } => (MoveState::Idle, MoveStep::Failed { code }),
        // The record is written a moment after the seat is released: one
        // more reading before the seat counts as simply lost.
        MoveVerdict::NotAMove if checks < 2 => (MoveState::Released { checks, known: known.clone() }, MoveStep::ReadAgain),
        MoveVerdict::NotAMove => (MoveState::Idle, MoveStep::Ordinary),
    }
}

/// What the destination page says on arrival.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Arrival {
    pub table_id: String,
    pub source_name: String,
    pub seat_index: Option<u32>,
    pub chips: Option<u64>,
}

impl Arrival {
    pub fn text(&self) -> String {
        let from = if self.source_name.is_empty() { "your earlier table".to_string() } else { format!("\"{}\"", self.source_name) };
        let stack = match self.chips {
            Some(chips) => format!("Your seat and your {} chips came with you", chips),
            None => "Your seat and your chips came with you".to_string(),
        };
        format!(
            "You were moved here from {}: you were alone there and had allowed a move to a busier table. {}; nothing more was taken from your wallet and there is no new buy-in.",
            from, stack
        )
    }
}

thread_local! {
    /// The move the page is in the middle of, for the destination page to
    /// say on arrival. In memory only: never in a URL or in storage.
    static ARRIVAL: RefCell<Option<Arrival>> = const { RefCell::new(None) };
}

pub(crate) fn leave_arrival(arrival: Arrival) {
    ARRIVAL.with(|kept| *kept.borrow_mut() = Some(arrival));
}

/// The note for `table_id`, once.
pub(crate) fn take_arrival(table_id: &str) -> Option<Arrival> {
    ARRIVAL.with(|kept| {
        let mut kept = kept.borrow_mut();
        if kept.as_ref().is_some_and(|arrival| arrival.table_id == table_id) {
            kept.take()
        } else {
            None
        }
    })
}

/// What to do before the buy-in form once the live seat has been read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SeatStep {
    /// A funded seat is ours here but the table lookup did not show it.
    Reload,
    /// Unknown, or the read failed: read again.
    Retry,
    /// Still unknown after `SEAT_TRIES`: no buy-in is offered; the player
    /// can ask again.
    Hold,
    /// No seat here: offer the form (never send it).
    Offer { refresh_wallet: bool },
}

/// Reads of the live seat before the form is held back.
pub(crate) const SEAT_TRIES: u8 = 3;
pub(crate) const SEAT_UNKNOWN_TEXT: &str = "The server could not say whether you already have a seat at this table, so no buy-in is offered yet. Nothing was taken from your wallet.";

/// `read`: the live seat's state; `Err(true)` when the server has no
/// live-seat answer for this table at all (an older server, a table that
/// matchmaking does not cover), `Err(false)` when the read failed.
pub(crate) fn seat_step(read: Result<matchmaking_service::SeatState, bool>, reloads: u8, tries: u8) -> SeatStep {
    use matchmaking_service::SeatState;
    match read {
        Ok(SeatState::Absent) => SeatStep::Offer { refresh_wallet: true },
        Ok(state) if state.funded() => {
            if reloads < 2 {
                SeatStep::Reload
            } else {
                // The table has the last word (a join for a seat we hold
                // is answered "Already seated", never charged twice).
                SeatStep::Offer { refresh_wallet: false }
            }
        }
        Err(true) => SeatStep::Offer { refresh_wallet: false },
        Ok(_) | Err(false) => {
            if tries + 1 < SEAT_TRIES {
                SeatStep::Retry
            } else {
                SeatStep::Hold
            }
        }
    }
}

/// How long a seat without a connection is kept, as the server said.
pub(crate) fn deadline_text(state: matchmaking_service::SeatState, seconds_left: Option<u64>) -> Option<String> {
    use matchmaking_service::SeatState;
    let seconds = seconds_left?;
    let clock = matchmaking_service::clock(seconds);
    match state {
        SeatState::Disconnected => Some(format!("Your seat is kept for {} more while this page reconnects. After that the table gives it up and your chips go back to your wallet.", clock)),
        SeatState::AwaitingArrival => Some(format!("Your seat here is held for {} more until this page connects.", clock)),
        SeatState::Seated => Some(format!("Without a connection your seat is kept for {} more. After that the table gives it up and your chips go back to your wallet.", clock)),
        SeatState::Absent | SeatState::Unknown => None,
    }
}

pub(crate) const MOVE_FAILED_TEXT: &str = "A move to a busier table did not complete after your seat here was released. Your chips went back to your wallet: check the balance before buying in again.";
pub(crate) const MOVE_UNSETTLED_TEXT: &str = "Your seat here was released for a move to a busier table, and the server has not said yet where you are seated. Do not buy in again: your chips are either at the new table or back in your wallet.";

/// How far the page is with reading the seat's consent from the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConsentRead {
    /// Not answered yet.
    Reading,
    /// The server answered (the value is in the matchmaking service).
    Read,
    /// The read failed; the last known value stays.
    Failed,
}

/// The consent control's state line. `known` is the server's value for
/// this seat (set on any device) once it has been read.
pub(crate) fn consent_hint(known: Option<bool>, read: ConsentRead) -> &'static str {
    match (known, read) {
        (Some(true), _) => "On. When you are alone here between hands, the server may move your seat and whole stack to a busier table with the same game, blinds and buy-in range. Nothing is taken from your wallet for it.",
        (Some(false), _) => "Off. You stay at this table even when you are alone.",
        (None, ConsentRead::Reading) => "Reading your setting for this seat...",
        (None, ConsentRead::Failed) => "Your setting for this seat could not be read just now, so it is shown as off. Tick or untick it to set it for certain.",
        (None, ConsentRead::Read) => "The server has no setting for you at this table yet (it takes a moment after sitting down). Shown as off.",
    }
}


// ---------------------------------------------------------------------------
// The table page acting on the above.
// ---------------------------------------------------------------------------

impl GamePage {
    /// A public cash table: the only kind matchmaking seats and moves.
    pub(super) fn is_public_cash(&self) -> bool {
        self.club.is_none() && !self.is_tournament() && self.config.as_ref().is_some_and(|config| !config.is_private)
    }

    /// A seat released here without our asking may be a move (unless the
    /// player said no to moves in this session).
    pub(super) fn can_be_moved(&self) -> bool {
        self.is_public_cash()
            && matchmaking_service::supported()
            && matchmaking_service::consolidation(&self.room) != Some(false)
    }

    /// The consent control is offered where the server accepts it: at a
    /// public cash table, to a seated player.
    pub(super) fn can_consent(&self) -> bool {
        self.stage == Stage::Live
            && self.is_public_cash()
            && matchmaking_service::supported()
            && !self.replaced
            && self.sat_out.is_none()
            && self.me().is_some()
    }

    /// Why a buy-in cannot start while a move is unresolved.
    pub(super) fn move_hold(&self) -> Option<String> {
        self.sat_out
            .filter(|away| matches!(away.why, Away::Moving | Away::MoveUnsettled))
            .map(|_| MOVE_UNSETTLED_TEXT.to_string())
    }

    /// The table we were moved to from here, when the page was not there
    /// to see it (a reload): the server's record names it and the seat
    /// there is still ours.
    pub(super) fn moved_away(&self) -> Option<String> {
        let destination = self.move_destination()?;
        // The record of the move alone is not a seat: the live seat at
        // the destination must say it is still ours.
        matchmaking_service::seat_at(&destination).is_some_and(|read| read.seat.state.funded()).then_some(destination)
    }

    /// Where the server's record says we were moved to from this table.
    fn move_destination(&self) -> Option<String> {
        let last = matchmaking_service::last_match()?;
        (last.state == MatchState::Seated && last.source_table_id.as_deref() == Some(self.room.as_str())).then_some(last.table_id)
    }

    /// The table refused this connection or ended the session. Acted on at
    /// once, without waiting for the close; nothing here connects again
    /// without a check in between.
    pub(super) fn refused(&mut self, ctx: &Context<Self>, refusal: Refusal, from_frame: bool) -> bool {
        self.refusal = from_frame.then_some(refusal);
        self.retry = None;
        self.socket = None;
        self.connected = false;
        self.verified = false;
        self.drop_pending_action();
        self.clear_stand();
        match next_step(refusal) {
            NextStep::CheckSignIn => self.check_sign_in(ctx, refusal_text(refusal)),
            NextStep::SignIn => {
                self.halted = true;
                self.confirm_leave = false;
                if auth_service::is_signed_in() {
                    // Clears the session and leaves the reason for the
                    // sign-in page.
                    api::socket_refused("Session expired");
                }
                Self::go_to_login(ctx);
                true
            }
            NextStep::TableGone => {
                self.halted = true;
                table_service::forget_table(&self.room);
                matchmaking_service::forget_funded_seat(&self.room);
                if self.members_only() {
                    self.end_club(ClubGone::Unavailable);
                } else {
                    self.stage = Stage::NotFound;
                }
                true
            }
            NextStep::EventOver => {
                // One lookup shows the final result; the sockets of a
                // finished event take no connection.
                self.event_closed = true;
                self.system(refusal_text(refusal));
                self.load_table(ctx);
                true
            }
        }
    }

    /// Ask the server whether the sign-in still holds (renewing the tokens
    /// when it can) before any new connection; twice without a table state
    /// in between is the end of it.
    pub(super) fn check_sign_in(&mut self, ctx: &Context<Self>, why: &str) -> bool {
        self.retry = None;
        self.session_rechecks += 1;
        if self.session_rechecks > 2 {
            self.halted = true;
            self.error = Some("The table keeps refusing this connection over your sign-in. It will not reconnect by itself: sign out and in again to continue.".to_string());
            return true;
        }
        self.system(why.to_string());
        let link = ctx.link().clone();
        wasm_bindgen_futures::spawn_local(async move {
            let result = match auth_service::refresh_stored_user().await {
                Ok(_) => Some(true),
                Err(PokerError::AuthenticationError(_)) => Some(false),
                Err(_) if !auth_service::is_signed_in() => Some(false),
                Err(_) => None,
            };
            link.send_message(GameMsg::CredentialsChecked(result));
        });
        true
    }

    /// The table answered what we just asked for with a gate code. Nothing
    /// is sent again: the player decides when to try.
    pub(super) fn gated(&mut self, code: &str, message: &str) {
        let _ = status_service::rejected(code);
        if let Some(Stand::Joining { chips, .. }) = self.stand {
            // Standing with our chips: the form to sit down stays.
            self.stand = None;
            self.sat_out = Some(SatOut { chips, seat: None, why: Away::SatOut { cashed_out: false } });
            self.rebuy_input = self.buy_in_for(chips).to_string();
            self.action_error = gate_text(code, Asked::Rebuy, message);
            self.action_error_at = now();
        } else if !self.chat_unsent.is_empty() && matches!(code, "FEATURE_DISABLED" | "MAINTENANCE") {
            // The refusal does not name chat; a line of ours was waiting.
            let text = gate_text(code, Asked::Chat, message).unwrap_or_default();
            self.restore_unsent_chat();
            self.announce = format!("{} Your message was not sent.", text);
            self.chat_gate = Some(text);
        } else {
            self.action_error = gate_text(code, Asked::Seat, message);
            self.action_error_at = now();
        }
    }

    /// Read the seat's consent from the server: once the own seat is seen,
    /// after a reconnect, and (a second later, once) after a matchmaking
    /// event. Never per render, and not twice within a second.
    pub(super) fn read_consent(&mut self, ctx: &Context<Self>) {
        self.consent_timer = None;
        if !self.can_consent() || now() - self.consent_read_at < 1_000.0 {
            return;
        }
        self.consent_read_at = now();
        self.consent_wanted = false;
        let table_id = self.room.clone();
        let link = ctx.link().clone();
        wasm_bindgen_futures::spawn_local(async move {
            let read = matchmaking_service::read_consolidation(&table_id).await.is_ok();
            link.send_message(GameMsg::ConsentRead(table_id, read));
        });
    }

    /// Ask for our live seat at this table (`currentSeat`). A read only.
    pub(super) fn read_seat(&self, ctx: &Context<Self>) {
        self.read_seat_at(ctx, self.room.clone());
    }

    fn read_seat_at(&self, ctx: &Context<Self>, table_id: String) {
        let link = ctx.link().clone();
        wasm_bindgen_futures::spawn_local(async move {
            let read = matchmaking_service::read_seat(&table_id)
                .await
                .map_err(|error| matches!(error.kind, matchmaking_service::MatchErrorKind::Unsupported));
            link.send_message(GameMsg::SeatRead(read.map(Box::new)));
        });
    }

    /// The live seat was read (or could not be).
    pub(super) fn seat_read(&mut self, ctx: &Context<Self>, read: Result<Box<matchmaking_service::SeatRead>, bool>) -> bool {
        let state = read.as_ref().map(|read| read.seat.state).map_err(|unsupported| *unsupported);
        if self.seat_check {
            // Before the buy-in form: do we hold a funded seat here already?
            if self.stage != Stage::BuyIn {
                self.seat_check = false;
                return true;
            }
            let step = if self.destination_asked.take().is_some() {
                // The answer about the table we were moved to (whatever
                // it is, `moved_away` reads it): the check here is done.
                SeatStep::Offer { refresh_wallet: true }
            } else {
                seat_step(state, self.seat_reloads, self.seat_tries)
            };
            if let (SeatStep::Offer { .. }, Some(destination)) = (step, self.move_destination()) {
                if matchmaking_service::seat_at(&destination).is_none() && !std::mem::replace(&mut self.destination_read, true) {
                    // No seat here, and the record says we were moved from
                    // here: ask whether the seat over there is still ours
                    // before any buy-in is offered at this table.
                    self.destination_asked = Some(destination.clone());
                    self.read_seat_at(ctx, destination);
                    return true;
                }
            }
            match step {
                SeatStep::Reload => {
                    // The server says the seat is ours and the table did
                    // not show it: look the table up again first.
                    self.seat_reloads += 1;
                    self.reconnect_in(ctx, 900);
                }
                SeatStep::Retry => {
                    self.seat_tries += 1;
                    let link = ctx.link().clone();
                    self.seat_timer = Some(Timeout::new(1_500, move || link.send_message(GameMsg::ReadSeat)));
                }
                SeatStep::Hold => {
                    self.seat_check = false;
                    self.seat_hold = true;
                }
                SeatStep::Offer { refresh_wallet } => {
                    if refresh_wallet {
                        // No funded seat here: whatever was at a table is
                        // back in the wallet. Show it as it is now.
                        auth_service::forget_wallet();
                    }
                    matchmaking_service::forget_funded_seat(&self.room);
                    self.seat_reloads = SEAT_CHECK_DONE;
                    self.seat_tries = 0;
                    self.seat_check = false;
                    self.seat_hold = false;
                }
            }
            return true;
        }
        if self.stage == Stage::Live && !self.connected && self.sat_out.is_none() {
            // Seated and not connected: how long the seat is kept.
            match read {
                Ok(read) if read.seat.state == matchmaking_service::SeatState::Absent => {
                    // The table gave the seat up; show the table as it is.
                    self.seat_now = None;
                    auth_service::forget_wallet();
                    self.load_table(ctx);
                }
                Ok(read) => self.seat_now = Some(*read),
                Err(_) => {}
            }
            return true;
        }
        false
    }

    /// While seated without a connection: the seat's deadline, in words.
    pub(super) fn seat_deadline_text(&self) -> Option<String> {
        let read = self.seat_now.as_ref().filter(|_| !self.connected && self.stage == Stage::Live)?;
        deadline_text(read.seat.state, read.seconds_left(js_sys::Date::now()))
    }

    pub(super) fn read_match(&self, ctx: &Context<Self>) {
        let link = ctx.link().clone();
        wasm_bindgen_futures::spawn_local(async move {
            // A read only: it never funds a seat.
            let read = matchmaking_service::refresh().await.is_ok();
            link.send_message(GameMsg::MatchRead(read));
        });
    }

    pub(super) fn move_check_in(&mut self, ctx: &Context<Self>, delay: u32) {
        let link = ctx.link().clone();
        self.move_timer = Some(Timeout::new(delay, move || link.send_message(GameMsg::MoveCheck)));
    }

    /// The matchmaking record was read.
    pub(super) fn match_read(&mut self, ctx: &Context<Self>, read: bool) -> bool {
        if self.seat_check {
            // The live seat (`seat_read`) decides before the buy-in form;
            // the record of the last match alone never does.
            return false;
        }
        let last = matchmaking_service::last_match();
        let (state, step) = on_record(&self.move_state, &self.room, read, last.as_ref());
        self.move_state = state;
        self.move_step(ctx, step)
    }

    pub(super) fn move_step(&mut self, ctx: &Context<Self>, step: MoveStep) -> bool {
        let set_why = |page: &mut Self, why: Away| {
            if let Some(away) = &mut page.sat_out {
                away.why = why;
            }
        };
        match step {
            MoveStep::Nothing => return false,
            MoveStep::ReadAgain => self.move_check_in(ctx, 3_000),
            MoveStep::GiveUp => set_why(self, Away::MoveUnsettled),
            MoveStep::Failed { .. } => {
                set_why(self, Away::MoveFailed);
                auth_service::forget_wallet();
                self.system(MOVE_FAILED_TEXT);
            }
            MoveStep::Ordinary => {
                let draining = status_service::maintenance().is_some_and(|window| window.active);
                set_why(self, if draining { Away::Maintenance } else { Away::Removed });
                self.system("You were not moved to another table: the server gave up your seat here");
            }
            MoveStep::Go { table_id, seat_index, chips } => {
                self.move_timer = None;
                leave_arrival(Arrival {
                    table_id: table_id.clone(),
                    source_name: self.config.as_ref().map(|config| config.name.clone()).unwrap_or_default(),
                    seat_index,
                    chips,
                });
                matchmaking_service::forget_funded_seat(&self.room);
                auth_service::forget_wallet();
                // Nothing of this table is left to give up or reconnect to.
                self.socket = None;
                self.connected = false;
                self.retry = None;
                self.sat_out = None;
                self.stage = Stage::Loading;
                match ctx.link().navigator() {
                    Some(navigator) => navigator.replace(&AppRoute::Game { room_id: table_id }),
                    None => self.error = Some("You were moved to a busier table. Open it from the lobby's list of your seats.".to_string()),
                }
            }
        }
        true
    }
}

/// `seat_reloads` once the check before the buy-in form is over.
pub(super) const SEAT_CHECK_DONE: u8 = u8::MAX;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_live_seat_decides_what_comes_before_the_buy_in_form() {
        use matchmaking_service::SeatState;
        assert_eq!(seat_step(Ok(SeatState::Absent), 0, 0), SeatStep::Offer { refresh_wallet: true });
        for state in [SeatState::AwaitingArrival, SeatState::Seated, SeatState::Disconnected] {
            assert_eq!(seat_step(Ok(state), 0, 0), SeatStep::Reload);
            assert_eq!(seat_step(Ok(state), 1, 0), SeatStep::Reload);
            assert_eq!(seat_step(Ok(state), 2, 0), SeatStep::Offer { refresh_wallet: false });
        }
        // Unknown or a failed read: read again, then hold the form back.
        for read in [Ok(SeatState::Unknown), Err(false)] {
            assert_eq!(seat_step(read, 0, 0), SeatStep::Retry);
            assert_eq!(seat_step(read, 0, 1), SeatStep::Retry);
            assert_eq!(seat_step(read, 0, 2), SeatStep::Hold);
        }
        // A server without the live seat: as before, the table decides.
        assert_eq!(seat_step(Err(true), 0, 0), SeatStep::Offer { refresh_wallet: false });
        assert!(SEAT_UNKNOWN_TEXT.contains("no buy-in is offered") && !SEAT_UNKNOWN_TEXT.contains('$'));
    }

    #[test]
    fn a_seat_without_a_connection_says_how_long_it_is_kept() {
        use matchmaking_service::SeatState;
        assert!(deadline_text(SeatState::Disconnected, Some(27)).unwrap().contains("while this page reconnects"));
        assert!(deadline_text(SeatState::Seated, Some(118)).unwrap().contains("Without a connection"));
        assert!(deadline_text(SeatState::AwaitingArrival, Some(30)).unwrap().contains("until this page connects"));
        assert_eq!(deadline_text(SeatState::Seated, None), None);
        assert_eq!(deadline_text(SeatState::Absent, Some(5)), None);
    }

    fn record(state: MatchState, source: Option<&str>, table: &str, id: &str) -> LastMatch {
        LastMatch {
            id: id.to_string(),
            table_id: table.to_string(),
            source_table_id: source.map(str::to_string),
            created_at: 1_798_641_739_951.0,
            state,
            seat_index: Some(1),
            buy_in: Some(500),
            code: None,
            message: None,
        }
    }

    #[test]
    fn each_refusal_has_its_own_sentence_and_step() {
        let all = [Refusal::AuthRequired, Refusal::TableUnavailable, Refusal::TournamentClosed, Refusal::SessionRevoked, Refusal::TokenExpired];
        let texts: std::collections::HashSet<&str> = all.iter().map(|refusal| refusal_text(*refusal)).collect();
        assert_eq!(texts.len(), all.len());
        assert_eq!(next_step(Refusal::AuthRequired), NextStep::CheckSignIn);
        assert_eq!(next_step(Refusal::TokenExpired), NextStep::CheckSignIn);
        assert_eq!(next_step(Refusal::SessionRevoked), NextStep::SignIn);
        assert_eq!(next_step(Refusal::TableUnavailable), NextStep::TableGone);
        assert_eq!(next_step(Refusal::TournamentClosed), NextStep::EventOver);
    }

    #[test]
    fn a_close_without_its_frame_is_checked_before_any_reconnect() {
        assert_eq!(revalidate_for(4001), Some(Revalidate::SignIn));
        assert_eq!(revalidate_for(4003), Some(Revalidate::SignIn));
        assert_eq!(revalidate_for(4000), Some(Revalidate::Table));
        assert_eq!(revalidate_for(1006), None);
        assert_eq!(revalidate_for(1000), None);
    }

    #[test]
    fn gate_codes_have_plain_sentences() {
        for code in crate::services::protocol::GATE_CODES {
            for asked in [Asked::Seat, Asked::Rebuy, Asked::Chat] {
                let text = gate_text(code, asked, "").unwrap_or_else(|| panic!("{}", code));
                assert!(!text.contains('$') && !text.contains(code), "{}", text);
            }
        }
        assert_eq!(gate_text("SEAT_HELD", Asked::Seat, "A waiting player has priority").as_deref(), Some(SEAT_HELD_TEXT));
        assert!(SEAT_HELD_TEXT.contains("waitlist"));
        assert!(gate_text("FEATURE_DISABLED", Asked::Chat, "chat is disabled").unwrap().starts_with("Chat is switched off"));
        assert!(gate_text("FINANCIAL_FREEZE", Asked::Rebuy, "Financial operations are suspended").unwrap().ends_with("Nothing was taken for this rebuy."));
        assert!(gate_text("PLAYER_CAPACITY", Asked::Seat, "Concurrent player limit reached").unwrap().contains("No chips were taken"));
        // The staff's own message is passed on; the table's stock answers are not repeated.
        assert!(gate_text("MAINTENANCE", Asked::Seat, "Database upgrade until 14:00 UTC").unwrap().ends_with("The staff's note: \"Database upgrade until 14:00 UTC\""));
        assert!(gate_text("MAINTENANCE", Asked::Seat, "Table is settling for maintenance").unwrap().contains("settling its seats"));
        assert_eq!(gate_text("NOT_YOUR_TURN", Asked::Seat, ""), None);
    }

    #[test]
    fn an_unresolved_attempt_closes_new_funding() {
        assert_eq!(funding_hold_from(None, None), None);
        assert_eq!(funding_hold_from(Some("frozen"), None).as_deref(), Some("frozen"));
        let pending = Blocked::UnresolvedMatch(record(MatchState::Pending, None, "t", "a"));
        let text = funding_hold_from(None, Some(&pending)).unwrap();
        assert!(text.contains("no new buy-in"));
        // The launch reason comes first.
        assert_eq!(funding_hold_from(Some("frozen"), Some(&pending)).as_deref(), Some("frozen"));
    }

    #[test]
    fn the_record_is_read_for_this_table_only() {
        let seated = record(MatchState::Seated, Some("src"), "dst", "m1");
        assert_eq!(verdict("src", None, Some(&seated)), MoveVerdict::Go { table_id: "dst".into(), seat_index: Some(1), chips: Some(500) });
        // Another table's move, an ordinary Quick Seat, an attempt known before the release, no record.
        assert_eq!(verdict("other", None, Some(&seated)), MoveVerdict::NotAMove);
        assert_eq!(verdict("src", None, Some(&record(MatchState::Seated, None, "src", "m1"))), MoveVerdict::NotAMove);
        assert_eq!(verdict("src", Some("m1"), Some(&seated)), MoveVerdict::NotAMove);
        assert_eq!(verdict("src", None, None), MoveVerdict::NotAMove);
        for state in [MatchState::Pending, MatchState::Unknown, MatchState::Other("later".to_string())] {
            assert_eq!(verdict("src", None, Some(&record(state, Some("src"), "dst", "m1"))), MoveVerdict::Unsettled);
        }
        for state in [MatchState::Cancelled, MatchState::Failed] {
            assert_eq!(verdict("src", None, Some(&record(state, Some("src"), "dst", "m1"))), MoveVerdict::Failed { code: None });
        }
    }

    #[test]
    fn the_move_frame_sends_the_page_to_the_destination_once() {
        // As on staging: `player_stood_up`, a table state without us, then `table_moved`.
        let released = MoveState::Released { checks: 0, known: None };
        let (state, step) = on_frame(&released, "src", "src", "dst", Some(1));
        assert_eq!(state, MoveState::Going { table_id: "dst".into() });
        assert_eq!(step, MoveStep::Go { table_id: "dst".into(), seat_index: Some(1), chips: None });
        // A second frame (another socket of ours, a replay) does nothing.
        assert_eq!(on_frame(&state, "src", "src", "dst", Some(1)), (state.clone(), MoveStep::Nothing));
        // The frame before the page noticed the lost seat is acted on too.
        assert_eq!(on_frame(&MoveState::Idle, "src", "src", "dst", None).1, MoveStep::Go { table_id: "dst".into(), seat_index: None, chips: None });
        // A frame about another table, or naming this one, is not a move from here.
        assert_eq!(on_frame(&released, "src", "elsewhere", "dst", Some(1)).1, MoveStep::Nothing);
        assert_eq!(on_frame(&released, "src", "src", "src", Some(1)).1, MoveStep::Nothing);
        assert_eq!(on_frame(&released, "src", "src", "", Some(1)).1, MoveStep::Nothing);
    }

    #[test]
    fn a_missed_frame_is_recovered_from_the_record() {
        let released = MoveState::Released { checks: 0, known: Some("old".into()) };
        // The record is not written yet: read once more, then an ordinary lost seat.
        let (state, step) = on_record(&released, "src", true, None);
        assert_eq!(step, MoveStep::ReadAgain);
        assert_eq!(on_record(&state, "src", true, None), (MoveState::Idle, MoveStep::Ordinary));
        // The older attempt does not count as this move.
        let old = record(MatchState::Seated, Some("src"), "dst", "old");
        assert_eq!(on_record(&state, "src", true, Some(&old)).1, MoveStep::Ordinary);
        // Seated elsewhere: go.
        let seated = record(MatchState::Seated, Some("src"), "dst", "m2");
        let (state, step) = on_record(&released, "src", true, Some(&seated));
        assert_eq!(state, MoveState::Going { table_id: "dst".into() });
        assert_eq!(step, MoveStep::Go { table_id: "dst".into(), seat_index: Some(1), chips: Some(500) });
        // Once going, later readings change nothing.
        assert_eq!(on_record(&state, "src", true, Some(&seated)).1, MoveStep::Nothing);
        assert_eq!(on_record(&MoveState::Idle, "src", true, Some(&seated)).1, MoveStep::Nothing);
    }

    #[test]
    fn an_unsettled_move_is_read_again_a_few_times_and_never_paid_for() {
        let pending = record(MatchState::Pending, Some("src"), "dst", "m2");
        let mut state = MoveState::Released { checks: 0, known: None };
        let mut reads = 0;
        loop {
            // A failed reading counts like an unsettled one.
            let (next, step) = on_record(&state, "src", reads % 2 == 0, Some(&pending));
            reads += 1;
            state = next;
            match step {
                MoveStep::ReadAgain => continue,
                MoveStep::GiveUp => break,
                other => panic!("{:?}", other),
            }
        }
        assert_eq!(reads, MOVE_CHECKS as usize);
        assert!(matches!(state, MoveState::Released { .. }));
        // The player asks again and the server has settled it meanwhile.
        let failed = LastMatch { code: Some("SEAT_CHANGED".into()), ..record(MatchState::Failed, Some("src"), "dst", "m2") };
        assert_eq!(on_record(&state, "src", true, Some(&failed)), (MoveState::Idle, MoveStep::Failed { code: Some("SEAT_CHANGED".into()) }));
        assert!(MOVE_FAILED_TEXT.contains("wallet") && MOVE_UNSETTLED_TEXT.contains("Do not buy in again"));
    }

    #[test]
    fn the_arrival_note_is_said_once_at_the_destination() {
        leave_arrival(Arrival { table_id: "dst".into(), source_name: "pt mv source".into(), seat_index: Some(1), chips: Some(500) });
        assert_eq!(take_arrival("other"), None);
        let note = take_arrival("dst").expect("the note");
        assert!(note.text().contains("\"pt mv source\"") && note.text().contains("500 chips") && note.text().contains("no new buy-in"));
        assert!(!note.text().contains('$'));
        assert_eq!(take_arrival("dst"), None);
    }

    #[test]
    fn unknown_consent_is_shown_as_off_and_says_so() {
        for read in [ConsentRead::Reading, ConsentRead::Read, ConsentRead::Failed] {
            assert!(consent_hint(Some(true), read).starts_with("On."));
            assert!(consent_hint(Some(false), read).starts_with("Off."));
        }
        assert!(consent_hint(None, ConsentRead::Reading).starts_with("Reading"));
        assert!(consent_hint(None, ConsentRead::Failed).contains("could not be read") && consent_hint(None, ConsentRead::Failed).contains("shown as off"));
        assert!(consent_hint(None, ConsentRead::Read).ends_with("Shown as off."));
    }
}
