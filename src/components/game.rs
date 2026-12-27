// Game table page, driven by the serverless backend.
//
// Flow: load the table (`GET /api/tables/:id`), take a seat if we do not have
// one (`POST /api/tables/:id/join`), then open the table WebSocket and render
// whatever state the table broadcasts.
use gloo_timers::callback::Timeout;
use serde_json::json;
use web_sys::HtmlInputElement;
use yew::prelude::*;
use yew_router::prelude::*;

use crate::services::protocol::{CardDto, GameStateDto, PlayerDto, TableConfig, TableEvent, TableSnapshot};
use crate::services::websocket_service::TableSocket;
use crate::services::{auth_service, table_service};
use crate::types::{AppRoute, PokerError, User};

const MAX_RECONNECTS: u32 = 5;
const MAX_RESEAT_ATTEMPTS: u8 = 3;
const MAX_LOG_LINES: usize = 60;

#[derive(Properties, PartialEq)]
pub struct GamePageProps {
    pub room_id: String,
}

// Playing Card Component
#[derive(Properties, PartialEq)]
pub struct CardProps {
    pub suit: String,
    pub rank: String,
    pub face_up: bool,
    #[prop_or_default]
    pub red: bool,
    #[prop_or_default]
    pub classes: Classes,
}

#[function_component(PlayingCard)]
pub fn playing_card(props: &CardProps) -> Html {
    let card_classes = classes!(
        "pp-playing-card",
        if props.face_up { "face-up" } else { "face-down" },
        if props.red { "red" } else { "black" },
        props.classes.clone()
    );

    html! {
        <div class={card_classes}>
            if props.face_up {
                <div class="pp-card-face">
                    <div class="pp-card-rank">{&props.rank}</div>
                    <div class="pp-card-suit">{&props.suit}</div>
                </div>
            } else {
                <div class="pp-card-back"></div>
            }
        </div>
    }
}

fn card_view(card: &CardDto, class: &'static str) -> Html {
    html! {
        <PlayingCard
            suit={card.suit_symbol().to_string()}
            rank={card.rank.clone()}
            face_up={true}
            red={card.is_red()}
            classes={classes!(class)}
        />
    }
}

fn card_back(class: &'static str) -> Html {
    html! { <PlayingCard suit="" rank="" face_up={false} classes={classes!(class)} /> }
}

#[derive(PartialEq)]
enum Stage {
    Loading,
    NotFound,
    /// Not seated yet: ask for a buy-in.
    BuyIn,
    Joining,
    /// Seated; the table socket drives the view.
    Live,
    Failed(String),
}

#[derive(Clone, PartialEq)]
enum LogKind {
    Action,
    Chat,
    System,
}

#[derive(Clone, PartialEq)]
struct LogLine {
    kind: LogKind,
    who: String,
    text: String,
}

pub struct GamePage {
    user: Option<User>,
    stage: Stage,
    config: Option<TableConfig>,
    players: Vec<PlayerDto>,
    game: Option<GameStateDto>,
    hole_cards: Vec<CardDto>,
    socket: Option<TableSocket>,
    connected: bool,
    reconnects: u32,
    retry: Option<Timeout>,
    buy_in: i64,
    raise_to: i64,
    chat_input: String,
    log: Vec<LogLine>,
    error: Option<String>,
    // See `maybe_start_hand`.
    reseat_attempts: u8,
    reseat_pending: bool,
    leaving: bool,
}

pub enum GameMsg {
    Loaded(Result<Option<TableSnapshot>, String>),
    SetBuyIn(String),
    SubmitBuyIn,
    Joined(Result<(), String>),
    Event(TableEvent),
    Reconnect,
    Act(&'static str),
    Raise,
    AllIn,
    SetRaise(String),
    SetChat(String),
    SendChat,
    Leave,
    Left,
    DismissError,
}

fn error_text(error: PokerError) -> String {
    match error {
        PokerError::GameError(message)
        | PokerError::AuthenticationError(message)
        | PokerError::NetworkError(message)
        | PokerError::WebSocketError(message) => message,
        other => other.to_string(),
    }
}

impl Component for GamePage {
    type Message = GameMsg;
    type Properties = GamePageProps;

    fn create(ctx: &Context<Self>) -> Self {
        let user = auth_service::stored_user().filter(|_| auth_service::is_signed_in());
        let mut page = Self {
            user,
            stage: Stage::Loading,
            config: None,
            players: Vec::new(),
            game: None,
            hole_cards: Vec::new(),
            socket: None,
            connected: false,
            reconnects: 0,
            retry: None,
            buy_in: 0,
            raise_to: 0,
            chat_input: String::new(),
            log: Vec::new(),
            error: None,
            reseat_attempts: 0,
            reseat_pending: false,
            leaving: false,
        };
        if page.user.is_some() {
            page.load_table(ctx);
        } else if let Some(navigator) = ctx.link().navigator() {
            navigator.push(&AppRoute::Login);
        }
        page
    }

