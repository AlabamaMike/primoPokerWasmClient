use yew::prelude::*;

use super::controls::{focus_node, input_value};
use super::lobby_data::{self, format_chips, format_stakes};
use crate::types::GameRoom;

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
    first_input: NodeRef,
    close_button: NodeRef,
    submit_button: NodeRef,
}

impl PrivateJoinModal {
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
            first_input: NodeRef::default(),
            close_button: NodeRef::default(),
            submit_button: NodeRef::default(),
        }
    }

    fn rendered(&mut self, _ctx: &Context<Self>, first_render: bool) {
        if first_render {
            focus_node(&self.first_input);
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
                if self.busy {
                    return false;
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
                    match lobby_data::join_with_password(&table_id, buy_in, &password).await {
                        Ok(()) => link.send_message(PrivateJoinMsg::Joined),
                        Err(error) => link.send_message(PrivateJoinMsg::Failed(error)),
                    }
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
            PrivateJoinMsg::Close => {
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
        let busy = self.busy;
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
                    <span class="focus-sentinel" tabindex="0" aria-hidden="true" onfocus={wrap_to(&self.submit_button)}></span>
                    <header class="lobby-dialog-head">
                        <div>
                            <h3 id="private-join-title">{format!("Join {}", room.name)}</h3>
                            <p class="lobby-dialog-sub">
                                {format!("Private table · blinds {} · buy-in {} – {}",
                                    format_stakes(room.small_blind, room.big_blind),
                                    format_chips(room.min_buy_in), format_chips(room.max_buy_in))}
                            </p>
                        </div>
                        <button ref={self.close_button.clone()} type="button" class="lobby-dialog-close" aria-label="Close" disabled={busy} onclick={close.clone()}>{"×"}</button>
                    </header>
                    <div class="lobby-dialog-body">
                        if created_here {
                            <div class="lobby-notice success in-dialog" role="status">
                                {"Your private table is ready. It is not shown in the public list: send other players its invite link and this password."}
                            </div>
                        }
                        if let Some(error) = other_error {
                            <div class="lobby-notice error in-dialog" role="alert">{error}</div>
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
                                disabled={busy}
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
                                disabled={busy}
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
                        <button type="button" class="lobby-btn ghost" disabled={busy} onclick={close}>
                            { if created_here { "Not now" } else { "Cancel" } }
                        </button>
                        <button ref={self.submit_button.clone()} type="submit" class="lobby-btn primary private-join-btn" disabled={busy}>
                            { if busy { "Joining…" } else { "Take a seat" } }
                        </button>
                    </footer>
                    <span class="focus-sentinel" tabindex="0" aria-hidden="true" onfocus={wrap_to(&self.close_button)}></span>
                </form>
            </div>
        }
    }
}
