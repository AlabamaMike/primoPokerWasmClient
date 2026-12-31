//! The hand player of `/hands/:id/replay` (Phase 6C): the table as it stood
//! at each step of a finished hand, seen from the player's own seat.
//!
//! Privacy: the replay (which holds the player's own hole cards) arrives as
//! a prop and lives in this component only. Nothing here writes to storage,
//! the address or the console. The only private cards ever drawn are
//! `hero.cards`; other players' cards appear at the result and only when
//! `settlement.showdown` holds them.
//!
//! Honesty: equity is shown as the service words it (an estimate unless
//! exact), beside the call price, with the fixed text on what it leaves out.
//! The two figures are never compared, coloured or turned into advice.

mod model;
mod verify;

use std::collections::HashMap;

use gloo_events::{EventListener, EventListenerOptions};
use gloo_timers::callback::Interval;
use wasm_bindgen::JsCast;
use web_sys::HtmlInputElement;
use yew::prelude::*;

use super::view::{card_back, card_face, seat_position};
use crate::components::cosmetics::{FramedAvatar, TitleText};
use crate::services::protocol::CardDto;
use crate::services::replay_service::{
    self, chips_text, price_text, CardSource, Equity, Replay, ReplayError, CALL_PRICE_EXPLAINED, EQUITY_EXPLAINED, EQUITY_LIMITS,
};
use model::{cards_text, phase_name, signed, SeatCards, SeatView, Step, Steps, TableView};

/// Milliseconds per step for each speed choice.
const SPEEDS: [(u32, &str); 3] = [(2_400, "Slow"), (1_300, "Normal"), (600, "Fast")];

#[derive(Properties, PartialEq)]
pub struct HandReplayProps {
    pub replay: Replay,
    pub game_id: String,
}

enum Figure {
    Loading,
    Ready(Box<Equity>),
    Failed(ReplayError),
}

pub enum ReplayMsg {
    Go(usize),
    Back,
    Forward,
    TogglePlay,
    Tick,
    Speed(u32),
    Select(usize),
    Figure(usize, Result<Equity, ReplayError>),
    Key(KeyboardEvent),
}

pub struct HandReplay {
    pos: usize,
    playing: bool,
    speed: u32,
    timer: Option<Interval>,
    /// The own decision whose equity panel is open.
    selected: Option<usize>,
    figures: HashMap<usize, Figure>,
    /// The server said the cards of this hand cannot be read (422).
    cards_unavailable: bool,
    steps_ref: NodeRef,
    bar_ref: NodeRef,
    _keys: Option<EventListener>,
    _resize: Option<EventListener>,
}

/// The attribute on `<html>` that says the playback bar is fixed to the
/// bottom of the screen, and the custom property holding its height.
const BAR_ATTRIBUTE: &str = "data-pp-replay-bar";
const BAR_PROPERTY: &str = "--pp-replay-bar";

fn root() -> Option<web_sys::HtmlElement> {
    web_sys::window()?.document()?.document_element()?.dyn_into::<web_sys::HtmlElement>().ok()
}

/// While the playback controls are a bar fixed to the bottom of the screen
/// (narrow layouts), tell the page how tall it is: the stylesheet then keeps
/// that much room after the last content and scrolls focused controls clear
/// of it. Nothing is reserved when the controls sit in the side column.
fn reserve_bar_room(bar: &NodeRef) {
    let Some(root) = root() else { return };
    let height = bar.cast::<web_sys::HtmlElement>().and_then(|bar| {
        let style = web_sys::window()?.get_computed_style(&bar).ok().flatten()?;
        (style.get_property_value("position").ok()? == "fixed").then(|| bar.offset_height())
    });
    match height {
        Some(height) if height > 0 => {
            let _ = root.set_attribute(BAR_ATTRIBUTE, "fixed");
            let _ = root.style().set_property(BAR_PROPERTY, &format!("{}px", height));
        }
        _ => release_bar_room(),
    }
}

fn release_bar_room() {
    if let Some(root) = root() {
        let _ = root.remove_attribute(BAR_ATTRIBUTE);
        let _ = root.style().remove_property(BAR_PROPERTY);
    }
}

/// Keys pressed on a control that uses them itself are left alone.
fn key_belongs_to_control(event: &KeyboardEvent, key: &str) -> bool {
    if super::typing_target(event) {
        return true;
    }
    let Some(element) = event.target().and_then(|target| target.dyn_into::<web_sys::Element>().ok()) else {
        return false;
    };
    let tag = element.tag_name().to_ascii_lowercase();
    key == " " && matches!(tag.as_str(), "button" | "a" | "summary")
}