    fn update(&mut self, ctx: &Context<Self>, msg: Self::Message) -> bool {
        match msg {
            GameMsg::Loaded(Ok(Some(snapshot))) => {
                table_service::remember_table(&ctx.props().room_id);
                if let Some(config) = &snapshot.config {
                    if self.buy_in == 0 {
                        self.buy_in = config.min_buy_in;
                    }
                }
                self.config = snapshot.config;
                self.players = snapshot.players;
                if self.my_seat().is_some() {
                    self.stage = Stage::Live;
                    self.open_socket(ctx);
                } else {
                    self.stage = Stage::BuyIn;
                }
                true
            }
            GameMsg::Loaded(Ok(None)) => {
                table_service::forget_table(&ctx.props().room_id);
                self.stage = Stage::NotFound;
                true
            }
            GameMsg::Loaded(Err(error)) => {
                if self.stage == Stage::Live {
                    // A reload during reconnection failed; keep trying.
                    self.schedule_reconnect(ctx);
                } else {
                    self.stage = Stage::Failed(error);
                }
                true
            }
            GameMsg::SetBuyIn(value) => {
                if let Ok(amount) = value.parse::<i64>() {
                    self.buy_in = amount;
                }
                true
            }
            GameMsg::SubmitBuyIn => {
                let Some(config) = &self.config else { return false };
                if self.buy_in < config.min_buy_in || self.buy_in > config.max_buy_in {
                    self.error = Some(format!(
                        "Buy-in must be between ${} and ${}",
                        config.min_buy_in, config.max_buy_in
                    ));
                    return true;
                }
                self.error = None;
                self.stage = Stage::Joining;
                let table_id = ctx.props().room_id.clone();
                let buy_in = self.buy_in;
                let link = ctx.link().clone();
                wasm_bindgen_futures::spawn_local(async move {
                    let result = table_service::join_table(&table_id, buy_in).await;
                    link.send_message(GameMsg::Joined(result.map_err(error_text)));
                });
                true
            }
            GameMsg::Joined(Ok(())) => {
                self.stage = Stage::Live;
                self.reseat_attempts = 0;
                self.open_socket(ctx);
                true
            }
            GameMsg::Joined(Err(error)) => {
                self.stage = Stage::BuyIn;
                self.error = Some(error);
                true
            }
            GameMsg::Event(event) => self.handle_event(ctx, event),
            GameMsg::Reconnect => {
                self.retry = None;
                self.load_table(ctx);
                false
            }
            GameMsg::Act(action) => {
                self.send_action(action, None);
                false
            }
            GameMsg::Raise => {
                if let Some((_, _, my_bet)) = self.raise_bounds() {
                    let action = if self.game.as_ref().map_or(0, |g| g.current_bet) == 0 {
                        "bet"
                    } else {
                        "raise"
                    };
                    // The backend takes the chips added on top of what is
                    // already in front of the player.
                    self.send_action(action, Some(self.raise_to - my_bet));
                }
                false
            }
            GameMsg::AllIn => {
                if let Some((_, max_total, my_bet)) = self.raise_bounds() {
                    self.send_action("raise", Some(max_total - my_bet));
                }
                false
            }
            GameMsg::SetRaise(value) => {
                if let Ok(amount) = value.parse::<i64>() {
                    self.raise_to = amount;
                    if let Some((min_total, max_total, _)) = self.raise_bounds() {
                        self.raise_to = self.raise_to.clamp(min_total, max_total);
                    }
                }
                true
            }
            GameMsg::SetChat(value) => {
                self.chat_input = value;
                true
            }
            GameMsg::SendChat => {
                let message = self.chat_input.trim().to_string();
                if message.is_empty() {
                    return false;
                }
                if let (Some(socket), Some(user)) = (&self.socket, &self.user) {
                    socket.send(
                        "chat_message",
                        json!({ "playerId": user.id.to_string(), "message": message }),
                    );
                    self.chat_input.clear();
                }
                true
            }
            GameMsg::Leave => {
                self.leaving = true;
                self.socket = None;
                self.retry = None;
                let table_id = ctx.props().room_id.clone();
                let link = ctx.link().clone();
                wasm_bindgen_futures::spawn_local(async move {
                    // Not being seated any more is fine; leave either way.
                    let _ = table_service::leave_table(&table_id).await;
                    link.send_message(GameMsg::Left);
                });
                true
            }
            GameMsg::Left => {
                if let Some(navigator) = ctx.link().navigator() {
                    navigator.push(&AppRoute::Lobby);
                }
                false
            }
            GameMsg::DismissError => {
                self.error = None;
                true
            }
        }
    }

