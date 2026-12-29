use yew::prelude::*;

use super::util::{datetime_local_value, iso_utc, local_time, now_ms, parse_datetime_local};
use crate::components::lobby::controls::{focus_node, input_value};
use crate::services::tournament_service::{
    self as tournaments, error_text, NewTournament, Tournament, MAX_BUY_IN, MAX_CLOCK_SECONDS,
    MAX_ENTRANTS, MAX_HANDS_PER_LEVEL, MAX_SCHEDULE_DAYS, MAX_SEATS_PER_TABLE, MAX_TABLES,
    MIN_BIG_BLIND, MIN_BUY_IN, MIN_CLOCK_SECONDS, MIN_ENTRANTS, MIN_SEATS_PER_TABLE,
    UNSTARTED_EXPIRY_MINUTES,
};
use crate::utils::format::chips;

/// Payout presets: label and percentages per place.
const PAYOUT_PRESETS: [(&str, &str); 4] = [
    ("Winner takes all", "100"),
    ("65 / 35", "65, 35"),
    ("50 / 30 / 20", "50, 30, 20"),
    ("40 / 30 / 20 / 10", "40, 30, 20, 10"),
];
const NAME_MIN_CHARS: usize = 3;
const NAME_MAX_CHARS: usize = 50;

#[derive(Properties, PartialEq)]
pub struct CreateTournamentProps {
    /// The player's bankroll, when the wallet could be read.
    pub bankroll: Option<i64>,
    /// Host the event in this club (id, name): members only.
    #[prop_or_default]
    pub club: Option<(String, String)>,
    pub on_close: Callback<()>,
    /// The created event (the dialog has finished with it).
    pub on_created: Callback<Tournament>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Name,
    BuyIn,
    MaxPlayers,
    SeatsPerTable,
    MinPlayers,
    Prizes,
    BigBlind,
    HandsPerLevel,
    Clock,
    StartsAt,
}