impl HandReplay {
    fn stop(&mut self) {
        self.playing = false;
        self.timer = None;
    }

    fn start(&mut self, ctx: &Context<Self>) {
        let link = ctx.link().clone();
        self.playing = true;
        self.timer = Some(Interval::new(self.speed, move || link.send_message(ReplayMsg::Tick)));
    }

    fn reset(&mut self, ctx: &Context<Self>) {
        self.stop();
        self.pos = Steps(&ctx.props().replay).opening_pos();
        self.selected = None;
        self.figures.clear();
        self.cards_unavailable = false;
    }

    fn equity_possible(&self, ctx: &Context<Self>) -> bool {
        ctx.props().replay.hero.has_cards() && !self.cards_unavailable
    }

    fn ask(&mut self, ctx: &Context<Self>, decision: usize) {
        if !self.equity_possible(ctx) || matches!(self.figures.get(&decision), Some(Figure::Ready(_) | Figure::Loading)) {
            return;
        }
        self.figures.insert(decision, Figure::Loading);
        let game_id = ctx.props().game_id.clone();
        ctx.link().send_future(async move {
            ReplayMsg::Figure(decision, replay_service::equity(&game_id, decision).await)
        });
    }
}

impl Component for HandReplay {
    type Message = ReplayMsg;
    type Properties = HandReplayProps;

    fn create(ctx: &Context<Self>) -> Self {
        let link = ctx.link().clone();
        let keys = web_sys::window().map(|window| {
            EventListener::new_with_options(&window, "keydown", EventListenerOptions::enable_prevent_default(), move |event| {
                if let Some(event) = event.dyn_ref::<KeyboardEvent>() {
                    link.send_message(ReplayMsg::Key(event.clone()));
                    let key = event.key();
                    let plain = !(event.ctrl_key() || event.alt_key() || event.meta_key());
                    if plain
                        && matches!(key.as_str(), "ArrowLeft" | "ArrowRight" | "Home" | "End" | " ")
                        && !key_belongs_to_control(event, &key)
                    {
                        // Keep the page from scrolling under the player.
                        event.prevent_default();
                    }
                }
            })
        });
        let bar_ref = NodeRef::default();
        Self {
            pos: Steps(&ctx.props().replay).opening_pos(),
            playing: false,
            speed: SPEEDS[1].0,
            timer: None,
            selected: None,
            figures: HashMap::new(),
            cards_unavailable: false,
            steps_ref: NodeRef::default(),
            bar_ref: bar_ref.clone(),
            _keys: keys,
            _resize: web_sys::window().map(|window| EventListener::new(&window, "resize", move |_| reserve_bar_room(&bar_ref))),
        }
    }

    fn changed(&mut self, ctx: &Context<Self>, old: &Self::Properties) -> bool {
        // Another hand (or the same hand read again for another account)
        // starts from nothing: no step, figure or selection is carried over.
        if old.game_id != ctx.props().game_id || old.replay != ctx.props().replay {
            self.reset(ctx);
        }
        true
    }

    fn update(&mut self, ctx: &Context<Self>, msg: Self::Message) -> bool {
        let steps = Steps(&ctx.props().replay);
        let redraw = self.apply(ctx, steps, msg);
        // The equity panel belongs to one moment of the hand: stepping away
        // from it closes the panel (the figure stays remembered).
        self.selected = steps.selection_at(self.selected, self.pos);
        redraw
    }

    fn rendered(&mut self, _ctx: &Context<Self>, _first: bool) {
        self.rendered_steps();
        reserve_bar_room(&self.bar_ref);
    }

    fn destroy(&mut self, _ctx: &Context<Self>) {
        release_bar_room();
    }

    fn view(&self, ctx: &Context<Self>) -> Html {
        self.view_all(ctx)
    }
}

