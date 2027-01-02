use yew::prelude::*;

use super::controls::{focus_node, input_value};
use super::lobby_data::{self, format_chips, format_stakes};
use crate::services::seat_reconcile::{self, Hold, JoinEnd, Verdict};
use crate::types::{AppRoute, GameRoom};
use yew_router::prelude::Link;

#[derive(Properties, PartialEq)]
pub struct PrivateJoinModalProps {
    pub room: GameRoom,
    /// `i64::MAX` when the wallet could not be read.
    pub bankroll: i64,
    /// Filled in for the player who has just created the table.
    #[prop_or_default]
    pub password: String,
    pub on_close: Callback<()>,
    /// The seat was taken; carries the table id.
    pub on_joined: Callback<String>,
}

pub enum PrivateJoinMsg {
    Password(String),
    BuyIn(String),
    Submit,
    Joined,
    Failed(String),
    /// The join (or a check) ended without a definite result: what is known.
    Unsettled(String),
    /// The player asks for one more read. Sends no buy-in.
    CheckAgain,
    Checked(Verdict),
    /// The unresolved record changed (this tab or another).
    RecordChanged,
    /// The join was not sent (a hold applies).
    NotSent,
    Close,
}

/// Password and buy-in for a private table. The lobby takes the seat itself
/// because the table page's buy-in form does not send a password.
pub struct PrivateJoinModal {
    password: String,
    buy_in: String,
    busy: bool,
    submitted: bool,
    error: Option<String>,
    /// What the last reads said about an unresolved join at this table.
    known: Option<String>,
    checking: bool,
    _record: Option<gloo_events::EventListener>,
    first_input: NodeRef,
    close_button: NodeRef,
    submit_button: NodeRef,
    cancel_button: NodeRef,
    check_button: NodeRef,
    /// The dialog's heading: focusable by script only, for the states in
    /// which no control of the dialog is enabled.
    heading: NodeRef,
    /// The focus state the last render put focus for.
    focus_state: Option<FocusState>,
}

/// Which controls of the dialog can take focus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusState {
    /// The form is usable.
    Form,
    /// A join is being sent: nothing is enabled.
    Sending,
    /// A hold with an enabled "Check again".
    HoldCheck,
    /// A hold without one (being checked, a funded seat, a freeze...).
    Hold,
}

/// Where focus goes, and where the two sentinels wrap to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusTarget {
    Heading,
    FirstInput,
    Check,
    Close,
    Cancel,
    Submit,
}

/// `(on entering the state, first control, last control)`: only controls
/// that are enabled in that state, so that focus never lands on a disabled
/// one and never leaves the dialog at a sentinel.
pub fn focus_plan(state: FocusState) -> (FocusTarget, FocusTarget, FocusTarget) {
    match state {
        FocusState::Form => (FocusTarget::FirstInput, FocusTarget::Close, FocusTarget::Submit),
        FocusState::Sending => (FocusTarget::Heading, FocusTarget::Heading, FocusTarget::Heading),
        FocusState::HoldCheck => (FocusTarget::Check, FocusTarget::Close, FocusTarget::Cancel),
        FocusState::Hold => (FocusTarget::Heading, FocusTarget::Close, FocusTarget::Cancel),
    }
}

/// The focus state from what the dialog shows.
pub fn focus_state(sending: bool, hold: bool, can_check: bool) -> FocusState {
    match (sending, hold, can_check) {
        (true, _, _) => FocusState::Sending,
        (false, true, true) => FocusState::HoldCheck,
        (false, true, false) => FocusState::Hold,
        (false, false, _) => FocusState::Form,
    }
}

fn hold_word(hold: &Hold) -> &'static str {
    match hold {
        Hold::Unresolved(_) => "unresolved",
        Hold::Matchmaking(_) => "matchmaking",
        Hold::SeatFunded => "funded",
        Hold::Launch(_) => "launch",
    }
}