pub enum Msg {
    Edit(Field, String),
    Touch(Field),
    SetGame(&'static str),
    SetBetting(&'static str),
    SetScheduled(bool),
    SetRegisterMe(bool),
    Submit,
    Created(Tournament),
    Registered(Tournament, Result<(), String>),
    Failed(String),
    Close,
}

pub struct CreateTournamentModal {
    name: String,
    buy_in: String,
    max_players: String,
    seats_per_table: String,
    min_players: String,
    prizes: String,
    game_type: &'static str,
    betting: &'static str,
    big_blind: String,
    hands_per_level: String,
    clock: String,
    scheduled: bool,
    starts_at: String,
    register_me: bool,
    touched: Vec<Field>,
    submitted: bool,
    busy: bool,
    server_error: Option<String>,
    /// Created, but registering the creator failed: the dialog stays to say so.
    created_unregistered: Option<(Tournament, String)>,
    name_input: NodeRef,
    close_button: NodeRef,
    submit_button: NodeRef,
}

fn whole(text: &str) -> Option<i64> {
    let cleaned = text.trim().replace(',', "");
    if cleaned.is_empty() || !cleaned.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    cleaned.parse().ok()
}

/// "50, 30, 20" (commas, slashes or spaces) as percentages.
fn parse_prizes(text: &str) -> Option<Vec<u32>> {
    let parts: Vec<&str> = text
        .split(|c: char| c == ',' || c == '/' || c.is_whitespace())
        .map(|part| part.trim().trim_end_matches('%'))
        .filter(|part| !part.is_empty())
        .collect();
    if parts.is_empty() {
        return None;
    }
    parts
        .iter()
        .map(|part| {
            part.chars()
                .all(|c| c.is_ascii_digit())
                .then(|| part.parse::<u32>().ok())
                .flatten()
        })
        .collect()
}

impl CreateTournamentModal {
    fn value(&self, field: Field) -> &str {
        match field {
            Field::Name => &self.name,
            Field::BuyIn => &self.buy_in,
            Field::MaxPlayers => &self.max_players,
            Field::SeatsPerTable => &self.seats_per_table,
            Field::MinPlayers => &self.min_players,
            Field::Prizes => &self.prizes,
            Field::BigBlind => &self.big_blind,
            Field::HandsPerLevel => &self.hands_per_level,
            Field::Clock => &self.clock,
            Field::StartsAt => &self.starts_at,
        }
    }

    fn error_for(&self, field: Field) -> Option<String> {
        let range = |text: &str, low: i64, high: i64, what: &str| match whole(text) {
            None => Some("Enter a whole number".to_string()),
            Some(value) if value < low || value > high => {
                Some(format!("{} must be between {} and {}", what, chips(low), chips(high)))
            }
            Some(_) => None,
        };
        match field {
            Field::Name => {
                let length = self.name.trim().chars().count();
                if length == 0 {
                    Some("Give the tournament a name".to_string())
                } else if length < NAME_MIN_CHARS {
                    Some(format!("Use at least {} characters", NAME_MIN_CHARS))
                } else if length > NAME_MAX_CHARS {
                    Some(format!("Use at most {} characters", NAME_MAX_CHARS))
                } else {
                    None
                }
            }
            Field::BuyIn => range(&self.buy_in, MIN_BUY_IN, MAX_BUY_IN, "The buy-in"),
            Field::MaxPlayers => range(
                &self.max_players,
                MIN_ENTRANTS as i64,
                MAX_ENTRANTS as i64,
                "Entrants",
            )
            .or_else(|| {
                let (entrants, seats) = (whole(&self.max_players)?, whole(&self.seats_per_table)?);
                let seats = seats.clamp(MIN_SEATS_PER_TABLE as i64, MAX_SEATS_PER_TABLE as i64);
                let tables = (entrants + seats - 1) / seats;
                (tables > MAX_TABLES as i64).then(|| {
                    format!(
                        "{} entrants need {} tables of {}; the most is {} tables ({} entrants)",
                        entrants,
                        tables,
                        seats,
                        MAX_TABLES,
                        seats * MAX_TABLES as i64
                    )
                })
            }),
            Field::SeatsPerTable => range(
                &self.seats_per_table,
                MIN_SEATS_PER_TABLE as i64,
                MAX_SEATS_PER_TABLE as i64,
                "Seats per table",
            ),
            Field::MinPlayers => match (whole(&self.min_players), whole(&self.max_players)) {
                (None, _) => Some("Enter a whole number".to_string()),
                (Some(min), _) if min < 2 => Some("At least 2 players are needed to start".to_string()),
                (Some(min), Some(max)) if min > max => {
                    Some(format!("Cannot be more than the {} entrants allowed", max))
                }
                (Some(min), _) => {
                    let places = parse_prizes(&self.prizes).map(|prizes| prizes.len()).unwrap_or(0);
                    (places as i64 > min).then(|| {
                        format!("{} prizes are paid, so at least {} players must start", places, places)
                    })
                }
            },
            Field::Prizes => {
                let Some(prizes) = parse_prizes(&self.prizes) else {
                    return Some("Enter whole percentages, such as 50, 30, 20".to_string());
                };
                let total: u32 = prizes.iter().sum();
                if prizes.iter().any(|share| *share == 0) {
                    Some("Every prize must be more than 0%".to_string())
                } else if prizes.windows(2).any(|pair| pair[1] > pair[0]) {
                    Some("List the prizes from largest to smallest".to_string())
                } else if total != 100 {
                    Some(format!("The prizes add up to {}%; they must total 100%", total))
                } else if whole(&self.max_players).is_some_and(|max| prizes.len() as i64 > max) {
                    Some("There are more prizes than entrants".to_string())
                } else {
                    None
                }
            }
            Field::BigBlind => match (whole(&self.big_blind), whole(&self.buy_in)) {
                (None, _) => Some("Enter a whole number".to_string()),
                (Some(blind), _) if blind < MIN_BIG_BLIND => {
                    Some(format!("The big blind must be at least {}", MIN_BIG_BLIND))
                }
                (Some(blind), Some(buy_in)) if blind > buy_in => {
                    Some(format!("The big blind cannot be more than the buy-in ({})", chips(buy_in)))
                }
                _ => None,
            },
            Field::HandsPerLevel => range(
                &self.hands_per_level,
                1,
                MAX_HANDS_PER_LEVEL as i64,
                "Rounds per level",
            ),
            Field::Clock => range(
                &self.clock,
                MIN_CLOCK_SECONDS as i64,
                MAX_CLOCK_SECONDS as i64,
                "The clock",
            ),
            Field::StartsAt => {
                if !self.scheduled {
                    return None;
                }
                let Some(at) = parse_datetime_local(&self.starts_at) else {
                    return Some("Choose a date and time".to_string());
                };
                let now = now_ms();
                if at <= now + 60_000.0 {
                    Some("Choose a time at least a minute from now".to_string())
                } else if at > now + MAX_SCHEDULE_DAYS as f64 * 86_400_000.0 {
                    Some(format!("Choose a time within the next {} days", MAX_SCHEDULE_DAYS))
                } else {
                    None
                }
            }
        }
    }

    const FIELDS: [Field; 10] = [
        Field::Name,
        Field::BuyIn,
        Field::MaxPlayers,
        Field::SeatsPerTable,
        Field::MinPlayers,
        Field::Prizes,
        Field::BigBlind,
        Field::HandsPerLevel,
        Field::Clock,
        Field::StartsAt,
    ];

    fn shown_error(&self, field: Field) -> Option<String> {
        (self.submitted || self.touched.contains(&field))
            .then(|| self.error_for(field))
            .flatten()
    }

    fn invalid_count(&self) -> usize {
        Self::FIELDS
            .iter()
            .filter(|field| self.error_for(**field).is_some())
            .count()
    }

    fn settings(&self) -> Option<NewTournament> {
        Some(NewTournament {
            name: self.name.trim().to_string(),
            buy_in: whole(&self.buy_in)?,
            max_players: whole(&self.max_players)? as u32,
            seats_per_table: whole(&self.seats_per_table)? as u32,
            min_players: whole(&self.min_players)? as u32,
            prize_percentages: parse_prizes(&self.prizes)?,
            game_type: self.game_type.to_string(),
            betting_structure: self.betting.to_string(),
            big_blind: whole(&self.big_blind)?,
            hands_per_level: whole(&self.hands_per_level)? as u32,
            time_bank: whole(&self.clock)? as u32,
            starts_at: if self.scheduled {
                Some(iso_utc(parse_datetime_local(&self.starts_at)?))
            } else {
                None
            },
            club_id: None,
        })
    }
}

impl Component for CreateTournamentModal {
    type Message = Msg;
    type Properties = CreateTournamentProps;

    fn create(_ctx: &Context<Self>) -> Self {
        Self {
            name: String::new(),
            buy_in: "100".to_string(),
            max_players: "6".to_string(),
            seats_per_table: "6".to_string(),
            min_players: "2".to_string(),
            prizes: "100".to_string(),
            game_type: "texas_holdem",
            betting: "no_limit",
            big_blind: "2".to_string(),
            hands_per_level: "5".to_string(),
            clock: "30".to_string(),
            scheduled: false,
            // A sensible first suggestion: half an hour from now.
            starts_at: datetime_local_value(now_ms() + 30.0 * 60_000.0),
            register_me: true,
            touched: Vec::new(),
            submitted: false,
            busy: false,
            server_error: None,
            created_unregistered: None,
            name_input: NodeRef::default(),
            close_button: NodeRef::default(),
            submit_button: NodeRef::default(),
        }
    }

    fn rendered(&mut self, _ctx: &Context<Self>, first_render: bool) {
        if first_render {
            focus_node(&self.name_input);
        }
    }

    fn update(&mut self, ctx: &Context<Self>, msg: Msg) -> bool {
        match msg {
            Msg::Edit(field, value) => {
                match field {
                    Field::Name => self.name = value,
                    Field::BuyIn => self.buy_in = value,
                    Field::MaxPlayers => self.max_players = value,
                    Field::SeatsPerTable => self.seats_per_table = value,
                    Field::MinPlayers => self.min_players = value,
                    Field::Prizes => self.prizes = value,
                    Field::BigBlind => self.big_blind = value,
                    Field::HandsPerLevel => self.hands_per_level = value,
                    Field::Clock => self.clock = value,
                    Field::StartsAt => self.starts_at = value,
                }
                self.server_error = None;
                true
            }
            Msg::Touch(field) => {
                if self.touched.contains(&field) {
                    false
                } else {
                    self.touched.push(field);
                    true
                }
            }
            Msg::SetGame(game) => {
                self.betting = if game == "omaha" { "pot_limit" } else { "no_limit" };
                self.game_type = game;
                true
            }
            Msg::SetBetting(betting) => {
                self.betting = betting;
                true
            }
            Msg::SetScheduled(scheduled) => {
                self.scheduled = scheduled;
                true
            }
            Msg::SetRegisterMe(on) => {
                self.register_me = on;
                true
            }
            Msg::Submit => {
                if self.busy {
                    return false;
                }
                self.submitted = true;
                self.server_error = None;
                if self.invalid_count() > 0 {
                    return true;
                }
                let Some(mut settings) = self.settings() else {
                    return true;
                };
                settings.club_id = ctx.props().club.as_ref().map(|(id, _)| id.clone());
                self.busy = true;
                let link = ctx.link().clone();
                wasm_bindgen_futures::spawn_local(async move {
                    match tournaments::create_tournament(&settings).await {
                        Ok(tournament) => link.send_message(Msg::Created(tournament)),
                        Err(error) => {
                            let code = crate::services::api::error_code(&error);
                            let text = error_text(error);
                            let text = tournaments::club_hosting_refusal(code.as_deref(), &text).unwrap_or(text);
                            link.send_message(Msg::Failed(text));
                        }
                    }
                });
                true
            }
            Msg::Created(tournament) => {
                if !self.register_me {
                    self.busy = false;
                    ctx.props().on_created.emit(tournament);
                    return false;
                }
                // The creator is not entered by creating: register separately.
                let link = ctx.link().clone();
                wasm_bindgen_futures::spawn_local(async move {
                    match tournaments::register(&tournament.id).await {
                        Ok(registered) => link.send_message(Msg::Registered(registered, Ok(()))),
                        Err(error) => {
                            link.send_message(Msg::Registered(tournament, Err(error_text(error))))
                        }
                    }
                });
                false
            }
            Msg::Registered(tournament, result) => {
                self.busy = false;
                match result {
                    Ok(()) => {
                        ctx.props().on_created.emit(tournament);
                        false
                    }
                    Err(error) => {
                        self.created_unregistered = Some((tournament, error));
                        true
                    }
                }
            }
            Msg::Failed(error) => {
                self.busy = false;
                self.server_error = Some(if error.contains("Invalid tournament settings") {
                    "The server did not accept these settings. Check the values and try again.".to_string()
                } else {
                    error
                });
                true
            }
            Msg::Close => {
                if !self.busy {
                    match self.created_unregistered.take() {
                        Some((tournament, _)) => ctx.props().on_created.emit(tournament),
                        None => ctx.props().on_close.emit(()),
                    }
                }
                false
            }
        }
    }

    fn view(&self, ctx: &Context<Self>) -> Html {
        let link = ctx.link();
        let busy = self.busy;
        let close = link.callback(|_: MouseEvent| Msg::Close);
        let on_keydown = link.batch_callback(|event: KeyboardEvent| (event.key() == "Escape").then_some(Msg::Close));
        let wrap_to = |target: &NodeRef| {
            let target = target.clone();
            Callback::from(move |_: FocusEvent| focus_node(&target))
        };

        if let Some((tournament, error)) = &self.created_unregistered {
            return html! {
                <div class="lobby-overlay" onkeydown={on_keydown}>
                    <div class="lobby-dialog create-tournament-dialog" role="alertdialog" aria-modal="true" aria-labelledby="create-tournament-title">
                        <span class="focus-sentinel" tabindex="0" aria-hidden="true" onfocus={wrap_to(&self.submit_button)}></span>
                        <header class="lobby-dialog-head">
                            <h3 id="create-tournament-title">{"Tournament created"}</h3>
                        </header>
                        <div class="lobby-dialog-body">
                            <div class="lobby-notice error in-dialog" role="alert">
                                {format!("\"{}\" was created, but you could not be registered: {}", tournament.name, error)}
                            </div>
                            <p class="lobby-hint">{"You can register from the tournament's page."}</p>
                        </div>
                        <footer class="lobby-dialog-foot">
                            <button ref={self.submit_button.clone()} type="button" class="lobby-btn primary" onclick={close} autofocus=true>
                                {"Open the tournament"}
                            </button>
                        </footer>
                        <span class="focus-sentinel" tabindex="0" aria-hidden="true" onfocus={wrap_to(&self.submit_button)}></span>
                    </div>
                </div>
            };
        }

        let field = |field: Field, id: &'static str, label: &'static str, kind: &'static str, hint: Option<String>, node: Option<NodeRef>| {
            let error = self.shown_error(field);
            let error_id = format!("{}-error", id);
            let numeric = !matches!(field, Field::Name | Field::Prizes | Field::StartsAt);
            html! {
                <div class={classes!("lobby-field", error.is_some().then_some("invalid"))}>
                    <label for={id}>{label}</label>
                    <input
                        ref={node.unwrap_or_default()}
                        {id}
                        class="lobby-input"
                        type={kind}
                        inputmode={ if numeric { "numeric" } else { "text" } }
                        autocomplete="off"
                        value={self.value(field).to_string()}
                        disabled={busy}
                        aria-invalid={error.is_some().to_string()}
                        aria-describedby={error.is_some().then(|| error_id.clone())}
                        oninput={link.callback(move |event: InputEvent| Msg::Edit(field, input_value(&event)))}
                        onblur={link.callback(move |_: FocusEvent| Msg::Touch(field))}
                    />
                    if let Some(message) = error {
                        <p class="lobby-field-error" id={error_id} role="alert">{message}</p>
                    } else if let Some(hint) = hint {
                        <p class="lobby-hint">{hint}</p>
                    }
                </div>
            }
        };
        let option = |name: &'static str, key: &'static str, title: &'static str, description: &'static str, checked: bool, msg: fn(&'static str) -> Msg| {
            html! {
                <label class={classes!("game-option", checked.then_some("selected"))}>
                    <input type="radio" {name} value={key} {checked} onchange={link.callback(move |_: Event| msg(key))} />
                    <span class="game-option-text">
                        <span class="game-option-name">{title}</span>
                        <span class="game-option-desc">{description}</span>
                    </span>
                </label>
            }
        };

        let buy_in = whole(&self.buy_in);
        let entrants = whole(&self.max_players);
        let seats = whole(&self.seats_per_table);
        let tables_hint = match (entrants, seats) {
            (Some(entrants), Some(seats)) if seats > 0 => {
                let tables = (entrants + seats - 1) / seats;
                Some(format!("{} table{} when full (the most is {})", tables, if tables == 1 { "" } else { "s" }, MAX_TABLES))
            }
            _ => None,
        };
        let pool_hint = match (buy_in, entrants) {
            (Some(buy_in), Some(entrants)) => Some(format!(
                "Everyone starts with {} chips. A full field makes a prize pool of {}.",
                chips(buy_in),
                chips(buy_in * entrants)
            )),
            _ => None,
        };
        let prizes_now = parse_prizes(&self.prizes);
        let cannot_afford = match (ctx.props().bankroll, buy_in) {
            (Some(bankroll), Some(buy_in)) if self.register_me && buy_in > bankroll => Some(bankroll),
            _ => None,
        };
        let starts_preview = self
            .scheduled
            .then(|| parse_datetime_local(&self.starts_at))
            .flatten()
            .map(local_time);
        let invalid = self.invalid_count();

        html! {
            <div class="lobby-overlay" onclick={close.clone()} onkeydown={on_keydown}>
                <form
                    class="lobby-dialog create-tournament-dialog"
                    role="dialog"
                    aria-modal="true"
                    aria-labelledby="create-tournament-title"
                    novalidate=true
                    onsubmit={link.callback(|event: SubmitEvent| { event.prevent_default(); Msg::Submit })}
                    onclick={|event: MouseEvent| event.stop_propagation()}
                >
                    <span class="focus-sentinel" tabindex="0" aria-hidden="true" onfocus={wrap_to(&self.submit_button)}></span>
                    <header class="lobby-dialog-head">
                        <div>
                            if let Some((_, club_name)) = &ctx.props().club {
                                <h3 id="create-tournament-title">{"New club tournament"}</h3>
                                <p class="lobby-dialog-sub">{format!("For active members of {} only: it is not in the public tournament list. One buy-in each, no rebuys or late entry.", club_name)}</p>
                            } else {
                                <h3 id="create-tournament-title">{"Create a tournament"}</h3>
                                <p class="lobby-dialog-sub">{"One buy-in each, no rebuys or late entry. Play continues until one player has all the chips."}</p>
                            }
                        </div>
                        <button ref={self.close_button.clone()} type="button" class="lobby-dialog-close" aria-label="Close" disabled={busy} onclick={close.clone()}>{"×"}</button>
                    </header>

                    <div class="lobby-dialog-body">
                        if let Some(error) = &self.server_error {
                            <div class="lobby-notice error in-dialog" role="alert">{error}</div>
                        }

                        { field(Field::Name, "tournament-name", "Name", "text", None, Some(self.name_input.clone())) }

                        <fieldset class="lobby-fieldset" disabled={busy}>
                            <legend>{"Game"}</legend>
                            <div class="game-options">
                                { option("tournament-game", "texas_holdem", "Texas Hold'em", "Two hole cards each", self.game_type == "texas_holdem", Msg::SetGame) }
                                { option("tournament-game", "omaha", "Omaha", "Four hole cards; use exactly two", self.game_type == "omaha", Msg::SetGame) }
                            </div>
                            <div class="game-options tournament-betting">
                                { option("tournament-betting", "no_limit", "No-limit", "Bet any amount up to your stack", self.betting == "no_limit", Msg::SetBetting) }
                                { option("tournament-betting", "pot_limit", "Pot-limit", "Bets are capped at the size of the pot", self.betting == "pot_limit", Msg::SetBetting) }
                            </div>
                        </fieldset>

                        <fieldset class="lobby-fieldset" disabled={busy}>
                            <legend>{"Field"}</legend>
                            <div class="lobby-field-row">
                                { field(Field::BuyIn, "tournament-buy-in", "Buy-in (chips)", "text", Some(format!("{} to {}", chips(MIN_BUY_IN), chips(MAX_BUY_IN))), None) }
                                { field(Field::MaxPlayers, "tournament-max-players", "Entrants (most)", "text", Some(format!("{} to {}", MIN_ENTRANTS, MAX_ENTRANTS)), None) }
                            </div>
                            <div class="lobby-field-row">
                                { field(Field::SeatsPerTable, "tournament-seats", "Seats per table", "text", tables_hint.or_else(|| Some(format!("{} to {}", MIN_SEATS_PER_TABLE, MAX_SEATS_PER_TABLE))), None) }
                                { field(Field::MinPlayers, "tournament-min-players", "Players needed to start", "text", Some("At least 2, and at least one per prize".to_string()), None) }
                            </div>
                            if let Some(hint) = pool_hint {
                                <p class="lobby-hint">{hint}</p>
                            }
                        </fieldset>

                        <fieldset class="lobby-fieldset" disabled={busy}>
                            <legend>{"Prizes"}</legend>
                            <div class="preset-row" role="group" aria-label="Payout presets">
                                { for PAYOUT_PRESETS.iter().map(|(label, value)| {
                                    let selected = prizes_now == parse_prizes(value);
                                    html! {
                                        <button type="button" class={classes!("preset-btn", selected.then_some("selected"))}
                                            aria-pressed={selected.to_string()}
                                            onclick={link.callback(move |_: MouseEvent| Msg::Edit(Field::Prizes, value.to_string()))}>
                                            {*label}
                                        </button>
                                    }
                                }) }
                            </div>
                            { field(Field::Prizes, "tournament-prizes", "Share of the prize pool per place (%)", "text",
                                Some("First place first, for example 50, 30, 20. Whole numbers that total 100.".to_string()), None) }
                        </fieldset>

                        <fieldset class="lobby-fieldset" disabled={busy}>
                            <legend>{"Blinds and clock"}</legend>
                            <div class="lobby-field-row">
                                { field(Field::BigBlind, "tournament-big-blind", "Starting big blind", "text", Some("The small blind is half. Blinds double each level.".to_string()), None) }
                                { field(Field::HandsPerLevel, "tournament-hands-per-level", "Rounds per level", "text", Some(format!("1 to {}", MAX_HANDS_PER_LEVEL)), None) }
                            </div>
                            { field(Field::Clock, "tournament-clock", "Seconds to act", "text", Some(format!("{} to {}", MIN_CLOCK_SECONDS, MAX_CLOCK_SECONDS)), None) }
                        </fieldset>

                        <fieldset class="lobby-fieldset" disabled={busy}>
                            <legend>{"Start"}</legend>
                            <div class="game-options">
                                <label class={classes!("game-option", (!self.scheduled).then_some("selected"))}>
                                    <input type="radio" name="tournament-start" value="on-demand" checked={!self.scheduled}
                                        onchange={link.callback(|_: Event| Msg::SetScheduled(false))} />
                                    <span class="game-option-text">
                                        <span class="game-option-name">{"When full"}</span>
                                        <span class="game-option-desc">{"Or when you start it, once enough players have registered"}</span>
                                    </span>
                                </label>
                                <label class={classes!("game-option", self.scheduled.then_some("selected"))}>
                                    <input type="radio" name="tournament-start" value="scheduled" checked={self.scheduled}
                                        onchange={link.callback(|_: Event| Msg::SetScheduled(true))} />
                                    <span class="game-option-text">
                                        <span class="game-option-name">{"At a set time"}</span>
                                        <span class="game-option-desc">{"Starts by itself; a full field can have a waiting list"}</span>
                                    </span>
                                </label>
                            </div>
                            if self.scheduled {
                                { field(Field::StartsAt, "tournament-starts-at", "Start time (your local time)", "datetime-local",
                                    Some(match starts_preview {
                                        Some(preview) => format!("{}. If too few players have registered by then, everyone is refunded.", preview),
                                        None => format!("Up to {} days ahead.", MAX_SCHEDULE_DAYS),
                                    }), None) }
                            } else {
                                <p class="lobby-hint">
                                    {format!("If it has not started within {} minutes, it is cancelled and every entry is refunded.", UNSTARTED_EXPIRY_MINUTES)}
                                </p>
                            }
                        </fieldset>

                        <label class="filter-check tournament-register-me">
                            <input type="checkbox" id="tournament-register-me" checked={self.register_me} disabled={busy}
                                onchange={link.callback(|event: Event| {
                                    let input: web_sys::HtmlInputElement = event.target_unchecked_into();
                                    Msg::SetRegisterMe(input.checked())
                                })} />
                            <span>
                                { match buy_in {
                                    Some(buy_in) => format!("Register me too (reserves {} chips from my bankroll)", chips(buy_in)),
                                    None => "Register me too".to_string(),
                                } }
                            </span>
                        </label>
                        if let Some(bankroll) = cannot_afford {
                            <p class="lobby-hint warning" role="status">
                                {format!("Your bankroll is {} chips, less than this buy-in: the tournament can be created, but you will not be registered.", chips(bankroll))}
                            </p>
                        } else if !self.register_me {
                            <p class="lobby-hint">{"Creating a tournament does not enter you. You can register later from its page."}</p>
                        }
                    </div>

                    <footer class="lobby-dialog-foot">
                        if self.submitted && invalid > 0 {
                            <span class="lobby-foot-error" role="alert">
                                {format!("{} field{} need{} attention", invalid, if invalid == 1 { "" } else { "s" }, if invalid == 1 { "s" } else { "" })}
                            </span>
                        }
                        <button type="button" class="lobby-btn ghost" disabled={busy} onclick={close}>{"Cancel"}</button>
                        <button ref={self.submit_button.clone()} type="submit" class="lobby-btn primary create-tournament-submit" disabled={busy}>
                            { if busy { "Creating…" } else { "Create tournament" } }
                        </button>
                    </footer>
                    <span class="focus-sentinel" tabindex="0" aria-hidden="true" onfocus={wrap_to(&self.close_button)}></span>
                </form>
            </div>
        }
    }
}
