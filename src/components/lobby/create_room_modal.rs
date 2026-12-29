use yew::prelude::*;

use super::controls::{focus_node, input_value, LobbySelect};
use super::lobby_data::{self, error_text, format_chips};
use crate::types::{GameRoom, GameType, RoomConfig};

/// Blind levels offered as one-click presets: (small blind, big blind).
const BLIND_PRESETS: [(i64, i64); 6] = [(1, 2), (5, 10), (10, 20), (25, 50), (50, 100), (100, 200)];
const DEFAULT_PRESET: usize = 2;
/// Default buy-in range, in big blinds.
const MIN_BUY_IN_BB: i64 = 40;
const MAX_BUY_IN_BB: i64 = 100;
/// Smallest buy-in the form accepts, in big blinds.
const FLOOR_BUY_IN_BB: i64 = 10;
const NAME_MAX: usize = 50;
const PASSWORD_MIN: usize = 4;
const PASSWORD_MAX: usize = 32;

/// Game types a table config can name. `playable` is true for the ones every
/// backend deals; Omaha is dealt (four hole cards) by the current backend only,
/// which refuses Hi-Lo and Stud, so those are shown but cannot be picked.
const GAME_TYPES: [(&str, GameType, &str, &str, bool); 4] = [
    (
        "texas_holdem",
        GameType::TexasHoldem,
        "Texas Hold'em",
        "Two hole cards each, five shared cards. Make the best five-card hand.",
        true,
    ),
    (
        "omaha",
        GameType::Omaha,
        "Omaha",
        "Four hole cards; use exactly two of them with three from the board.",
        false,
    ),
    (
        "omaha_hi_lo",
        GameType::OmahaHiLo,
        "Omaha Hi-Lo",
        "Omaha where the best high hand and the best qualifying low split the pot.",
        false,
    ),
    (
        "seven_card_stud",
        GameType::SevenCardStud,
        "Seven Card Stud",
        "No shared cards: seven cards each, three face down and four face up.",
        false,
    ),
];

#[derive(Properties, PartialEq)]
pub struct CreateRoomModalProps {
    /// The player's bankroll, to warn about buy-ins they cannot cover.
    pub bankroll: i64,
    /// The server lists tables publicly and enforces private-table passwords
    /// (current backend); the old one does neither.
    #[prop_or_default]
    pub public_listing: bool,
    /// Create the table in this club (id, name): members only, no password.
    #[prop_or_default]
    pub club: Option<(String, String)>,
    pub on_close: Callback<()>,
    /// The created table and, for a private table, its password.
    pub on_created: Callback<(GameRoom, Option<String>)>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum Field {
    Name,
    SmallBlind,
    BigBlind,
    MinBuyIn,
    MaxBuyIn,
    Password,
}

pub enum CreateRoomMsg {
    Edit(Field, String),
    Touch(Field),
    SelectGame(GameType),
    SetBetting(&'static str),
    SelectPreset(usize),
    SetMaxPlayers(String),
    SetPrivate(bool),
    ResetBuyIns,
    Submit,
    Created(GameRoom),
    Failed(String),
    Close,
}

pub struct CreateRoomModal {
    name: String,
    game_type: GameType,
    /// `no_limit` or `pot_limit`.
    betting: &'static str,
    small_blind: String,
    big_blind: String,
    min_buy_in: String,
    max_buy_in: String,
    /// The buy-in fields were edited by hand, so blind changes leave them alone.
    buy_ins_edited: bool,
    max_players: u8,
    is_private: bool,
    password: String,
    touched: Vec<Field>,
    submitted: bool,
    creating: bool,
    server_error: Option<String>,
    name_input: NodeRef,
    close_button: NodeRef,
    submit_button: NodeRef,
}

/// Parse a whole, positive number of chips.
fn parse_chips(text: &str) -> Option<i64> {
    let cleaned: String = text.trim().chars().filter(|c| *c != ',').collect();
    cleaned.parse::<i64>().ok().filter(|value| *value > 0)
}

impl CreateRoomModal {
    fn apply_blinds(&mut self, small_blind: i64, big_blind: i64) {
        self.small_blind = small_blind.to_string();
        self.big_blind = big_blind.to_string();
        self.sync_buy_ins();
    }