    fn changed(&mut self, ctx: &Context<Self>, old_props: &Self::Properties) -> bool {
        if ctx.props().room_id != old_props.room_id {
            self.socket = None;
            self.connected = false;
            self.players.clear();
            self.game = None;
            self.hole_cards.clear();
            self.log.clear();
            self.stage = Stage::Loading;
            self.load_table(ctx);
        }
        true
    }

    fn view(&self, ctx: &Context<Self>) -> Html {
        let link = ctx.link();
        html! {
            <div class="pp-game-page">
                <style>{GAME_STYLES}</style>
                { self.view_header(ctx) }
                if let Some(error) = &self.error {
                    <div class="game-error" role="alert">
                        <span>{error}</span>
                        <button onclick={link.callback(|_| GameMsg::DismissError)} aria-label="Dismiss">{"×"}</button>
                    </div>
                }
                {
                    match &self.stage {
                        Stage::Loading => html! { <div class="game-notice">{"Loading table..."}</div> },
                        Stage::NotFound => html! {
                            <div class="game-notice">
                                <h2>{"Table not found"}</h2>
                                <p>{"No table exists with this ID. It may have been closed."}</p>
                                <Link<AppRoute> to={AppRoute::Lobby} classes="game-btn">{"Back to lobby"}</Link<AppRoute>>
                            </div>
                        },
                        Stage::Failed(error) => html! {
                            <div class="game-notice">
                                <h2>{"Could not load the table"}</h2>
                                <p>{error}</p>
                                <button class="game-btn" onclick={link.callback(|_| GameMsg::Reconnect)}>{"Try again"}</button>
                            </div>
                        },
                        Stage::BuyIn | Stage::Joining => self.view_buy_in(ctx),
                        Stage::Live => self.view_table(ctx),
                    }
                }
            </div>
        }
    }
}

impl GamePage {
    fn my_id(&self) -> String {
        self.user.as_ref().map(|u| u.id.to_string()).unwrap_or_default()
    }

    fn me(&self) -> Option<&PlayerDto> {
        let my_id = self.my_id();
        self.players.iter().find(|p| p.id == my_id)
    }

    fn my_seat(&self) -> Option<i64> {
        self.me().map(|p| p.position)
    }

    fn is_my_turn(&self) -> bool {
        match (&self.game, self.me()) {
            (Some(game), Some(me)) => {
                game.is_betting_round()
                    && !me.is_folded
                    && game.current_player.as_deref() == Some(me.id.as_str())
            }
            _ => false,
        }
    }

    /// (minimum total bet, maximum total bet, chips already bet this round),
    /// or `None` when a bet or raise is not possible.
    fn raise_bounds(&self) -> Option<(i64, i64, i64)> {
        let game = self.game.as_ref()?;
        let me = self.me()?;
        let big_blind = self.config.as_ref().map_or(1, |c| c.big_blind).max(1);
        let max_total = me.current_bet + me.chips;
        if max_total <= game.current_bet {
            return None;
        }
        let min_total = (game.current_bet + big_blind).min(max_total);
        Some((min_total, max_total, me.current_bet))
    }

    fn load_table(&mut self, ctx: &Context<Self>) {
        let table_id = ctx.props().room_id.clone();
        let link = ctx.link().clone();
        wasm_bindgen_futures::spawn_local(async move {
            let result = table_service::get_table(&table_id).await;
            link.send_message(GameMsg::Loaded(result.map_err(error_text)));
        });
    }

    fn open_socket(&mut self, ctx: &Context<Self>) {
        self.connected = false;
        self.socket = None;
        match TableSocket::connect(
            &ctx.props().room_id,
            &self.my_id(),
            ctx.link().callback(GameMsg::Event),
        ) {
            Ok(socket) => self.socket = Some(socket),
            Err(error) => self.error = Some(error_text(error)),
        }
    }

    fn schedule_reconnect(&mut self, ctx: &Context<Self>) {
        if self.reconnects >= MAX_RECONNECTS {
            self.error = Some("Lost connection to the table. Reload the page to try again.".to_string());
            return;
        }
        self.reconnects += 1;
        let link = ctx.link().clone();
        let delay = 1_000 * self.reconnects.min(4);
        self.retry = Some(Timeout::new(delay, move || link.send_message(GameMsg::Reconnect)));
    }

    fn send_action(&self, action: &str, amount: Option<i64>) {
        if let Some(socket) = &self.socket {
            socket.send("player_action", json!({ "action": action, "amount": amount }));
        }
    }

    fn push_log(&mut self, kind: LogKind, who: &str, text: String) {
        self.log.push(LogLine { kind, who: who.to_string(), text });
        if self.log.len() > MAX_LOG_LINES {
            let overflow = self.log.len() - MAX_LOG_LINES;
            self.log.drain(..overflow);
        }
    }