impl HandReplay {
    fn apply(&mut self, ctx: &Context<Self>, steps: Steps, msg: ReplayMsg) -> bool {
        match msg {
            ReplayMsg::Go(pos) => {
                self.stop();
                self.pos = steps.clamp(pos);
                true
            }
            ReplayMsg::Back => {
                self.stop();
                self.pos = steps.back(self.pos);
                true
            }
            ReplayMsg::Forward => {
                self.stop();
                self.pos = steps.forward(self.pos);
                true
            }
            ReplayMsg::TogglePlay => {
                if self.playing {
                    self.stop();
                } else {
                    if self.pos >= steps.last() {
                        self.pos = 0;
                    }
                    self.start(ctx);
                }
                true
            }
            ReplayMsg::Tick => {
                if !self.playing {
                    return false;
                }
                self.pos = steps.forward(self.pos);
                if self.pos >= steps.last() {
                    self.stop();
                }
                true
            }
            ReplayMsg::Speed(speed) => {
                self.speed = speed;
                if self.playing {
                    self.start(ctx);
                }
                true
            }
            ReplayMsg::Select(decision) => {
                if !ctx.props().replay.is_decision(decision) {
                    return false;
                }
                self.stop();
                self.pos = steps.pos_before(decision);
                self.selected = Some(decision);
                self.ask(ctx, decision);
                true
            }
            ReplayMsg::Figure(decision, answer) => {
                match answer {
                    Ok(figure) => {
                        self.figures.insert(decision, Figure::Ready(Box::new(figure)));
                    }
                    // Another decision was chosen meanwhile, or the view
                    // closed: show nothing for this one.
                    Err(ReplayError::Superseded) => {
                        self.figures.remove(&decision);
                    }
                    Err(ReplayError::CardsUnavailable) => {
                        self.cards_unavailable = true;
                        self.figures.remove(&decision);
                    }
                    Err(error) => {
                        self.figures.insert(decision, Figure::Failed(error));
                    }
                }
                true
            }
            ReplayMsg::Key(event) => {
                let key = event.key();
                if event.ctrl_key() || event.alt_key() || event.meta_key() || key_belongs_to_control(&event, &key) {
                    return false;
                }
                let msg = match key.as_str() {
                    "ArrowLeft" => ReplayMsg::Back,
                    "ArrowRight" => ReplayMsg::Forward,
                    "Home" => ReplayMsg::Go(0),
                    "End" => ReplayMsg::Go(steps.last()),
                    " " => ReplayMsg::TogglePlay,
                    _ => return false,
                };
                self.apply(ctx, steps, msg)
            }
        }
    }
}

impl HandReplay {
    fn rendered_steps(&mut self) {
        // Keep the current step in sight inside its own list, without ever
        // scrolling the page.
        let Some(list) = self.steps_ref.cast::<web_sys::HtmlElement>() else { return };
        // The whole row, so the result's lines under its button come along.
        let Ok(Some(current)) = list.query_selector("li.current") else { return };
        let Ok(current) = current.dyn_into::<web_sys::HtmlElement>() else { return };
        // The list is the rows' offset parent (it is `position: relative`).
        let (top, height) = (current.offset_top(), current.offset_height());
        let (seen_top, seen_height) = (list.scroll_top(), list.client_height());
        if top < seen_top {
            list.set_scroll_top(top);
        } else if top + height > seen_top + seen_height {
            // A row taller than the box starts at its top; otherwise its
            // end is brought fully into the box.
            list.set_scroll_top(if height >= seen_height { top } else { top + height - seen_height + 8 });
        }
    }

    fn view_all(&self, ctx: &Context<Self>) -> Html {
        let replay = &ctx.props().replay;
        let steps = Steps(replay);
        let table = steps.table(self.pos);
        let seat_count = table.seats.len().max(2);
        let hero_at = table.seats.iter().position(|seat| seat.is_hero).unwrap_or(0);
        html! {
            <div class={"pp-game-page pp-replay"}>
                <div class="pp-body">
                    <section class="pp-table-wrap" aria-label="The table at this step">
                        <div class={classes!("pp-stage", format!("seats-{}", seat_count))}>
                            <div class="pp-felt" aria-hidden="true"></div>
                            { for table.seats.iter().enumerate().map(|(index, seat)| {
                                let offset = (index + seat_count - hero_at) % seat_count;
                                self.view_seat(seat, offset as i64, seat_count as i64, &table)
                            }) }
                            { self.view_center(ctx, &table) }
                        </div>
                    </section>
                    <div class="pp-side">
                        { self.view_controls(ctx, steps) }
                        { self.view_decisions(ctx, steps) }
                        { self.view_steps(ctx, steps) }
                        <verify::VerifyDeal game_id={ctx.props().game_id.clone()} />
                    </div>
                </div>
            </div>
        }
    }
}