    /// Keep the buy-in range at its default multiple of the big blind until
    /// the player types their own.
    fn sync_buy_ins(&mut self) {
        if self.buy_ins_edited {
            return;
        }
        if let Some(big_blind) = parse_chips(&self.big_blind) {
            self.min_buy_in = (big_blind.saturating_mul(MIN_BUY_IN_BB)).to_string();
            self.max_buy_in = (big_blind.saturating_mul(MAX_BUY_IN_BB)).to_string();
        }
    }

    fn selected_preset(&self) -> Option<usize> {
        let blinds = (parse_chips(&self.small_blind)?, parse_chips(&self.big_blind)?);
        BLIND_PRESETS.iter().position(|preset| *preset == blinds)
    }

    fn error_for(&self, field: Field) -> Option<String> {
        let small_blind = parse_chips(&self.small_blind);
        let big_blind = parse_chips(&self.big_blind);
        let min_buy_in = parse_chips(&self.min_buy_in);
        let max_buy_in = parse_chips(&self.max_buy_in);
        match field {
            Field::Name => {
                let length = self.name.trim().chars().count();
                if length == 0 {
                    Some("Give the table a name".to_string())
                } else if length > NAME_MAX {
                    Some(format!("Use at most {} characters ({} now)", NAME_MAX, length))
                } else {
                    None
                }
            }
            Field::SmallBlind => match small_blind {
                None => Some("Enter a whole number of chips, 1 or more".to_string()),
                Some(_) => None,
            },
            Field::BigBlind => match (small_blind, big_blind) {
                (_, None) => Some("Enter a whole number of chips".to_string()),
                (Some(small), Some(big)) if big <= small => {
                    Some(format!("Must be more than the small blind ({})", format_chips(small)))
                }
                _ => None,
            },
            Field::MinBuyIn => match (min_buy_in, big_blind) {
                (None, _) => Some("Enter a whole number of chips".to_string()),
                (Some(min), Some(big)) if min < big.saturating_mul(FLOOR_BUY_IN_BB) => Some(format!(
                    "At least {} big blinds ({} chips)",
                    FLOOR_BUY_IN_BB,
                    format_chips(big.saturating_mul(FLOOR_BUY_IN_BB))
                )),
                _ => None,
            },
            Field::MaxBuyIn => match (min_buy_in, max_buy_in) {
                (_, None) => Some("Enter a whole number of chips".to_string()),
                (Some(min), Some(max)) if max < min => {
                    Some(format!("Cannot be below the minimum buy-in ({})", format_chips(min)))
                }
                _ => None,
            },
            Field::Password => {
                if !self.is_private {
                    return None;
                }
                let length = self.password.chars().count();
                if length < PASSWORD_MIN {
                    Some(format!("Use at least {} characters", PASSWORD_MIN))
                } else if length > PASSWORD_MAX {
                    Some(format!("Use at most {} characters", PASSWORD_MAX))
                } else {
                    None
                }
            }
        }
    }

    /// The error to display for a field: only once the player has been there
    /// or has tried to submit.
    fn shown_error(&self, field: Field) -> Option<String> {
        if self.submitted || self.touched.contains(&field) {
            self.error_for(field)
        } else {
            None
        }
    }

    fn first_invalid(&self) -> Option<Field> {
        [
            Field::Name,
            Field::SmallBlind,
            Field::BigBlind,
            Field::MinBuyIn,
            Field::MaxBuyIn,
            Field::Password,
        ]
        .into_iter()
        .find(|field| self.error_for(*field).is_some())
    }

    fn config(&self) -> Option<RoomConfig> {
        Some(RoomConfig {
            name: self.name.trim().to_string(),
            game_type: self.game_type.clone(),
            max_players: self.max_players,
            small_blind: parse_chips(&self.small_blind)?,
            big_blind: parse_chips(&self.big_blind)?,
            min_buy_in: parse_chips(&self.min_buy_in)?,
            max_buy_in: parse_chips(&self.max_buy_in)?,
            is_private: self.is_private,
            password: self.is_private.then(|| self.password.clone()),
        })
    }
}

impl Component for CreateRoomModal {
    type Message = CreateRoomMsg;
    type Properties = CreateRoomModalProps;