    fn handle_event(&mut self, ctx: &Context<Self>, event: TableEvent) -> bool {
        match event {
            TableEvent::Connected => {
                self.connected = true;
                self.reconnects = 0;
                // Ask for a full sync so a reconnect mid-hand gets its hole cards back.
                if let Some(socket) = &self.socket {
                    socket.send("sync_state", json!({ "playerId": self.my_id() }));
                }
            }
            TableEvent::TableState { players, game } => {
                let was_my_turn = self.is_my_turn();
                self.players = players;
                self.game = game;
                if self.game.is_none() {
                    self.hole_cards.clear();
                }
                if self.me().is_none() && !self.reseat_pending {
                    // We are connected but no longer seated.
                    self.stage = Stage::BuyIn;
                }
                if self.is_my_turn() && !was_my_turn {
                    if let Some((min_total, _, _)) = self.raise_bounds() {
                        self.raise_to = min_total;
                    }
                }
                self.maybe_start_hand();
            }
            TableEvent::GameStarted => {
                self.hole_cards.clear();
                self.push_log(LogKind::System, "", "New hand".to_string());
            }
            TableEvent::HoleCards(cards) => self.hole_cards = cards,
            TableEvent::PlayerActed { username, action, amount, .. } => {
                let text = match amount {
                    Some(amount) if amount > 0 => format!("{} ${}", action, amount),
                    _ => action,
                };
                self.push_log(LogKind::Action, &username, text);
            }
            TableEvent::Chat { username, message } => {
                self.push_log(LogKind::Chat, &username, message);
            }
            TableEvent::StoodUp { chip_count, seat_index } => {
                if self.reseat_pending {
                    if let (Some(socket), Some(user)) = (&self.socket, &self.user) {
                        socket.send(
                            "join_table",
                            json!({
                                "playerId": user.id.to_string(),
                                "username": user.username,
                                "chipCount": chip_count,
                                "seatIndex": seat_index,
                            }),
                        );
                    }
                }
            }
            TableEvent::Seated => self.reseat_pending = false,
            TableEvent::GameEnded(message) => {
                self.game = None;
                self.hole_cards.clear();
                self.push_log(LogKind::System, "", message);
            }
            TableEvent::Error(error) => {
                self.reseat_pending = false;
                self.error = Some(error);
            }
            TableEvent::Closed(_, _) => {
                self.connected = false;
                self.socket = None;
                if self.leaving {
                    return false;
                }
                // Reload the table: that either reconnects us or, if the seat
                // is gone, returns to the buy-in step.
                self.schedule_reconnect(ctx);
            }
            TableEvent::Other(_) => return false,
        }
        true
    }

    /// The backend only deals a hand at the moment a player sits down while
    /// at least two seated players are connected. A player who sat through
    /// the REST join is not connected yet at that moment, so a table can sit
    /// idle with everyone ready. When that happens, the player in the highest
    /// seat stands up and sits back down over the socket, which triggers the
    /// deal.
    fn maybe_start_hand(&mut self) {
        if self.game.is_some()
            || self.reseat_pending
            || self.reseat_attempts >= MAX_RESEAT_ATTEMPTS
            || self.players.len() < 2
        {
            return;
        }
        let Some(my_seat) = self.my_seat() else { return };
        if self.players.iter().any(|p| p.position > my_seat) {
            return;
        }
        if let Some(socket) = &self.socket {
            self.reseat_pending = true;
            self.reseat_attempts += 1;
            socket.send("stand_up", json!({ "playerId": self.my_id() }));
        }
    }

    fn view_header(&self, ctx: &Context<Self>) -> Html {
        let link = ctx.link();
        let title = self
            .config
            .as_ref()
            .map(|c| c.name.clone())
            .unwrap_or_else(|| "Poker table".to_string());
        html! {
            <div class="pp-game-header">
                <div>
                    <h1 class="pp-room-title">{title}</h1>
                    <div class="table-id">
                        <label for="table-id-field">{"Table ID (share to invite)"}</label>
                        <input id="table-id-field" readonly=true value={ctx.props().room_id.clone()}
                            onclick={Callback::from(|e: MouseEvent| {
                                let input: HtmlInputElement = e.target_unchecked_into();
                                input.select();
                            })} />
                    </div>
                </div>
                <div class="pp-game-info">
                    if let Some(config) = &self.config {
                        <span class="pp-blinds">{format!("Blinds: ${}/${}", config.small_blind, config.big_blind)}</span>
                    }
                    if self.stage == Stage::Live {
                        <span class={classes!("conn", if self.connected { "on" } else { "off" })}>
                            { if self.connected { "● Connected" } else { "● Reconnecting..." } }
                        </span>
                    }
                    <button class="game-btn subtle" onclick={link.callback(|_| GameMsg::Leave)} disabled={self.leaving}>
                        { if self.stage == Stage::Live { "Leave table" } else { "Back to lobby" } }
                    </button>
                </div>
            </div>
        }
    }