impl PrivateJoinModal {
    fn current_focus_state(&self, ctx: &Context<Self>) -> FocusState {
        let hold = seat_reconcile::may_buy_in(&ctx.props().room.id).err().filter(|_| !self.busy);
        let can_check = matches!(hold, Some(Hold::Unresolved(_))) && !self.checking;
        focus_state(self.busy, hold.is_some(), can_check)
    }

    fn node(&self, target: FocusTarget) -> &NodeRef {
        match target {
            FocusTarget::Heading => &self.heading,
            FocusTarget::FirstInput => &self.first_input,
            FocusTarget::Check => &self.check_button,
            FocusTarget::Close => &self.close_button,
            FocusTarget::Cancel => &self.cancel_button,
            FocusTarget::Submit => &self.submit_button,
        }
    }

    fn buy_in_error(&self, room: &GameRoom, bankroll: i64) -> Option<String> {
        match self.buy_in.trim().replace(',', "").parse::<i64>() {
            Err(_) => Some("Enter a whole number of chips".to_string()),
            Ok(amount) if amount < room.min_buy_in || amount > room.max_buy_in => Some(format!(
                "Between {} and {} chips",
                format_chips(room.min_buy_in),
                format_chips(room.max_buy_in)
            )),
            Ok(amount) if amount > bankroll => Some(format!(
                "Your bankroll is {} chips",
                format_chips(bankroll)
            )),
            Ok(_) => None,
        }
    }
}

impl Component for PrivateJoinModal {
    type Message = PrivateJoinMsg;
    type Properties = PrivateJoinModalProps;

    fn create(ctx: &Context<Self>) -> Self {
        Self {
            password: ctx.props().password.clone(),
            buy_in: ctx.props().room.min_buy_in.to_string(),
            busy: false,
            submitted: false,
            error: None,
            known: None,
            // A join left unresolved earlier (a reload, another tab) is
            // settled by reading as soon as the dialog opens.
            checking: {
                let unresolved = seat_reconcile::unresolved(&ctx.props().room.id).is_some();
                if unresolved {
                    let table_id = ctx.props().room.id.clone();
                    let link = ctx.link().clone();
                    wasm_bindgen_futures::spawn_local(async move {
                        link.send_message(PrivateJoinMsg::Checked(seat_reconcile::settle(&table_id).await));
                    });
                }
                unresolved
            },
            _record: web_sys::window().map(|window| {
                let link = ctx.link().clone();
                gloo_events::EventListener::new(&window, seat_reconcile::CHANGED_EVENT, move |_| link.send_message(PrivateJoinMsg::RecordChanged))
            }),
            first_input: NodeRef::default(),
            close_button: NodeRef::default(),
            submit_button: NodeRef::default(),
            cancel_button: NodeRef::default(),
            check_button: NodeRef::default(),
            heading: NodeRef::default(),
            focus_state: None,
        }
    }

    fn rendered(&mut self, ctx: &Context<Self>, _first_render: bool) {
        // Focus moves only when the set of enabled controls changed (also
        // on the first render): to a control that is enabled now.
        let state = self.current_focus_state(ctx);
        if self.focus_state != Some(state) {
            self.focus_state = Some(state);
            focus_node(self.node(focus_plan(state).0));
        }
    }