fn view_cards(cards: &[CardDto]) -> Html {
    html! {
        <div class={classes!("pp-seat-cards", (cards.len() > 2).then_some("many"))}>
            { for cards.iter().map(|card| card_face(card, "hole")) }
        </div>
    }
}

impl HandReplay {
    fn view_seat(&self, seat: &SeatView, offset: i64, seat_count: i64, table: &TableView) -> Html {
        let (lx, ly, px, py) = seat_position(offset, seat_count);
        let style = format!("--lx:{:.2}%;--ly:{:.2}%;--px:{:.2}%;--py:{:.2}%;", lx, ly, px, py);
        let result = table.step == Step::Result;
        let status = if result {
            html! {
                <>
                    <div class={classes!("pp-seat-status", "pp-replay-net", seat.won.is_some().then_some("won"))}
                        title="Chips collected in this hand minus chips put in">
                        if seat.won.is_some() { <span aria-hidden="true">{"★ "}</span> }
                        {format!("Net {}", signed(seat.net))}
                    </div>
                </>
            }
        } else if seat.to_act {
            html! { <div class="pp-seat-status turn"><span aria-hidden="true">{"▶ "}</span>{"To act"}</div> }
        } else if seat.folded {
            html! { <div class="pp-seat-status">{"Folded"}</div> }
        } else if let Some(label) = &seat.last_action {
            html! { <div class={classes!("pp-seat-status", "pp-replay-did", seat.acted.then_some("now"))}>{label}</div> }
        } else {
            html! {}
        };
        let cards = match &seat.cards {
            SeatCards::Own(cards) | SeatCards::Shown(cards) => view_cards(cards),
            SeatCards::Hidden(count) => html! {
                <div class="pp-seat-cards" aria-label={format!("{} face-down cards", count)} role="img">
                    { for (0..*count).map(|_| card_back("mini")) }
                </div>
            },
            SeatCards::None => html! {},
        };
        let mut label = format!(
            "{}{}{}, {} in chips",
            seat.seat.map(|number| format!("Seat {}: ", number + 1)).unwrap_or_default(),
            seat.name,
            if seat.is_hero { " (you)" } else { "" },
            chips_text(seat.stack),
        );
        if seat.to_act {
            label.push_str(", to act");
        }
        if seat.folded {
            label.push_str(", folded");
        }
        if result {
            label.push_str(&format!(", net {} chips", signed(seat.net)));
        }
        let classes = classes!(
            "pp-seat",
            seat.is_hero.then_some("me"),
            seat.to_act.then_some("turn"),
            seat.folded.then_some("folded"),
            (result && seat.won.is_some()).then_some("winner"),
        );
        html! {
            <div class={classes} {style} role="group" aria-label={label}>
                <div class="pp-badges">
                    if seat.is_hero { <span class="pp-badge you">{"You"}</span> }
                    if seat.dealer { <span class="pp-badge dealer" title="Dealer button">{"D"}</span> }
                    if seat.small_blind { <span class="pp-badge" title="Small blind">{"SB"}</span> }
                    if seat.big_blind { <span class="pp-badge" title="Big blind">{"BB"}</span> }
                    if seat.all_in { <span class="pp-badge allin">{"All in"}</span> }
                </div>
                <div class="pp-seat-who">
                    <FramedAvatar class="pp-seat-frame" player_id={Some(seat.id.clone())} initial={seat.name.chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_default()} />
                    <div class="pp-seat-name" title={seat.name.clone()}>{&seat.name}</div>
                </div>
                <TitleText class="pp-seat-title" player_id={Some(seat.id.clone())} />
                <div class="pp-seat-chips">{chips_text(seat.stack)}</div>
                {cards}
                {status}
                if let Some(bet) = seat.street_bet {
                    <div class="pp-seat-bet" title="Chips put in during this betting round">
                        <span class="pp-chip" aria-hidden="true"></span>
                        {format!("Bet {}", chips_text(Some(bet)))}
                    </div>
                }
            </div>
        }
    }