    fn view_buy_in(&self, ctx: &Context<Self>) -> Html {
        let link = ctx.link();
        let Some(config) = &self.config else { return html! {} };
        let joining = self.stage == Stage::Joining;
        let full = self.players.len() >= config.max_players as usize;
        let on_submit = link.callback(|e: SubmitEvent| {
            e.prevent_default();
            GameMsg::SubmitBuyIn
        });
        let on_input = link.callback(|e: InputEvent| {
            let input: HtmlInputElement = e.target_unchecked_into();
            GameMsg::SetBuyIn(input.value())
        });
        html! {
            <div class="game-notice">
                <h2>{"Take a seat"}</h2>
                <p>{format!("{} of {} seats taken", self.players.len(), config.max_players)}</p>
                if full {
                    <p>{"This table is full."}</p>
                } else {
                    <form class="buy-in-form" onsubmit={on_submit}>
                        <label for="buy-in-field">
                            {format!("Buy-in (${} to ${})", config.min_buy_in, config.max_buy_in)}
                        </label>
                        <input id="buy-in-field" type="number"
                            min={config.min_buy_in.to_string()} max={config.max_buy_in.to_string()}
                            value={self.buy_in.to_string()} oninput={on_input} disabled={joining} />
                        <button type="submit" class="game-btn" disabled={joining}>
                            { if joining { "Sitting down..." } else { "Sit down" } }
                        </button>
                    </form>
                }
            </div>
        }
    }

    fn view_seat(&self, seat: i64, seat_count: i64, my_seat: i64) -> Html {
        // Seats are spread around an ellipse with our own seat at the bottom.
        let step = std::f64::consts::TAU / seat_count as f64;
        let angle = std::f64::consts::FRAC_PI_2 + (seat - my_seat) as f64 * step;
        let style = format!(
            "left: {:.1}%; top: {:.1}%;",
            50.0 + 47.0 * angle.cos(),
            50.0 + 45.0 * angle.sin()
        );
        let Some(player) = self.players.iter().find(|p| p.position == seat) else {
            return html! { <div class="seat empty" {style}>{"Open seat"}</div> };
        };

        let game = self.game.as_ref();
        let is_me = player.id == self.my_id();
        let is_turn = game.map_or(false, |g| {
            g.is_betting_round() && g.current_player.as_deref() == Some(player.id.as_str())
        });
        let is = |id: Option<&Option<String>>| id.and_then(|v| v.as_deref()) == Some(player.id.as_str());
        let is_dealer = is(game.map(|g| &g.dealer_id));
        let is_small_blind = is(game.map(|g| &g.small_blind_id));
        let is_big_blind = is(game.map(|g| &g.big_blind_id));
        let in_hand = game.is_some() && !player.is_folded;

        html! {
            <div class={classes!("seat", is_me.then_some("me"), is_turn.then_some("turn"), player.is_folded.then_some("folded"))} {style}>
                <div class="seat-tags">
                    if is_dealer { <span class="tag dealer" title="Dealer">{"D"}</span> }
                    if is_small_blind { <span class="tag">{"SB"}</span> }
                    if is_big_blind { <span class="tag">{"BB"}</span> }
                </div>
                <div class="seat-name">{ if is_me { format!("{} (you)", player.username) } else { player.username.clone() } }</div>
                <div class="seat-chips">{format!("${}", player.chips)}</div>
                <div class="seat-cards">
                    if is_me && !self.hole_cards.is_empty() {
                        { for self.hole_cards.iter().map(|card| card_view(card, "hand-card")) }
                    } else if in_hand {
                        { card_back("hand-card") }
                        { card_back("hand-card") }
                    }
                </div>
                if player.is_folded && game.is_some() {
                    <div class="seat-status">{"Folded"}</div>
                } else if player.current_bet > 0 {
                    <div class="seat-bet">{format!("Bet ${}", player.current_bet)}</div>
                }
            </div>
        }
    }