    fn update(&mut self, ctx: &Context<Self>, msg: Self::Message) -> bool {
        match msg {
            PrivateJoinMsg::Password(value) => {
                self.password = value;
                self.error = None;
                true
            }
            PrivateJoinMsg::BuyIn(value) => {
                self.buy_in = value;
                true
            }
            PrivateJoinMsg::Submit => {
                // One press, at most one join: never beside an unresolved
                // one, a funded seat or a matchmaking attempt in doubt.
                if self.busy || self.checking || seat_reconcile::may_buy_in(&ctx.props().room.id).is_err() {
                    return true;
                }
                self.submitted = true;
                self.error = None;
                let props = ctx.props();
                if self.password.is_empty() || self.buy_in_error(&props.room, props.bankroll).is_some() {
                    return true;
                }
                let Ok(buy_in) = self.buy_in.trim().replace(',', "").parse::<i64>() else {
                    return true;
                };
                self.busy = true;
                let table_id = props.room.id.clone();
                let password = self.password.clone();
                let link = ctx.link().clone();
                wasm_bindgen_futures::spawn_local(async move {
                    link.send_message(match lobby_data::join_with_password(&table_id, buy_in, &password).await {
                        JoinEnd::Seated { .. } => PrivateJoinMsg::Joined,
                        JoinEnd::Refused(error) => PrivateJoinMsg::Failed(lobby_data::error_text(error)),
                        // Not sent; the dialog shows why from the record.
                        JoinEnd::Held(_) => PrivateJoinMsg::NotSent,
                        JoinEnd::Unresolved { facts, why } => PrivateJoinMsg::Unsettled(format!("{} {}", why, facts.text())),
                    });
                });
                true
            }
            PrivateJoinMsg::Joined => {
                self.busy = false;
                ctx.props().on_joined.emit(ctx.props().room.id.clone());
                false
            }
            PrivateJoinMsg::Failed(error) => {
                self.busy = false;
                self.error = Some(if error.to_lowercase().contains("password") {
                    "That is not this table's password.".to_string()
                } else {
                    error
                });
                true
            }
            PrivateJoinMsg::Unsettled(known) => {
                self.busy = false;
                self.checking = false;
                self.known = Some(known);
                true
            }
            PrivateJoinMsg::CheckAgain => {
                if self.busy || self.checking {
                    return false;
                }
                self.checking = true;
                let table_id = ctx.props().room.id.clone();
                let link = ctx.link().clone();
                wasm_bindgen_futures::spawn_local(async move {
                    // One press: a first read and the few spaced re-reads. Reads only.
                    link.send_message(PrivateJoinMsg::Checked(seat_reconcile::settle(&table_id).await));
                });
                true
            }
            PrivateJoinMsg::Checked(verdict) => {
                self.checking = false;
                match verdict {
                    // The seat is ours: open the table, with no buy-in.
                    Verdict::Seated { .. } => {
                        ctx.props().on_joined.emit(ctx.props().room.id.clone());
                        return false;
                    }
                    Verdict::NotSeated => {
                        self.known = None;
                        self.error = Some(seat_reconcile::NOT_TAKEN_TEXT.to_string());
                    }
                    Verdict::Unresolved { facts, why } => self.known = Some(format!("{} {}", why, facts.text())),
                }
                true
            }
            PrivateJoinMsg::NotSent => {
                self.busy = false;
                // Nothing was sent. If a join here is in doubt (another tab
                // started one meanwhile), settle it by reading.
                if !self.checking && seat_reconcile::unresolved(&ctx.props().room.id).is_some() {
                    self.checking = true;
                    let table_id = ctx.props().room.id.clone();
                    let link = ctx.link().clone();
                    wasm_bindgen_futures::spawn_local(async move {
                        link.send_message(PrivateJoinMsg::Checked(seat_reconcile::settle(&table_id).await));
                    });
                }
                true
            }
            PrivateJoinMsg::RecordChanged => true,
            PrivateJoinMsg::Close => {
                // Closing is refused only while a join is being sent; a
                // check only reads and goes on settling the record.
                if !self.busy {
                    ctx.props().on_close.emit(());
                }
                false
            }
        }
    }