    fn create(_ctx: &Context<Self>) -> Self {
        let (small_blind, big_blind) = BLIND_PRESETS[DEFAULT_PRESET];
        let mut modal = Self {
            name: String::new(),
            game_type: GameType::TexasHoldem,
            betting: "no_limit",
            small_blind: String::new(),
            big_blind: String::new(),
            min_buy_in: String::new(),
            max_buy_in: String::new(),
            buy_ins_edited: false,
            max_players: 6,
            is_private: false,
            password: String::new(),
            touched: Vec::new(),
            submitted: false,
            creating: false,
            server_error: None,
            name_input: NodeRef::default(),
            close_button: NodeRef::default(),
            submit_button: NodeRef::default(),
        };
        modal.apply_blinds(small_blind, big_blind);
        modal
    }

    fn rendered(&mut self, _ctx: &Context<Self>, first_render: bool) {
        if first_render {
            focus_node(&self.name_input);
        }
    }

    fn update(&mut self, ctx: &Context<Self>, msg: Self::Message) -> bool {
        match msg {
            CreateRoomMsg::Edit(field, value) => {
                self.server_error = None;
                match field {
                    Field::Name => self.name = value,
                    Field::SmallBlind => {
                        self.small_blind = value;
                    }
                    Field::BigBlind => {
                        self.big_blind = value;
                        self.sync_buy_ins();
                    }
                    Field::MinBuyIn => {
                        self.min_buy_in = value;
                        self.buy_ins_edited = true;
                    }
                    Field::MaxBuyIn => {
                        self.max_buy_in = value;
                        self.buy_ins_edited = true;
                    }
                    Field::Password => self.password = value,
                }
                true
            }
            CreateRoomMsg::Touch(field) => {
                if self.touched.contains(&field) {
                    false
                } else {
                    self.touched.push(field);
                    true
                }
            }
            CreateRoomMsg::SelectGame(game_type) => {
                // The usual structure for each game; the player can change it.
                self.betting = if game_type == GameType::Omaha { "pot_limit" } else { "no_limit" };
                self.game_type = game_type;
                true
            }
            CreateRoomMsg::SetBetting(betting) => {
                self.betting = betting;
                true
            }
            CreateRoomMsg::SelectPreset(index) => {
                if let Some((small_blind, big_blind)) = BLIND_PRESETS.get(index) {
                    self.apply_blinds(*small_blind, *big_blind);
                }
                true
            }
            CreateRoomMsg::SetMaxPlayers(value) => {
                if let Some(players) = value.parse::<u8>().ok().filter(|n| (2..=10).contains(n)) {
                    self.max_players = players;
                }
                true
            }
            CreateRoomMsg::SetPrivate(is_private) => {
                self.is_private = is_private;
                if !is_private {
                    self.password.clear();
                    self.touched.retain(|field| *field != Field::Password);
                }
                true
            }
            CreateRoomMsg::ResetBuyIns => {
                self.buy_ins_edited = false;
                self.sync_buy_ins();
                true
            }
            CreateRoomMsg::Submit => {
                if self.creating {
                    return false;
                }
                self.submitted = true;
                self.server_error = None;
                if self.first_invalid().is_some() {
                    return true;
                }
                let Some(config) = self.config() else {
                    return true;
                };
                self.creating = true;
                let betting = self.betting;
                let link = ctx.link().clone();
                let club_id = ctx.props().club.as_ref().map(|(id, _)| id.clone());
                wasm_bindgen_futures::spawn_local(async move {
                    match lobby_data::create_table(&config, betting, club_id.as_deref()).await {
                        Ok(room) => link.send_message(CreateRoomMsg::Created(room)),
                        Err(error) => {
                            let code = crate::services::api::error_code(&error);
                            let text = error_text(error);
                            let text = crate::services::tournament_service::club_hosting_refusal(code.as_deref(), &text).unwrap_or(text);
                            link.send_message(CreateRoomMsg::Failed(text));
                        }
                    }
                });
                true
            }
            CreateRoomMsg::Created(room) => {
                self.creating = false;
                let password = room.is_private.then(|| self.password.clone());
                ctx.props().on_created.emit((room, password));
                false
            }
            CreateRoomMsg::Failed(error) => {
                self.creating = false;
                self.server_error = Some(error);
                true
            }
            CreateRoomMsg::Close => {
                // A request in flight will still create the table; keep the
                // dialog until it answers.
                if !self.creating {
                    ctx.props().on_close.emit(());
                }
                false
            }
        }
    }