    fn view_table(&self, ctx: &Context<Self>) -> Html {
        let seat_count = self
            .config
            .as_ref()
            .map_or(6, |c| c.max_players as i64)
            .max(self.players.iter().map(|p| p.position + 1).max().unwrap_or(0))
            .max(2);
        let my_seat = self.my_seat().unwrap_or(0);

        html! {
            <div class="game-body">
                <div class="pp-poker-table-container">
                    <div class="pp-poker-table">
                        { for (0..seat_count).map(|seat| self.view_seat(seat, seat_count, my_seat)) }
                        <div class="pp-table-center">
                            {
                                match &self.game {
                                    Some(game) => html! {
                                        <>
                                            <div class="phase">{game.phase_label()}</div>
                                            <div class="cards-row">
                                                { for game.community_cards.iter().map(|card| card_view(card, "community-card")) }
                                                { for (game.community_cards.len()..5).map(|_| html! { <div class="card-slot"></div> }) }
                                            </div>
                                            <div class="pp-pot-display">{format!("Pot: ${}", game.pot)}</div>
                                        </>
                                    },
                                    None if self.players.len() < 2 => html! {
                                        <div class="phase">{"Waiting for another player to sit down"}</div>
                                    },
                                    None => html! { <div class="phase">{"Dealing the next hand..."}</div> },
                                }
                            }
                        </div>
                    </div>
                </div>
                <div class="game-side">
                    { self.view_actions(ctx) }
                    { self.view_log(ctx) }
                </div>
            </div>
        }
    }

    fn view_actions(&self, ctx: &Context<Self>) -> Html {
        let link = ctx.link();
        let (Some(game), Some(me)) = (&self.game, self.me()) else {
            return html! { <div class="pp-game-actions idle">{"No hand in progress"}</div> };
        };
        if !self.is_my_turn() {
            let waiting_on = game
                .current_player
                .as_ref()
                .and_then(|id| self.players.iter().find(|p| &p.id == id))
                .map(|p| p.username.clone());
            let text = match waiting_on {
                _ if me.is_folded => "You folded. Waiting for the next hand.".to_string(),
                Some(name) if game.is_betting_round() => format!("Waiting for {}", name),
                _ => "Waiting for the next hand".to_string(),
            };
            return html! { <div class="pp-game-actions idle">{text}</div> };
        }

        let to_call = (game.current_bet - me.current_bet).max(0);
        let can_call = to_call <= me.chips;
        let bounds = self.raise_bounds();
        let raise_label = if game.current_bet == 0 { "Bet" } else { "Raise to" };
        let on_raise_input = link.callback(|e: InputEvent| {
            let input: HtmlInputElement = e.target_unchecked_into();
            GameMsg::SetRaise(input.value())
        });

        html! {
            <div class="pp-game-actions">
                <div class="turn-banner">{"Your turn"}</div>
                <div class="action-row">
                    <button class="pp-action-btn pp-fold-btn" onclick={link.callback(|_| GameMsg::Act("fold"))}>{"Fold"}</button>
                    if to_call == 0 {
                        <button class="pp-action-btn pp-call-btn" onclick={link.callback(|_| GameMsg::Act("check"))}>{"Check"}</button>
                    } else {
                        <button class="pp-action-btn pp-call-btn" disabled={!can_call}
                            onclick={link.callback(|_| GameMsg::Act("call"))}>{format!("Call ${}", to_call)}</button>
                    }
                </div>
                if let Some((min_total, max_total, _)) = bounds {
                    <div class="action-row">
                        <input type="range" class="slider" aria-label="Bet amount"
                            min={min_total.to_string()} max={max_total.to_string()}
                            value={self.raise_to.clamp(min_total, max_total).to_string()}
                            oninput={on_raise_input.clone()} />
                        <input type="number" class="raise-input" aria-label="Bet amount"
                            min={min_total.to_string()} max={max_total.to_string()}
                            value={self.raise_to.clamp(min_total, max_total).to_string()}
                            oninput={on_raise_input} />
                    </div>
                    <div class="action-row">
                        <button class="pp-action-btn pp-raise-btn" onclick={link.callback(|_| GameMsg::Raise)}>
                            {format!("{} ${}", raise_label, self.raise_to.clamp(min_total, max_total))}
                        </button>
                        <button class="pp-action-btn allin-btn" onclick={link.callback(|_| GameMsg::AllIn)}>
                            {format!("All in ${}", max_total)}
                        </button>
                    </div>
                } else if !can_call {
                    <div class="action-note">{"You do not have enough chips to call."}</div>
                }
            </div>
        }
    }