    fn view_center(&self, ctx: &Context<Self>, table: &TableView) -> Html {
        let replay = &ctx.props().replay;
        let spoken: Vec<String> = table.board.iter().map(CardDto::spoken).collect();
        let board_label = if spoken.is_empty() {
            "Community cards: none yet".to_string()
        } else {
            format!("Community cards: {}", spoken.join(", "))
        };
        let phase = match table.step {
            Step::Result => "Result",
            Step::Gap => "Actions missing",
            _ => phase_name(&table.phase),
        };
        html! {
            <div class="pp-center">
                <div class="pp-phase">
                    <span class="pp-phase-name">{phase}</span>
                    if let Some(number) = replay.hand_number {
                        <span class="pp-hand-no">{format!("Hand {}", number)}</span>
                    }
                </div>
                <div class="pp-board" role="group" aria-label={board_label}>
                    { for table.board.iter().map(|card| card_face(card, "board")) }
                    { for (table.board.len()..5).map(|_| html! { <div class="pp-card slot" aria-hidden="true"></div> }) }
                </div>
                <div class="pp-pot">
                    <span class="pp-pot-total" title={ if table.step == Step::Result { "The pot as the server recorded it. Each player's net is what they collected minus what they put in." } else { "All chips put in so far in this hand" } }>
                        {format!("Pot {}", chips_text(table.pot))}
                    </span>
                </div>
            </div>
        }
    }

    fn view_controls(&self, ctx: &Context<Self>, steps: Steps) -> Html {
        let link = ctx.link();
        let last = steps.last();
        let at_start = self.pos == 0;
        let at_end = self.pos >= last;
        let on_seek = link.callback(|event: InputEvent| {
            let value = event.target_unchecked_into::<HtmlInputElement>().value();
            ReplayMsg::Go(value.parse::<usize>().unwrap_or(0))
        });
        let on_speed = link.callback(|event: Event| {
            let value = event.target_unchecked_into::<web_sys::HtmlSelectElement>().value();
            ReplayMsg::Speed(value.parse::<u32>().unwrap_or(SPEEDS[1].0))
        });
        let text = steps.step_text(self.pos);
        html! {
            <section class="pp-panel pp-replay-controls" aria-labelledby="pp-replay-controls-title" ref={self.bar_ref.clone()}>
                <h2 id="pp-replay-controls-title" class="pp-panel-title">{"Playback"}</h2>
                <p class="pp-replay-now" role="status" aria-live="polite" aria-atomic="true" data-testid="replay-step-text">{text}</p>
                <div class="pp-replay-buttons" role="group" aria-label="Playback controls">
                    <button type="button" class="pp-btn subtle" disabled={at_start} onclick={link.callback(|_| ReplayMsg::Go(0))}
                        aria-label="First step" title="First step (Home)"><span aria-hidden="true">{"⏮"}</span></button>
                    <button type="button" class="pp-btn subtle" disabled={at_start} onclick={link.callback(|_| ReplayMsg::Back)}
                        aria-label="Step back" title="Step back (left arrow)"><span aria-hidden="true">{"◀"}</span></button>
                    <button type="button" class="pp-btn pp-replay-play" onclick={link.callback(|_| ReplayMsg::TogglePlay)}
                        aria-pressed={self.playing.to_string()} title="Play or pause (space)">
                        { if self.playing { "Pause" } else if at_end { "Play again" } else { "Play" } }
                    </button>
                    <button type="button" class="pp-btn subtle" disabled={at_end} onclick={link.callback(|_| ReplayMsg::Forward)}
                        aria-label="Step forward" title="Step forward (right arrow)"><span aria-hidden="true">{"▶"}</span></button>
                    <button type="button" class="pp-btn subtle" disabled={at_end} onclick={link.callback(move |_| ReplayMsg::Go(last))}
                        aria-label="Last step: the result" title="Last step: the result (End)"><span aria-hidden="true">{"⏭"}</span></button>
                </div>
                <input type="range" class="pp-slider pp-replay-scrub" min="0" max={last.to_string()} step="1"
                    value={self.pos.to_string()} oninput={on_seek}
                    aria-label="Position in the hand"
                    aria-valuetext={format!("Step {} of {}", self.pos + 1, last + 1)} />
                <div class="pp-replay-meta">
                    <span data-testid="replay-step-count">{format!("Step {} of {}", self.pos + 1, last + 1)}</span>
                    <label class="pp-replay-speed">
                        {"Speed "}
                        <select onchange={on_speed}>
                            { for SPEEDS.iter().map(|(ms, name)| html! {
                                <option value={ms.to_string()} selected={*ms == self.speed}>{*name}</option>
                            }) }
                        </select>
                    </label>
                </div>
            </section>
        }
    }

