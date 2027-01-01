// The table page's side of `seat_reconcile`: every cash buy-in and leave of
// this page goes through it, and a result that is not definite is settled
// by reading the seat, the table and the wallet. Nothing here sends a
// second buy-in, leave or action.
use yew::prelude::*;
use yew_router::prelude::*;

use super::{join_error, launch, GameMsg, GamePage, Stage};
use crate::services::seat_reconcile::{self, JoinEnd, Kind, LeaveEnd, Verdict};
use crate::types::AppRoute;

/// Said when a buy-in whose answer was lost turns out to have landed.
pub(crate) fn went_through_text(stack: i64, asked: Option<i64>) -> String {
    match asked {
        Some(asked) if asked != stack => format!(
            "Your buy-in went through: the server shows you seated with {} chips (you asked for {}). No second buy-in was sent.",
            stack, asked
        ),
        _ => format!("Your buy-in went through: the server shows you seated with {} chips. No second buy-in was sent.", stack),
    }
}

pub(crate) const LEFT_CONFIRMED_TEXT: &str = "You have left your seat. The server confirms it: the seat is gone and no chips are held for it, so your stack is back in your wallet.";
pub(crate) const STILL_SEATED_TEXT: &str = "You are still seated: the server did not record your request to leave. Nothing was sent again; leave again if you still want to.";
pub(crate) const LEAVE_UNCONFIRMED_TEXT: &str = "Leaving is not confirmed yet. The request was sent once and is not sent again until the server's record is clear.";
pub(crate) const CHECKING_TEXT: &str = "Checking with the server whether your last request went through: your seat, the table and your wallet are being read. No buy-in can be started meanwhile, and nothing is sent again.";
pub(crate) const CUT_OFF_TEXT: &str = "The connection closed before the table answered your last request. It is not sent again; the server's record is being read.";

impl GamePage {
    /// A request of this page is on its way: its own answer decides.
    fn own_request_in_flight(&self) -> bool {
        self.stage == Stage::Joining || self.rest_joining || self.rest_rebuy || self.leave_sent || self.stand.is_some()
    }

    /// No buy-in can be started: a result is being read or is not known.
    pub(super) fn buy_in_closed(&self) -> bool {
        self.join_checking || self.join_doubt.is_some()
    }

    /// Settle what the server holds for us here, by reading (a few times,
    /// spaced). Sends no join and no leave.
    pub(super) fn settle_seat(&mut self, ctx: &Context<Self>) {
        if std::mem::replace(&mut self.join_checking, true) {
            return;
        }
        self.join_doubt = None;
        self.settling = seat_reconcile::unresolved(&self.room).map(|pending| pending.kind);
        let table_id = self.room.clone();
        let link = ctx.link().clone();
        wasm_bindgen_futures::spawn_local(async move {
            let verdict = seat_reconcile::settle(&table_id).await;
            link.send_message(GameMsg::SeatSettled(Box::new(verdict)));
        });
    }

    /// "Check again": one more read, asked for by the player.
    pub(super) fn check_seat_once(&mut self, ctx: &Context<Self>) {
        if std::mem::replace(&mut self.join_checking, true) {
            return;
        }
        self.settling = seat_reconcile::unresolved(&self.room).map(|pending| pending.kind).or(self.settling);
        let table_id = self.room.clone();
        let link = ctx.link().clone();
        wasm_bindgen_futures::spawn_local(async move {
            let verdict = seat_reconcile::reconcile(&table_id).await;
            link.send_message(GameMsg::SeatSettled(Box::new(verdict)));
        });
    }

    /// One buy-in for one press of the player: at most one request.
    pub(super) fn start_join(&self, ctx: &Context<Self>, amount: i64, asked: launch::Asked) {
        let table_id = self.room.clone();
        let link = ctx.link().clone();
        let password = self.password.clone();
        wasm_bindgen_futures::spawn_local(async move {
            let end = seat_reconcile::join(&table_id, amount, Some(&password)).await;
            link.send_message(GameMsg::JoinEnded(Box::new(end), asked == launch::Asked::Rebuy));
        });
    }