    fn view(&self, ctx: &Context<Self>) -> Html {
        let link = ctx.link();
        let busy = self.creating;
        let new_backend = ctx.props().public_listing;
        let close = link.callback(|_: MouseEvent| CreateRoomMsg::Close);
        let on_keydown = link.batch_callback(|event: KeyboardEvent| {
            (event.key() == "Escape").then_some(CreateRoomMsg::Close)
        });
        let wrap_to = |target: &NodeRef| {
            let target = target.clone();
            Callback::from(move |_: FocusEvent| focus_node(&target))
        };
        let on_submit = link.callback(|event: SubmitEvent| {
            event.prevent_default();
            CreateRoomMsg::Submit
        });

        // One labelled text/number input with its inline error.
        let field = |field: Field,
                     id: &'static str,
                     label: &'static str,
                     value: &str,
                     numeric: bool,
                     placeholder: &'static str,
                     node: Option<NodeRef>| {
            let error = self.shown_error(field);
            let error_id = format!("{}-error", id);
            html! {
                <div class={classes!("lobby-field", error.is_some().then_some("invalid"))}>
                    <label for={id}>{label}</label>
                    <input
                        ref={node.unwrap_or_default()}
                        {id}
                        class="lobby-input"
                        type="text"
                        inputmode={ if numeric { "numeric" } else { "text" } }
                        autocomplete="off"
                        {placeholder}
                        value={value.to_string()}
                        disabled={busy}
                        aria-invalid={error.is_some().to_string()}
                        aria-describedby={error.is_some().then(|| error_id.clone())}
                        oninput={link.callback(move |event: InputEvent| CreateRoomMsg::Edit(field, input_value(&event)))}
                        onblur={link.callback(move |_: FocusEvent| CreateRoomMsg::Touch(field))}
                    />
                    if let Some(message) = error {
                        <p class="lobby-field-error" id={error_id} role="alert">{message}</p>
                    }
                </div>
            }
        };

        let selected_preset = self.selected_preset();
        let big_blind = parse_chips(&self.big_blind);
        let min_buy_in = parse_chips(&self.min_buy_in);
        let buy_in_hint = match (big_blind, min_buy_in, parse_chips(&self.max_buy_in)) {
            (Some(big), Some(min), Some(max)) if min <= max => Some(format!(
                "Players sit down with {} to {} big blinds.",
                min / big,
                max / big
            )),
            _ => None,
        };
        let cannot_afford = min_buy_in.filter(|min| *min > ctx.props().bankroll);
        let seat_options: Vec<(AttrValue, AttrValue)> = (2u8..=10)
            .map(|seats| {
                let label = match seats {
                    2 => "2 seats (heads-up)".to_string(),
                    6 => "6 seats (6-max)".to_string(),
                    9 => "9 seats (full ring)".to_string(),
                    n => format!("{} seats", n),
                };
                (AttrValue::from(seats.to_string()), AttrValue::from(label))
            })
            .collect();
        let invalid_count = [
            Field::Name,
            Field::SmallBlind,
            Field::BigBlind,
            Field::MinBuyIn,
            Field::MaxBuyIn,
            Field::Password,
        ]
        .into_iter()
        .filter(|field| self.error_for(*field).is_some())
        .count();

        html! {
            <div class="lobby-overlay" onclick={close.clone()} onkeydown={on_keydown}>
                <form
                    class="lobby-dialog create-room-dialog"
                    role="dialog"
                    aria-modal="true"
                    aria-labelledby="create-room-title"
                    novalidate=true
                    onsubmit={on_submit}
                    onclick={|event: MouseEvent| event.stop_propagation()}
                >
                    // Keep Tab inside the dialog: the sentinels at either end hand focus back.
                    <span class="focus-sentinel" tabindex="0" aria-hidden="true" onfocus={wrap_to(&self.submit_button)}></span>
                    <header class="lobby-dialog-head">
                        <div>
                            if let Some((_, club_name)) = &ctx.props().club {
                                <h3 id="create-room-title">{"New club table"}</h3>
                                <p class="lobby-dialog-sub">{format!("Cash game for members of {}.", club_name)}</p>
                            } else {
                                <h3 id="create-room-title">{"Create a table"}</h3>
                                <p class="lobby-dialog-sub">{"Cash game. You can share the table's invite link once it exists."}</p>
                            }
                        </div>
                        <button ref={self.close_button.clone()} type="button" class="lobby-dialog-close" aria-label="Close" disabled={busy} onclick={close.clone()}>{"×"}</button>
                    </header>

                    <div class="lobby-dialog-body">
                        if let Some(error) = &self.server_error {
                            <div class="lobby-notice error in-dialog" role="alert">
                                <strong>{"The table was not created. "}</strong>{error}
                            </div>
                        }

                        { field(Field::Name, "create-room-name", "Table name", &self.name, false, "Enter room name", Some(self.name_input.clone())) }

                        <fieldset class="lobby-fieldset" disabled={busy}>
                            <legend>{"Game"}</legend>
                            <div class="game-options">
                                { for GAME_TYPES.iter().map(|(key, game_type, name, description, playable)| {
                                    let playable = *playable || (new_backend && *game_type == GameType::Omaha);
                                    let checked = self.game_type == *game_type;
                                    let onchange = {
                                        let game_type = game_type.clone();
                                        link.callback(move |_: Event| CreateRoomMsg::SelectGame(game_type.clone()))
                                    };
                                    html! {
                                        <label class={classes!("game-option", checked.then_some("selected"), (!playable).then_some("unavailable"))}>
                                            <input type="radio" name="create-room-game" value={*key}
                                                {checked} disabled={!playable} {onchange} />
                                            <span class="game-option-text">
                                                <span class="game-option-name">
                                                    {*name}
                                                    if !playable { <span class="game-option-tag">{"Not offered by the server"}</span> }
                                                </span>
                                                <span class="game-option-desc">{*description}</span>
                                            </span>
                                        </label>
                                    }
                                }) }
                            </div>
                            if new_backend {
                                <div class="betting-options" role="radiogroup" aria-label="Betting">
                                    { for [("no_limit", "No-limit", "Bet any amount up to your stack"), ("pot_limit", "Pot-limit", "Bets are capped at the size of the pot")].into_iter().map(|(key, name, description)| {
                                        let checked = self.betting == key;
                                        html! {
                                            <label class={classes!("game-option", "betting-option", checked.then_some("selected"))}>
                                                <input type="radio" name="create-room-betting" value={key} {checked}
                                                    onchange={link.callback(move |_: Event| CreateRoomMsg::SetBetting(key))} />
                                                <span class="game-option-text">
                                                    <span class="game-option-name">{name}</span>
                                                    <span class="game-option-desc">{description}</span>
                                                </span>
                                            </label>
                                        }
                                    }) }
                                </div>
                                <p class="lobby-hint">
                                    {"The server runs Hold'em and Omaha (high only) cash games; it does not offer Hi-Lo or Stud."}
                                </p>
                            } else {
                                <p class="lobby-hint">
                                    {"This server accepts the other game types but deals every table as Hold'em, so only Hold'em is offered."}
                                </p>
                            }
                        </fieldset>

                        <fieldset class="lobby-fieldset" disabled={busy}>
                            <legend>{"Blinds"}</legend>
                            <div class="preset-row" role="group" aria-label="Blind presets">
                                { for BLIND_PRESETS.iter().enumerate().map(|(index, (small, big))| {
                                    let selected = selected_preset == Some(index);
                                    html! {
                                        <button
                                            type="button"
                                            class={classes!("preset-btn", selected.then_some("selected"))}
                                            aria-pressed={selected.to_string()}
                                            onclick={link.callback(move |_: MouseEvent| CreateRoomMsg::SelectPreset(index))}
                                        >
                                            {format!("{}/{}", small, big)}
                                        </button>
                                    }
                                }) }
                                <span class={classes!("preset-custom", selected_preset.is_none().then_some("selected"))}>
                                    { if selected_preset.is_none() { "Custom blinds" } else { "or type your own" } }
                                </span>
                            </div>
                            <div class="lobby-field-row">
                                { field(Field::SmallBlind, "create-room-sb", "Small blind", &self.small_blind, true, "10", None) }
                                { field(Field::BigBlind, "create-room-bb", "Big blind", &self.big_blind, true, "20", None) }
                            </div>
                        </fieldset>

                        <fieldset class="lobby-fieldset" disabled={busy}>
                            <legend>{"Buy-in (chips)"}</legend>
                            <div class="lobby-field-row">
                                { field(Field::MinBuyIn, "create-room-min", "Minimum buy-in", &self.min_buy_in, true, "800", None) }
                                { field(Field::MaxBuyIn, "create-room-max", "Maximum buy-in", &self.max_buy_in, true, "2000", None) }
                            </div>
                            <p class="lobby-hint">
                                if let Some(hint) = buy_in_hint { {hint}{" "} }
                                if self.buy_ins_edited {
                                    <button type="button" class="lobby-link"
                                        onclick={link.callback(|_: MouseEvent| CreateRoomMsg::ResetBuyIns)}>
                                        {format!("Reset to {}–{} big blinds", MIN_BUY_IN_BB, MAX_BUY_IN_BB)}
                                    </button>
                                } else {
                                    {format!("Follows the big blind ({}–{} big blinds) until you change it.", MIN_BUY_IN_BB, MAX_BUY_IN_BB)}
                                }
                            </p>
                            if let Some(min) = cannot_afford {
                                <p class="lobby-hint warning" role="status">
                                    {format!(
                                        "Your bankroll is {} chips, below this minimum of {}: you could create the table but not sit at it.",
                                        format_chips(ctx.props().bankroll),
                                        format_chips(min)
                                    )}
                                </p>
                            }
                        </fieldset>

                        <div class="lobby-field">
                            <label for="create-room-seats">{"Seats"}</label>
                            <LobbySelect
                                id="create-room-seats"
                                value={self.max_players.to_string()}
                                options={seat_options}
                                disabled={busy}
                                onchange={link.callback(CreateRoomMsg::SetMaxPlayers)}
                            />
                        </div>

                        if let Some((_, club_name)) = &ctx.props().club {
                            <fieldset class="lobby-fieldset club-privacy">
                                <legend>{"Who can play"}</legend>
                                <p class="lobby-hint">
                                    {format!("Only active members of {} can see, watch or sit at this table. It has no password and never appears in the public list. A club can have up to {} open tables and tournaments.", club_name, crate::services::tournament_service::CLUB_MAX_OPEN_ROOMS)}
                                </p>
                            </fieldset>
                        } else {
                        <fieldset class="lobby-fieldset" disabled={busy}>
                            <legend>{"Privacy"}</legend>
                            <label class="filter-check">
                                <input
                                    type="checkbox"
                                    id="create-room-private"
                                    checked={self.is_private}
                                    onchange={link.callback(|event: Event| {
                                        let input: web_sys::HtmlInputElement = event.target_unchecked_into();
                                        CreateRoomMsg::SetPrivate(input.checked())
                                    })}
                                />
                                <span>{"Private table with a password"}</span>
                            </label>
                            if self.is_private {
                                { field(Field::Password, "create-room-password", "Table password", &self.password, false, "4 to 32 characters", None) }
                                if ctx.props().public_listing {
                                    <p class="lobby-hint">
                                        {"A private table is left out of the public list. Players need its invite link and this password to sit down, so you will be sharing it: do not reuse a password you use elsewhere."}
                                    </p>
                                } else {
                                    <p class="lobby-hint warning">
                                        {"This server stores the private flag and password with the table, but it does not ask for the password when someone joins, and it returns it to anyone who looks the table up. Do not reuse a password you use elsewhere."}
                                    </p>
                                }
                            } else {
                                <p class="lobby-hint">
                                    { if ctx.props().public_listing {
                                        "The table appears in the public list for everyone. Players can also open it with its ID or invite link."
                                    } else {
                                        "There is no public table list: a table can only be reached by players who have its ID or invite link."
                                    } }
                                </p>
                            }
                        </fieldset>
                        }
                    </div>

                    <footer class="lobby-dialog-foot">
                        if self.submitted && invalid_count > 0 {
                            <span class="lobby-foot-error" role="alert">
                                { if invalid_count == 1 { "Fix the highlighted field".to_string() } else { format!("Fix the {} highlighted fields", invalid_count) } }
                            </span>
                        }
                        <button type="button" class="lobby-btn ghost cancel-btn" disabled={busy} onclick={close}>{"Cancel"}</button>
                        <button ref={self.submit_button.clone()} type="submit" class="lobby-btn primary create-btn" disabled={busy} aria-busy={busy.to_string()}>
                            { if busy { "Creating…" } else { "Create table" } }
                        </button>
                    </footer>
                    <span class="focus-sentinel" tabindex="0" aria-hidden="true" onfocus={wrap_to(&self.close_button)}></span>
                </form>
            </div>
        }
    }
}