    fn view_decisions(&self, ctx: &Context<Self>, steps: Steps) -> Html {
        let replay = &ctx.props().replay;
        let link = ctx.link();
        let here = steps.decision_at(self.pos);
        let reason = if replay.decisions.is_empty() {
            Some("You made no decisions of your own in this hand, so there is nothing to work out equity for.".to_string())
        } else if !self.equity_possible(ctx) {
            Some(ReplayError::CardsUnavailable.text())
        } else {
            None
        };
        html! {
            <section class="pp-panel pp-replay-decisions" aria-labelledby="pp-replay-decisions-title">
                <h2 id="pp-replay-decisions-title" class="pp-panel-title">{"Your decisions"}</h2>
                if !replay.decisions.is_empty() {
                    <p class="pp-note">
                        { if reason.is_none() {
                            "Choose a decision to see the table as you faced it and your equity at that point."
                        } else {
                            "Choose a decision to see the table as you faced it."
                        } }
                    </p>
                    <ul class="pp-replay-decision-list">
                        { for replay.decisions.iter().filter_map(|index| replay.actions.get(*index)).map(|frame| {
                            let index = frame.index;
                            let chosen = self.selected == Some(index);
                            html! {
                                <li>
                                    <button type="button"
                                        class={classes!("pp-replay-decision", chosen.then_some("chosen"), (here == Some(index)).then_some("here"))}
                                        aria-pressed={chosen.to_string()}
                                        data-decision={index.to_string()}
                                        onclick={link.callback(move |_| ReplayMsg::Select(index))}>
                                        <span class="pp-replay-street">{phase_name(&frame.phase)}</span>
                                        <span>{steps.action_label(frame)}</span>
                                    </button>
                                </li>
                            }
                        }) }
                    </ul>
                }
                if let Some(reason) = reason {
                    <p class="pp-note pp-replay-no-equity" data-testid="replay-equity-off">{reason}</p>
                }
                if let Some(index) = self.selected {
                    { self.view_equity(ctx, steps, index) }
                }
            </section>
        }
    }

    fn view_equity(&self, ctx: &Context<Self>, steps: Steps, index: usize) -> Html {
        let replay = &ctx.props().replay;
        let Some(frame) = replay.actions.get(index) else { return html! {} };
        let link = ctx.link();
        let figure = match self.figures.get(&index) {
            _ if !self.equity_possible(ctx) => html! {},
            Some(Figure::Loading) => html! { <p class="pp-note" role="status">{"Working out your equity…"}</p> },
            Some(Figure::Ready(equity)) => html! {
                <>
                    <dl class="pp-replay-figures" data-testid="replay-equity">
                        <div class="pp-replay-equity">
                            <dt>{"Equity"}</dt>
                            <dd><strong data-testid="replay-equity-value">{equity.headline()}</strong></dd>
                        </div>
                        <div>
                            <dt>{"How it was worked out"}</dt>
                            <dd data-testid="replay-equity-method">{equity.method_text()}</dd>
                        </div>
                        <div>
                            <dt>{"Opponents still in the hand"}</dt>
                            <dd>{equity.opponents.map_or_else(|| model::DASH.to_string(), |count| count.to_string())}</dd>
                        </div>
                        <div>
                            <dt>{"Board at that point"}</dt>
                            <dd>{ if equity.board.is_empty() { "No cards yet".to_string() } else { cards_text(&equity.board) } }</dd>
                        </div>
                        if equity.call_price.is_some() {
                            <div>
                                <dt>{"Call price"}</dt>
                                <dd data-testid="replay-call-price">{price_text(equity.call_price)}</dd>
                            </div>
                        }
                    </dl>
                    <p class="pp-note">{EQUITY_EXPLAINED}</p>
                    <p class="pp-note">{EQUITY_LIMITS}</p>
                    if equity.call_price.is_some() {
                        <p class="pp-note">{CALL_PRICE_EXPLAINED}</p>
                    }
                    if replay.hero.source == CardSource::Showdown {
                        <p class="pp-note">{"Your cards for this hand are the ones you showed at the showdown."}</p>
                    }
                </>
            },
            Some(Figure::Failed(error)) => html! {
                <div class="pp-replay-figure-failed" role="alert">
                    <p class="pp-note warn">{ match error {
                        ReplayError::Invalid(_) | ReplayError::Other(_) => "The equity for this decision could not be loaded.".to_string(),
                        other => other.text(),
                    } }</p>
                    <button type="button" class="pp-btn small subtle" onclick={link.callback(move |_| ReplayMsg::Select(index))}>{"Try again"}</button>
                </div>
            },
            None => html! {},
        };
        html! {
            <div class="pp-replay-chosen" data-testid="replay-decision-panel">
                <h3 class="pp-replay-chosen-title">
                    {format!("{}: you chose {}", phase_name(&frame.phase), steps.action_label(frame).to_lowercase())}
                </h3>
                <p class="pp-note" data-testid="replay-decision-moment">
                    {format!("The table shows the moment before this decision (step {} of {}). Stepping away closes these figures.", steps.pos_before(index) + 1, steps.len())}
                </p>
                <dl class="pp-replay-figures">
                    <div><dt>{"Pot before you acted"}</dt><dd>{chips_text(frame.pot_before)}</dd></div>
                    <div><dt>{"Your stack"}</dt><dd>{chips_text(frame.stack_before)}</dd></div>
                    <div>
                        <dt>{"To call"}</dt>
                        <dd>{ match (frame.to_call, frame.call_cost) {
                            (Some(0), _) => "Nothing to call: you could check".to_string(),
                            (Some(owed), Some(cost)) if cost < owed => format!("{} (all you had of the {} owed)", chips_text(Some(cost)), chips_text(Some(owed))),
                            (owed, _) => chips_text(owed),
                        } }</dd>
                    </div>
                </dl>
                {figure}
            </div>
        }
    }