    fn view(&self, ctx: &Context<Self>) -> Html {
        let link = ctx.link();
        let props = ctx.props();
        let room = &props.room;
        let busy = self.busy || self.checking;
        let sending = self.busy;
        let (_, first_control, last_control) = focus_plan(self.current_focus_state(ctx));
        let hold = seat_reconcile::may_buy_in(&room.id).err().filter(|_| !self.busy);
        let created_here = !props.password.is_empty();
        let close = link.callback(|_: MouseEvent| PrivateJoinMsg::Close);
        let on_keydown = link.batch_callback(|event: KeyboardEvent| {
            (event.key() == "Escape").then_some(PrivateJoinMsg::Close)
        });
        let on_submit = link.callback(|event: SubmitEvent| {
            event.prevent_default();
            PrivateJoinMsg::Submit
        });
        let wrap_to = |target: &NodeRef| {
            let target = target.clone();
            Callback::from(move |_: FocusEvent| focus_node(&target))
        };
        let password_error = if self.submitted && self.password.is_empty() {
            Some("Enter the table password".to_string())
        } else {
            self.error.clone().filter(|error| error.contains("password"))
        };
        let other_error = self.error.clone().filter(|error| !error.contains("password"));
        let buy_in_error = self
            .submitted
            .then(|| self.buy_in_error(room, props.bankroll))
            .flatten();

        html! {
            <div class="lobby-overlay" onclick={close.clone()} onkeydown={on_keydown}>
                <form
                    class="lobby-dialog private-join-dialog"
                    role="dialog"
                    aria-modal="true"
                    aria-labelledby="private-join-title"
                    novalidate=true
                    onsubmit={on_submit}
                    onclick={|event: MouseEvent| event.stop_propagation()}
                >
                    <span class="focus-sentinel" tabindex="0" aria-hidden="true" onfocus={wrap_to(self.node(last_control))}></span>
                    <header class="lobby-dialog-head">
                        <div>
                            <h3 id="private-join-title" ref={self.heading.clone()} tabindex="-1">{format!("Join {}", room.name)}</h3>
                            <p class="lobby-dialog-sub">
                                {format!("Private table · blinds {} · buy-in {} – {}",
                                    format_stakes(room.small_blind, room.big_blind),
                                    format_chips(room.min_buy_in), format_chips(room.max_buy_in))}
                            </p>
                        </div>
                        <button ref={self.close_button.clone()} type="button" class="lobby-dialog-close" aria-label="Close" disabled={sending} onclick={close.clone()}>{"×"}</button>
                    </header>
                    <div class="lobby-dialog-body">
                        if created_here {
                            <div class="lobby-notice success in-dialog" role="status">
                                {"Your private table is ready. It is not shown in the public list: send other players its invite link and this password."}
                            </div>
                        }
                        if let Some(error) = other_error.filter(|_| hold.is_none()) {
                            <div class="lobby-notice error in-dialog" role="alert">{error}</div>
                        }
                        if let Some(hold) = &hold {
                            <div class="lobby-notice info in-dialog join-hold" role="alert" data-hold={hold_word(hold)}>
                                <p>{hold.text()}</p>
                                if matches!(hold, Hold::Unresolved(_)) {
                                    if self.checking {
                                        <p class="join-hold-known" aria-live="polite">{"Checking your seat and your wallet…"}</p>
                                    } else if let Some(known) = &self.known {
                                        <p class="join-hold-known" aria-live="polite">{known.clone()}</p>
                                    }
                                    <p class="join-hold-actions">
                                        <button ref={self.check_button.clone()} type="button" class="lobby-btn secondary small join-check-btn" disabled={self.checking}
                                            title="Reads your seat and wallet again. It does not buy in."
                                            onclick={link.callback(|_: MouseEvent| PrivateJoinMsg::CheckAgain)}>
                                            { if self.checking { "Checking…" } else { "Check again" } }
                                        </button>
                                        <Link<AppRoute> to={AppRoute::Game { room_id: room.id.clone() }} classes="lobby-btn ghost small join-hold-table">{"Open the table"}</Link<AppRoute>>
                                        <Link<AppRoute> to={AppRoute::Support} classes="lobby-btn ghost small join-hold-support">{"Contact support"}</Link<AppRoute>>
                                    </p>
                                } else if matches!(hold, Hold::SeatFunded) {
                                    <p class="join-hold-actions">
                                        <Link<AppRoute> to={AppRoute::Game { room_id: room.id.clone() }} classes="lobby-btn primary small join-hold-table">{"Open the table"}</Link<AppRoute>>
                                    </p>
                                }
                            </div>
                        }
                        <div class={classes!("lobby-field", password_error.is_some().then_some("invalid"))}>
                            <label for="private-join-password">{"Table password"}</label>
                            <input
                                ref={self.first_input.clone()}
                                id="private-join-password"
                                class="lobby-input"
                                type={ if created_here { "text" } else { "password" } }
                                autocomplete="off"
                                value={self.password.clone()}
                                disabled={busy || hold.is_some()}
                                aria-invalid={password_error.is_some().to_string()}
                                oninput={link.callback(|event: InputEvent| PrivateJoinMsg::Password(input_value(&event)))}
                            />
                            if let Some(error) = password_error {
                                <p class="lobby-field-error" role="alert">{error}</p>
                            }
                        </div>
                        <div class={classes!("lobby-field", buy_in_error.is_some().then_some("invalid"))}>
                            <label for="private-join-buy-in">{"Buy-in (chips)"}</label>
                            <input
                                id="private-join-buy-in"
                                class="lobby-input"
                                type="text"
                                inputmode="numeric"
                                autocomplete="off"
                                value={self.buy_in.clone()}
                                disabled={busy || hold.is_some()}
                                aria-invalid={buy_in_error.is_some().to_string()}
                                oninput={link.callback(|event: InputEvent| PrivateJoinMsg::BuyIn(input_value(&event)))}
                            />
                            if let Some(error) = buy_in_error {
                                <p class="lobby-field-error" role="alert">{error}</p>
                            } else {
                                if props.bankroll < i64::MAX {
                                    <p class="lobby-hint">{format!("Your bankroll is {} chips.", format_chips(props.bankroll))}</p>
                                }
                            }
                        </div>
                    </div>
                    <footer class="lobby-dialog-foot">
                        <button ref={self.cancel_button.clone()} type="button" class="lobby-btn ghost private-join-cancel" disabled={sending} onclick={close}>
                            { if created_here { "Not now" } else { "Cancel" } }
                        </button>
                        <button ref={self.submit_button.clone()} type="submit" class="lobby-btn primary private-join-btn" disabled={busy || hold.is_some()}>
                            { if self.busy { "Joining…" } else if self.checking { "Checking…" } else { "Take a seat" } }
                        </button>
                    </footer>
                    <span class="focus-sentinel" tabindex="0" aria-hidden="true" onfocus={wrap_to(self.node(first_control))}></span>
                </form>
            </div>
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn focus_only_ever_goes_to_a_control_that_is_enabled_in_that_state() {
        // Enabled per state: the form's inputs and submit only in Form; the
        // close and cancel buttons unless a join is being sent; "Check
        // again" only in HoldCheck; the heading always (script focus).
        let enabled = |state: FocusState, target: FocusTarget| match target {
            FocusTarget::Heading => true,
            FocusTarget::FirstInput | FocusTarget::Submit => state == FocusState::Form,
            FocusTarget::Close | FocusTarget::Cancel => state != FocusState::Sending,
            FocusTarget::Check => state == FocusState::HoldCheck,
        };
        for state in [FocusState::Form, FocusState::Sending, FocusState::HoldCheck, FocusState::Hold] {
            let (enter, first, last) = focus_plan(state);
            for target in [enter, first, last] {
                assert!(enabled(state, target), "{:?} -> {:?}", state, target);
            }
        }
        // Opening with a hold never targets the disabled password field.
        assert_eq!(focus_plan(focus_state(false, true, true)).0, FocusTarget::Check);
        assert_eq!(focus_plan(focus_state(false, true, false)).0, FocusTarget::Heading);
        assert_eq!(focus_plan(focus_state(false, false, false)).0, FocusTarget::FirstInput);
        // While a join is being sent a hold is not shown: sending wins.
        assert_eq!(focus_state(true, true, true), FocusState::Sending);
    }
}