    /// Back to where a buy-in can be offered (nothing is offered while a
    /// result is open; see `buy_in_closed`).
    fn join_not_done(&mut self) {
        self.rest_joining = false;
        self.rest_rebuy = false;
        if self.stage == Stage::Joining {
            self.stage = Stage::BuyIn;
        }
    }

    pub(super) fn join_ended(&mut self, ctx: &Context<Self>, end: JoinEnd, asked: launch::Asked) -> bool {
        match end {
            JoinEnd::Seated { stack, by_answer } => {
                if !by_answer {
                    self.system(went_through_text(stack.unwrap_or(0), None));
                }
                ctx.link().send_message(GameMsg::Joined(Ok(())));
            }
            JoinEnd::Refused(error) => ctx.link().send_message(GameMsg::Joined(Err(join_error(error, asked)))),
            JoinEnd::Held(seat_reconcile::Hold::Unresolved(_)) | JoinEnd::Held(seat_reconcile::Hold::SeatFunded) => {
                // Not sent. Whether the seat is ours already is read.
                self.join_not_done();
                self.settle_seat(ctx);
            }
            JoinEnd::Held(hold) => ctx.link().send_message(GameMsg::Joined(Err(hold.text()))),
            JoinEnd::Unresolved { facts, why } => {
                self.join_not_done();
                self.settling = Some(Kind::Join);
                self.join_doubt = Some((facts, why));
            }
        }
        true
    }

    pub(super) fn seat_settled(&mut self, ctx: &Context<Self>, verdict: Verdict) -> bool {
        self.join_checking = false;
        let kind = self.settling;
        match verdict {
            Verdict::Seated { stack, asked } => {
                self.join_doubt = None;
                self.settling = None;
                let away = self.stage == Stage::BuyIn || self.sat_out.is_some();
                if kind == Some(Kind::Leave) {
                    self.note_seat(STILL_SEATED_TEXT);
                } else if away && kind == Some(Kind::Join) {
                    self.system(went_through_text(stack, asked));
                }
                if away {
                    // The seat is ours: to the table, with no buy-in.
                    ctx.link().send_message(GameMsg::Joined(Ok(())));
                }
            }
            Verdict::NotSeated => {
                self.join_doubt = None;
                self.settling = None;
                // (The reads just said so: the earlier "could not say" is over.)
                self.seat_hold = false;
                match kind {
                    Some(Kind::Join) => self.note_seat(seat_reconcile::NOT_TAKEN_TEXT),
                    Some(Kind::Leave) => self.note_seat(LEFT_CONFIRMED_TEXT),
                    None => {}
                }
                if self.stage == Stage::Live && self.sat_out.is_none() && !self.leaving {
                    // The page still shows a seat the server no longer has.
                    self.load_table(ctx);
                }
            }
            Verdict::Unresolved { facts, why } => self.join_doubt = Some((facts, why)),
        }
        true
    }

    /// A sentence about the seat, where the player is looking.
    fn note_seat(&mut self, text: &str) {
        if self.stage == Stage::BuyIn {
            self.error = Some(text.to_string());
        } else {
            self.action_error = Some(text.to_string());
            self.action_error_at = super::now();
        }
        self.announce = text.to_string();
        self.system(text);
    }

    /// The unresolved record changed (here or in another tab).
    pub(super) fn unresolved_changed(&mut self, ctx: &Context<Self>) -> bool {
        if self.own_request_in_flight() || self.is_tournament() {
            return false;
        }
        if seat_reconcile::unresolved(&self.room).is_some() {
            if self.join_checking || self.join_doubt.is_some() {
                return false;
            }
            self.settle_seat(ctx);
            return true;
        }
        if self.join_doubt.take().is_some() && !self.join_checking {
            // Settled elsewhere (another tab): show the table as it is.
            self.settling = None;
            self.load_table(ctx);
            return true;
        }
        false
    }