    fn view_steps(&self, ctx: &Context<Self>, steps: Steps) -> Html {
        let replay = &ctx.props().replay;
        let link = ctx.link();
        let item = |pos: usize, class: &'static str, content: Html| {
            let current = pos == self.pos;
            html! {
                <li class={classes!("pp-replay-step", class, current.then_some("current"))}>
                    <button type="button" aria-current={current.then_some("step")} onclick={link.callback(move |_| ReplayMsg::Go(pos))}>
                        {content}
                    </button>
                </li>
            }
        };
        let mut street = String::new();
        let mut items: Vec<Html> = vec![item(0, "deal", html! { {steps.deal_text()} })];
        for frame in &replay.actions {
            if frame.phase != street {
                street = frame.phase.clone();
                let board = if frame.board.is_empty() { String::new() } else { format!(": {}", cards_text(&frame.board)) };
                items.push(html! { <li class="pp-replay-street-head" role="presentation">{format!("{}{}", phase_name(&street), board)}</li> });
            }
            let own = replay.is_decision(frame.index);
            items.push(item(
                frame.index + 1,
                if own { "own" } else if frame.automatic { "automatic" } else { "" },
                html! {
                    <>
                        if own { <span class="pp-replay-tag own">{"Your decision"}</span> }
                        <span>{steps.action_text(frame.index)}</span>
                    </>
                },
            ));
        }
        if replay.truncated {
            items.push(item(
                replay.actions.len() + 1,
                "gap",
                html! { <><span class="pp-replay-tag gap">{"Actions missing"}</span><span>{steps.gap_text()}</span></> },
            ));
        }
        // The result's details are plain text under its (short) button, so
        // the focusable row always fits in the list box.
        let last = steps.last();
        let current = self.pos == last;
        items.push(html! {
            <li class={classes!("pp-replay-step", "result", current.then_some("current"))}>
                <button type="button" aria-current={current.then_some("step")} onclick={link.callback(move |_| ReplayMsg::Go(last))}>
                    <span class="pp-replay-tag">{"Result"}</span>
                </button>
                <div class="pp-replay-result">
                    { for steps.result_lines().into_iter().map(|line| html! { <span class="pp-replay-result-line">{line}</span> }) }
                </div>
            </li>
        });
        html! {
            <section class="pp-panel pp-replay-log" aria-labelledby="pp-replay-steps-title">
                <h2 id="pp-replay-steps-title" class="pp-panel-title">{"Every step"}</h2>
                <p class="pp-note pp-replay-keys" data-testid="replay-keys">
                    {"Keyboard: while this page is open the player takes these keys. Left and right arrows step through the hand, space plays or pauses, Home jumps to the deal and End to the result; Home, End and space do not scroll the page here."}
                </p>
                <ol class="pp-replay-steps" ref={self.steps_ref.clone()}>
                    { for items }
                </ol>
            </section>
        }
    }
}

#[cfg(test)]
mod tests;