    fn view_log(&self, ctx: &Context<Self>) -> Html {
        let link = ctx.link();
        let on_submit = link.callback(|e: SubmitEvent| {
            e.prevent_default();
            GameMsg::SendChat
        });
        let on_input = link.callback(|e: InputEvent| {
            let input: HtmlInputElement = e.target_unchecked_into();
            GameMsg::SetChat(input.value())
        });
        html! {
            <div class="game-log">
                <div class="log-lines" aria-live="polite">
                    if self.log.is_empty() {
                        <div class="log-line system">{"Table activity and chat appear here"}</div>
                    }
                    { for self.log.iter().rev().map(|line| match line.kind {
                        LogKind::System => html! { <div class="log-line system">{&line.text}</div> },
                        LogKind::Action => html! {
                            <div class="log-line action"><strong>{&line.who}</strong>{" "}{&line.text}</div>
                        },
                        LogKind::Chat => html! {
                            <div class="log-line chat"><strong>{&line.who}{":"}</strong>{" "}{&line.text}</div>
                        },
                    }) }
                </div>
                <form class="chat-form" onsubmit={on_submit}>
                    <input type="text" placeholder="Say something" aria-label="Chat message" maxlength="200"
                        value={self.chat_input.clone()} oninput={on_input} disabled={!self.connected} />
                    <button type="submit" class="game-btn" disabled={!self.connected}>{"Send"}</button>
                </form>
            </div>
        }
    }
}

const GAME_STYLES: &str = r#"
.pp-game-page { background: linear-gradient(135deg, #0f172a 0%, #1e293b 25%, #0f5132 75%, #134e4a 100%); min-height: 100vh; display: flex; flex-direction: column; color: #f1f5f9; }
.pp-game-header { background: rgba(15, 23, 42, 0.95); border-bottom: 2px solid rgba(251, 191, 36, 0.3); padding: 3.25rem 2rem 1rem; display: flex; justify-content: space-between; align-items: center; gap: 1rem; flex-wrap: wrap; }
.pp-game-header .pp-room-title { color: #fbbf24; font-size: 1.6rem !important; line-height: 1.2; font-weight: 700; margin: 0 0 0.3rem; }
.table-id { display: flex; gap: 0.5rem; align-items: center; font-size: 0.8rem; color: #94a3b8; }
.table-id input { width: 21rem; max-width: 60vw; background: #0f172a; color: #cbd5e1; border: 1px solid #334155; border-radius: 6px; padding: 0.25rem 0.5rem; font-family: monospace; font-size: 0.8rem; }
.pp-game-info { display: flex; gap: 1.25rem; align-items: center; color: #cbd5e1; font-weight: 600; flex-wrap: wrap; }
.conn.on { color: #34d399; } .conn.off { color: #fbbf24; }
.game-btn { background: linear-gradient(135deg, #059669, #047857); color: #fff; border: none; padding: 0.6rem 1.1rem; border-radius: 8px; font-weight: 600; cursor: pointer; text-decoration: none; display: inline-block; }
.game-btn.subtle { background: #334155; }
.game-btn:disabled, .pp-action-btn:disabled { opacity: 0.5; cursor: not-allowed; }
.game-error { margin: 1rem 2rem 0; padding: 0.75rem 1rem; background: rgba(220, 38, 38, 0.2); border: 1px solid #dc2626; border-radius: 8px; display: flex; justify-content: space-between; align-items: center; gap: 1rem; }
.game-error button { background: none; border: none; color: #fff; font-size: 1.2rem; cursor: pointer; }
.game-notice { margin: 3rem auto; padding: 2rem; max-width: 28rem; text-align: center; background: rgba(15, 23, 42, 0.85); border: 1px solid #334155; border-radius: 12px; }
.game-notice h2 { color: #fbbf24; margin-top: 0; }
.buy-in-form { display: flex; flex-direction: column; gap: 0.75rem; margin-top: 1rem; }
.buy-in-form input { padding: 0.6rem; border-radius: 8px; border: 1px solid #475569; background: #0f172a; color: #f1f5f9; font-size: 1rem; text-align: center; }
.game-body { flex: 1; display: flex; gap: 1.5rem; padding: 1.5rem 2rem 2rem; align-items: flex-start; flex-wrap: wrap; }
.pp-poker-table-container { flex: 3; min-width: 320px; padding: 4.5rem 3.5rem; }
.pp-poker-table { position: relative; width: 100%; max-width: 820px; aspect-ratio: 8 / 5; margin: 0 auto; background: radial-gradient(ellipse at center, #15803d 0%, #166534 60%, #14532d 100%); border: 10px solid #78350f; border-radius: 50%; box-shadow: 0 0 50px rgba(16, 185, 129, 0.3), inset 0 0 40px rgba(0, 0, 0, 0.45); }
.pp-table-center { position: absolute; left: 50%; top: 50%; transform: translate(-50%, -50%); display: flex; flex-direction: column; align-items: center; gap: 0.6rem; text-align: center; }
.phase { color: #f9fafb; font-weight: 600; text-shadow: 0 1px 2px rgba(0, 0, 0, 0.7); }
.cards-row { display: flex; gap: 6px; }
.card-slot { width: 44px; height: 62px; border: 1px dashed rgba(255, 255, 255, 0.25); border-radius: 6px; }
.pp-pot-display { background: rgba(0, 0, 0, 0.55); color: #fbbf24; font-weight: 700; padding: 0.3rem 0.9rem; border-radius: 999px; }
.pp-playing-card { width: 44px; height: 62px; border-radius: 6px; box-shadow: 0 2px 4px rgba(0, 0, 0, 0.35); overflow: hidden; flex: none; }
.pp-playing-card.hand-card { width: 36px; height: 50px; }
.pp-playing-card .pp-card-face { background: #fff; color: #1f2937; width: 100%; height: 100%; display: flex; flex-direction: column; align-items: center; justify-content: center; font-weight: 700; line-height: 1.1; }
.pp-playing-card.red .pp-card-face { color: #dc2626; }
.pp-playing-card .pp-card-rank { font-size: 1rem; } .pp-playing-card .pp-card-suit { font-size: 0.95rem; }
.pp-playing-card .pp-card-back { width: 100%; height: 100%; background: repeating-linear-gradient(45deg, #1e40af, #1e40af 4px, #3b82f6 4px, #3b82f6 8px); border: 2px solid #fff; border-radius: 6px; box-sizing: border-box; }
.seat { position: absolute; transform: translate(-50%, -50%); min-width: 104px; padding: 0.5rem 0.6rem; text-align: center; background: rgba(15, 23, 42, 0.92); border: 2px solid rgba(16, 185, 129, 0.5); border-radius: 12px; z-index: 2; }
.seat.empty { border-style: dashed; border-color: rgba(148, 163, 184, 0.5); color: rgba(203, 213, 225, 0.7); font-size: 0.8rem; background: rgba(30, 41, 59, 0.6); }
.seat.me { border-color: #fbbf24; }
.seat.turn { box-shadow: 0 0 0 3px #fbbf24, 0 0 18px rgba(251, 191, 36, 0.8); }
.seat.folded { opacity: 0.55; }
.seat-tags { position: absolute; top: -10px; right: -6px; display: flex; gap: 2px; }
.tag { background: #475569; color: #fff; font-size: 0.65rem; font-weight: 700; border-radius: 999px; padding: 1px 6px; }
.tag.dealer { background: #fbbf24; color: #1f2937; }
.seat-name { color: #fbbf24; font-weight: 700; font-size: 0.85rem; max-width: 9rem; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.seat-chips { color: #34d399; font-family: monospace; font-size: 0.85rem; }
.seat-cards { display: flex; gap: 3px; justify-content: center; margin-top: 0.3rem; min-height: 4px; }
.seat-bet { color: #fca5a5; font-size: 0.8rem; font-weight: 700; margin-top: 0.2rem; }
.seat-status { color: #94a3b8; font-size: 0.75rem; margin-top: 0.2rem; }
.game-side { flex: 1; min-width: 280px; display: flex; flex-direction: column; gap: 1rem; }
.pp-game-actions { background: rgba(0, 0, 0, 0.6); border-radius: 12px; padding: 1rem; display: flex; flex-direction: column; gap: 0.7rem; }
.pp-game-actions.idle { color: #cbd5e1; text-align: center; }
.turn-banner { color: #fbbf24; font-weight: 700; text-align: center; }
.action-row { display: flex; gap: 0.6rem; align-items: center; }
.pp-action-btn { flex: 1; color: #fff; border: none; padding: 0.75rem 0.5rem; border-radius: 8px; font-weight: 700; cursor: pointer; }
.pp-fold-btn { background: linear-gradient(135deg, #dc2626, #b91c1c); }
.pp-call-btn { background: linear-gradient(135deg, #059669, #047857); }
.pp-raise-btn { background: linear-gradient(135deg, #d97706, #b45309); }
.allin-btn { background: linear-gradient(135deg, #7c3aed, #5b21b6); }
.slider { flex: 1; }
.raise-input { width: 6rem; padding: 0.4rem; border-radius: 6px; border: 1px solid #475569; background: #0f172a; color: #f1f5f9; }
.action-note { color: #fca5a5; font-size: 0.85rem; text-align: center; }
.game-log { background: rgba(15, 23, 42, 0.85); border: 1px solid #334155; border-radius: 12px; padding: 0.75rem; display: flex; flex-direction: column; gap: 0.6rem; }
.log-lines { height: 220px; overflow-y: auto; display: flex; flex-direction: column; gap: 0.25rem; font-size: 0.85rem; }
.log-line.system { color: #94a3b8; font-style: italic; }
.log-line.action { color: #cbd5e1; } .log-line.chat { color: #f1f5f9; }
.log-line strong { color: #fbbf24; }
.chat-form { display: flex; gap: 0.5rem; }
.chat-form input { flex: 1; padding: 0.5rem; border-radius: 8px; border: 1px solid #475569; background: #0f172a; color: #f1f5f9; }
"#;