    /// After a table lookup: a request of an earlier page (a reload) or of
    /// another tab may be open for this table.
    pub(super) fn settle_if_unresolved(&mut self, ctx: &Context<Self>) {
        if !self.own_request_in_flight() && !self.is_tournament() && seat_reconcile::unresolved(&self.room).is_some() {
            self.settle_seat(ctx);
        }
    }

    /// The table socket closed with a stand-up or a socket buy-in still
    /// unanswered: it is never sent again; the record is read after the
    /// table has been looked up.
    pub(super) fn request_cut_off(&mut self) {
        if self.stand.is_some() && seat_reconcile::unresolved(&self.room).is_some() {
            seat_reconcile::unanswered(&self.room);
            self.system(CUT_OFF_TEXT);
        }
    }

    pub(super) fn leave_ended(&mut self, ctx: &Context<Self>, end: LeaveEnd) -> bool {
        let text = match end {
            LeaveEnd::Left { .. } => {
                ctx.link().send_message(GameMsg::Left);
                return false;
            }
            LeaveEnd::Refused(error) => format!("You are still seated: the server refused the leave ({}).", super::error_text(error)),
            LeaveEnd::StillSeated { .. } => STILL_SEATED_TEXT.to_string(),
            LeaveEnd::Unresolved { facts, why } => {
                self.settling = Some(Kind::Leave);
                self.join_doubt = Some((facts, why));
                LEAVE_UNCONFIRMED_TEXT.to_string()
            }
        };
        // Still here: the page goes on, with a fresh connection (the old
        // one was silenced for the leave).
        self.leave_sent = false;
        self.leaving = false;
        self.confirm_leave = false;
        self.socket = None;
        self.connected = false;
        self.error = Some(text);
        self.load_table(ctx);
        true
    }

    /// The notice for a result that is being read or is not known.
    pub(super) fn view_join_doubt(&self, ctx: &Context<Self>) -> Html {
        if let Some((facts, why)) = &self.join_doubt {
            let title = if self.settling == Some(Kind::Leave) {
                "Leaving this table is not confirmed."
            } else {
                "Your buy-in has no definite result yet."
            };
            return html! {
                <div class="pp-gate pp-join-doubt" role="alert" data-gate="join-unresolved">
                    <p><strong>{title}</strong>{" The request was sent once and is not sent again. No new buy-in can be started here until the server's record is clear, so that you are never charged twice."}</p>
                    <p data-testid="join-why">{*why}</p>
                    <p data-testid="join-facts">{facts.text()}</p>
                    <div class="pp-notice-actions">
                        <button type="button" class="pp-btn subtle" disabled={self.join_checking}
                            onclick={ctx.link().callback(|_| GameMsg::CheckJoin)}>
                            { if self.join_checking { "Checking..." } else { "Check again" } }
                        </button>
                        <Link<AppRoute> to={AppRoute::Support} classes="pp-btn subtle">{"Contact support"}</Link<AppRoute>>
                    </div>
                </div>
            };
        }
        if self.join_checking {
            return html! { <p class="pp-note pp-join-doubt" role="status" data-gate="join-checking">{CHECKING_TEXT}</p> };
        }
        html! {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_texts_promise_no_second_request_and_use_no_currency_sign() {
        for text in [
            went_through_text(300, Some(300)),
            went_through_text(285, Some(300)),
            LEFT_CONFIRMED_TEXT.to_string(),
            STILL_SEATED_TEXT.to_string(),
            LEAVE_UNCONFIRMED_TEXT.to_string(),
            CHECKING_TEXT.to_string(),
            CUT_OFF_TEXT.to_string(),
            seat_reconcile::NOT_TAKEN_TEXT.to_string(),
        ] {
            assert!(!text.contains('$'), "{}", text);
        }
        assert_eq!(went_through_text(300, Some(300)), "Your buy-in went through: the server shows you seated with 300 chips. No second buy-in was sent.");
        assert!(went_through_text(285, Some(300)).contains("(you asked for 300)"));
        assert!(STILL_SEATED_TEXT.contains("Nothing was sent again"));
        assert!(CUT_OFF_TEXT.contains("not sent again"));
    }
}
