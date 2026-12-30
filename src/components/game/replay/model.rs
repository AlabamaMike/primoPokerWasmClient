//! The step model of a private hand replay (Phase 6C).
//!
//! Pure arithmetic over `replay_service::Replay`, no browser types, so it is
//! unit-tested natively. Playback walks these positions:
//!
//! * `0`: the deal: seats, button, the blinds as actually posted;
//! * `1..=n`: the table after action `0..n` (so position `i` is also what the
//!   actor of action `i` was looking at when they acted);
//! * one marked gap when the record was cut off (`truncated`);
//! * the result: full board, public showdown, refunds, awards, each net.
//!
//! Stacks and the pot are taken from the frames' before/after values and are
//! never recomputed where a frame gives them; a value the record does not
//! hold is `None` and is shown as a dash, never as an inferred blind or zero.

use super::super::hand_rank;
use crate::services::protocol::CardDto;
use crate::services::replay_service::{chips_text, Replay, ReplayFrame, ReplayResult, ReplaySeat};

pub const DASH: &str = "–";

fn money(amount: i64) -> String {
    chips_text(Some(amount))
}

/// What one playback position shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Deal,
    /// The table after this action.
    Action(usize),
    /// The record was cut off here; the next step is the result.
    Gap,
    Result,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SeatCards {
    /// The player's own cards (`hero.cards`).
    Own(Vec<CardDto>),
    /// Cards turned over at the public showdown; only at the result.
    Shown(Vec<CardDto>),
    /// Still holding cards nobody was shown.
    Hidden(usize),
    None,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SeatView {
    pub id: String,
    pub seat: Option<u64>,
    pub name: String,
    pub is_hero: bool,
    pub dealer: bool,
    pub small_blind: bool,
    pub big_blind: bool,
    pub stack: Option<i64>,
    /// Chips in front of the player in the current betting round.
    pub street_bet: Option<i64>,
    pub folded: bool,
    pub all_in: bool,
    /// Next to act (the actor of the next recorded action).
    pub to_act: bool,
    /// The actor of the action this position shows.
    pub acted: bool,
    /// Their last action in the current betting round, e.g. "Call 20".
    pub last_action: Option<String>,
    pub cards: SeatCards,
    /// At the result only: chips awarded, an uncalled bet handed back, and
    /// the authoritative net (award minus paid).
    pub won: Option<i64>,
    pub refund: Option<i64>,
    pub net: Option<i64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TableView {
    pub step: Step,
    pub phase: String,
    pub board: Vec<CardDto>,
    pub pot: Option<i64>,
    pub seats: Vec<SeatView>,
}

/// One line of pot awards at the result.
#[derive(Debug, Clone, PartialEq)]
pub struct PotLine {
    pub label: String,
    pub amount: Option<i64>,
    pub awards: Vec<(String, Option<i64>)>,
}

/// "+40", "-40", "0" or a dash.
pub fn signed(value: Option<i64>) -> String {
    match value {
        Some(n) if n > 0 => format!("+{}", money(n)),
        Some(n) => money(n),
        None => DASH.to_string(),
    }
}

pub fn phase_name(phase: &str) -> &'static str {
    match phase {
        "pre_flop" => "Pre-flop",
        "flop" => "Flop",
        "turn" => "Turn",
        "river" => "River",
        _ => "In play",
    }
}

pub fn cards_text(cards: &[CardDto]) -> String {
    cards.iter().map(CardDto::short).collect::<Vec<_>>().join(" ")
}

/// A replay with its playback arithmetic.
#[derive(Clone, Copy)]
pub struct Steps<'a>(pub &'a Replay);

impl<'a> Steps<'a> {
    fn frames(&self, applied: usize) -> &'a [ReplayFrame] {
        &self.0.actions[..applied.min(self.0.actions.len())]
    }

    // ---- positions -------------------------------------------------------

    /// Number of playback positions: deal, every action, a gap when the
    /// record was cut off, the result.
    pub fn len(&self) -> usize {
        self.0.actions.len() + 2 + usize::from(self.0.truncated)
    }

    pub fn last(&self) -> usize {
        self.len() - 1
    }

    pub fn clamp(&self, pos: usize) -> usize {
        pos.min(self.last())
    }

    pub fn forward(&self, pos: usize) -> usize {
        self.clamp(pos.saturating_add(1))
    }

    pub fn back(&self, pos: usize) -> usize {
        self.clamp(pos).saturating_sub(1)
    }

    /// Where playback opens: the deal, or straight on the result when the
    /// record has no action at all (a blind was all in).
    pub fn opening_pos(&self) -> usize {
        if self.0.actions.is_empty() { self.last() } else { 0 }
    }

    pub fn step(&self, pos: usize) -> Step {
        let count = self.0.actions.len();
        let pos = self.clamp(pos);
        if pos == 0 {
            Step::Deal
        } else if pos <= count {
            Step::Action(pos - 1)
        } else if self.0.truncated && pos == count + 1 {
            Step::Gap
        } else {
            Step::Result
        }
    }

    /// The position at which the actor of `action` is about to act.
    pub fn pos_before(&self, action: usize) -> usize {
        action.min(self.0.actions.len().saturating_sub(1))
    }

    /// The action about to be taken at this position, if the record has it.
    pub fn next_frame(&self, pos: usize) -> Option<&'a ReplayFrame> {
        match self.step(pos) {
            Step::Deal => self.0.actions.first(),
            Step::Action(index) => self.0.actions.get(index + 1),
            Step::Gap | Step::Result => None,
        }
    }

    /// A chosen decision stays chosen only while playback stands at the
    /// moment before it, so the figures and the table never disagree.
    pub fn selection_at(&self, selected: Option<usize>, pos: usize) -> Option<usize> {
        selected.filter(|decision| self.0.is_decision(*decision) && self.pos_before(*decision) == self.clamp(pos))
    }

    /// The own decision about to be taken at this position.
    pub fn decision_at(&self, pos: usize) -> Option<usize> {
        let count = self.0.actions.len();
        let index = match self.step(pos) {
            Step::Deal => 0,
            Step::Action(index) => index + 1,
            Step::Gap | Step::Result => return None,
        };
        (index < count && self.0.is_decision(index)).then_some(index)
    }

    // ---- who and what ----------------------------------------------------

    pub fn hole_count(&self) -> usize {
        if self.0.game_type.starts_with("omaha") { 4 } else { 2 }
    }

    /// The limit on recorded actions that a truncated hand ran into.
    pub fn action_limit(&self) -> usize {
        if self.0.is_tournament() && self.0.table_number.is_some() { 40 } else { 128 }
    }

    pub fn name(&self, id: &str) -> String {
        match self.0.seats.iter().position(|seat| seat.id == id) {
            Some(index) => match self.0.seats[index].username.as_deref().filter(|name| !name.is_empty()) {
                Some(name) => name.to_string(),
                None => format!("Player {}", index + 1),
            },
            None => "A player".to_string(),
        }
    }

    /// Seats in dealt order: by seat number when every seat has one,
    /// otherwise as recorded.
    pub fn seat_order(&self) -> Vec<&'a ReplaySeat> {
        let mut seats: Vec<&ReplaySeat> = self.0.seats.iter().collect();
        if seats.iter().all(|seat| seat.seat.is_some()) {
            seats.sort_by_key(|seat| seat.seat);
        }
        seats
    }

    fn is_blind(&self, id: &str) -> bool {
        self.0.small_blind_id.as_deref() == Some(id) || self.0.big_blind_id.as_deref() == Some(id)
    }

    /// What this player actually posted. `None` when the record has no blind
    /// amounts and the player was one of the blinds: never a full blind.
    pub fn posted(&self, id: &str) -> Option<i64> {
        match &self.0.blind_posts {
            Some(_) => self.0.posted_by(id),
            None if self.is_blind(id) => None,
            None => Some(0),
        }
    }

    /// Opening stack minus the blind actually posted.
    pub fn stack_after_blinds(&self, id: &str) -> Option<i64> {
        Some(self.0.seat_of(id)?.opening_stack? - self.posted(id)?)
    }

    /// The stack of a player with the first `applied` actions played: from
    /// their latest frame, or the opening stack less their actual blind.
    pub fn stack_at(&self, id: &str, applied: usize) -> Option<i64> {
        match self.frames(applied).iter().rev().find(|frame| frame.player_id == id) {
            Some(frame) => frame.stack_after,
            None => self.stack_after_blinds(id),
        }
    }

    /// The pot with the first `applied` actions played, from the frames.
    pub fn pot_at(&self, applied: usize) -> Option<i64> {
        match self.frames(applied).last() {
            Some(frame) => frame.pot_after,
            None => match self.0.actions.first() {
                Some(first) => first.pot_before,
                None => self.0.starting_pot(),
            },
        }
    }

    /// Chips a player has put in during `phase` with the first `applied`
    /// actions played (blinds count before the flop).
    pub fn street_bet(&self, id: &str, phase: &str, applied: usize) -> Option<i64> {
        let blind = if phase == "pre_flop" { self.posted(id)? } else { 0 };
        self.frames(applied)
            .iter()
            .filter(|frame| frame.player_id == id && frame.phase == phase)
            .try_fold(blind, |sum, frame| Some(sum + frame.chips?))
    }

    fn folded_by(&self, id: &str, applied: usize) -> bool {
        self.frames(applied).iter().any(|frame| frame.player_id == id && frame.action == "fold")
    }

    // ---- the result ------------------------------------------------------

    pub fn result_of(&self, id: &str) -> Option<&'a ReplayResult> {
        self.0.settlement.result_of(id)
    }

    /// The authoritative net of a player: award minus paid.
    pub fn net(&self, id: &str) -> Option<i64> {
        self.result_of(id)?.net()
    }

    /// An uncalled bet handed back, counted once.
    pub fn refund(&self, id: &str) -> Option<i64> {
        let total: i64 = self
            .0
            .settlement
            .refunds
            .iter()
            .filter(|refund| refund.player_id == id)
            .filter_map(|refund| refund.amount)
            .sum();
        (total > 0).then_some(total)
    }

    /// The stack a player ends the hand with: opening stack plus net.
    pub fn final_stack(&self, id: &str) -> Option<i64> {
        Some(self.0.seat_of(id)?.opening_stack? + self.net(id)?)
    }

    /// The awards, once: the individual pots when every pot lists its
    /// awards, otherwise the aggregate winners. Never both.
    pub fn pot_lines(&self) -> Vec<PotLine> {
        let settlement = &self.0.settlement;
        let pots = &settlement.pots;
        let itemised = !pots.is_empty() && pots.iter().all(|pot| pot.awards.as_ref().map_or(false, |awards| !awards.is_empty()));
        if itemised {
            let many = pots.len() > 1;
            return pots
                .iter()
                .enumerate()
                .map(|(index, pot)| PotLine {
                    label: match (many, index) {
                        (false, _) => "Pot".to_string(),
                        (true, 0) => "Main pot".to_string(),
                        (true, n) => format!("Side pot {}", n),
                    },
                    amount: pot.amount,
                    awards: pot.awards.iter().flatten().map(|award| (award.player_id.clone(), award.amount)).collect(),
                })
                .collect();
        }
        if settlement.winners.is_empty() {
            return Vec::new();
        }
        vec![PotLine {
            label: "Pot".to_string(),
            amount: settlement.pot,
            awards: settlement.winners.iter().map(|award| (award.player_id.clone(), award.amount)).collect(),
        }]
    }

    /// Chips awarded to a player, counted once from `pot_lines`.
    pub fn won(&self, id: &str) -> Option<i64> {
        let total: i64 = self
            .pot_lines()
            .iter()
            .flat_map(|line| line.awards.iter())
            .filter(|(player, _)| player == id)
            .filter_map(|(_, amount)| *amount)
            .sum();
        (total > 0).then_some(total)
    }

    // ---- the table at a position ----------------------------------------

    pub fn table(&self, pos: usize) -> TableView {
        let replay = self.0;
        let step = self.step(pos);
        let applied = match step {
            Step::Deal => 0,
            Step::Action(index) => index + 1,
            Step::Gap | Step::Result => replay.actions.len(),
        };
        let result = step == Step::Result;
        let next = self.next_frame(pos);
        let current = applied.checked_sub(1).and_then(|index| replay.actions.get(index));
        // The next actor already sees the next street's cards.
        let live = next.or(current);
        let phase = live.map_or("pre_flop", |frame| frame.phase.as_str()).to_string();
        let board = if result {
            replay.settlement.community_cards.clone()
        } else {
            live.map(|frame| frame.board.clone()).unwrap_or_default()
        };
        let pot = if result { replay.settlement.pot } else { self.pot_at(applied) };
        let is = |role: &Option<String>, id: &str| role.as_deref() == Some(id);
        let seats = self
            .seat_order()
            .into_iter()
            .map(|seat| {
                let id = seat.id.as_str();
                let is_hero = id == replay.hero.player_id;
                let folded = self.folded_by(id, applied);
                let stack = if result { self.final_stack(id) } else { self.stack_at(id, applied) };
                let last_action = self
                    .frames(applied)
                    .iter()
                    .rev()
                    .find(|frame| frame.player_id == id)
                    .filter(|frame| !result && (frame.phase == phase || frame.action == "fold"))
                    .map(|frame| self.action_label(frame));
                let shown = replay.settlement.shown_by(id).filter(|cards| result && !cards.is_empty());
                let cards = if is_hero && replay.hero.has_cards() {
                    SeatCards::Own(replay.hero.cards.clone())
                } else if let Some(cards) = shown {
                    SeatCards::Shown(cards.to_vec())
                } else if folded && !is_hero {
                    SeatCards::None
                } else {
                    // Also the player's own seat when their cards were not
                    // kept: card backs, never a guess.
                    SeatCards::Hidden(self.hole_count())
                };
                SeatView {
                    id: id.to_string(),
                    seat: seat.seat,
                    name: self.name(id),
                    is_hero,
                    dealer: is(&replay.dealer_id, id),
                    small_blind: is(&replay.small_blind_id, id),
                    big_blind: is(&replay.big_blind_id, id),
                    stack,
                    street_bet: if result { None } else { self.street_bet(id, &phase, applied).filter(|bet| *bet > 0) },
                    folded,
                    all_in: !folded && !result && stack == Some(0),
                    to_act: next.map_or(false, |frame| frame.player_id == id),
                    acted: matches!(step, Step::Action(_)) && current.map_or(false, |frame| frame.player_id == id),
                    last_action,
                    cards,
                    won: if result { self.won(id) } else { None },
                    refund: if result { self.refund(id) } else { None },
                    net: if result { self.net(id) } else { None },
                }
            })
            .collect();
        TableView { step, phase, board, pot, seats }
    }

    // ---- words -----------------------------------------------------------

    /// The player's total in front after this action, in its betting round.
    fn street_total(&self, frame: &ReplayFrame) -> Option<i64> {
        self.street_bet(&frame.player_id, &frame.phase, frame.index + 1)
    }

    fn went_all_in(frame: &ReplayFrame) -> bool {
        frame.stack_after == Some(0) && frame.chips.map_or(false, |chips| chips > 0)
    }

    /// Short seat label for an action: "Fold", "Call 20", "Raise to 60".
    pub fn action_label(&self, frame: &ReplayFrame) -> String {
        let chips = chips_text(frame.chips);
        let text = match frame.action.as_str() {
            "fold" => "Fold".to_string(),
            "check" => "Check".to_string(),
            "call" => format!("Call {}", chips),
            "bet" => format!("Bet {}", chips),
            "raise" => match self.street_total(frame) {
                Some(total) => format!("Raise to {}", money(total)),
                None => format!("Raise +{}", chips),
            },
            "all_in" => return format!("All in {}", chips),
            other => {
                let name = other.replace('_', " ");
                if frame.chips.map_or(false, |chips| chips > 0) { format!("{} {}", name, chips) } else { name }
            }
        };
        if Self::went_all_in(frame) { format!("{} (all in)", text) } else { text }
    }

    /// One sentence for an action, as the live table's hand history words it.
    pub fn action_text(&self, index: usize) -> String {
        let Some(frame) = self.0.actions.get(index) else { return String::new() };
        let name = self.name(&frame.player_id);
        let chips = chips_text(frame.chips);
        let all_in = if Self::went_all_in(frame) { " (all in)" } else { "" };
        let did = match frame.action.as_str() {
            "fold" => "folds".to_string(),
            "check" => "checks".to_string(),
            "call" => format!("calls {}{}", chips, all_in),
            "bet" => format!("bets {}{}", chips, all_in),
            "raise" => match self.street_total(frame) {
                Some(total) => format!("raises to {}{}", money(total), all_in),
                None => format!("raises, adding {} chips{}", chips, all_in),
            },
            "all_in" => match (frame.raised, self.street_total(frame)) {
                (true, Some(total)) if Some(total) != frame.chips => {
                    format!("goes all in, adding {} chips to make it {}", chips, money(total))
                }
                (true, _) => format!("goes all in for {}", chips),
                (false, _) => format!("calls all in for {}", chips),
            },
            other => {
                let name = other.replace('_', " ");
                if frame.chips.map_or(false, |chips| chips > 0) { format!("{}: {} chips", name, chips) } else { name }
            }
        };
        let mut text = format!("{} {}", name, did);
        if frame.automatic {
            text.push_str(" (automatic: the clock acted for them)");
        }
        text
    }

    pub fn deal_text(&self) -> String {
        let replay = self.0;
        let mut text = match replay.hand_number {
            Some(number) => format!("Hand {}", number),
            None => "The hand".to_string(),
        };
        text.push_str(&format!(": {} players are dealt in", replay.seats.len()));
        if let Some(dealer) = replay.dealer_id.as_deref().filter(|id| replay.seat_of(id).is_some()) {
            text.push_str(&format!(", {} has the dealer button", self.name(dealer)));
        }
        text.push('.');
        match &replay.blind_posts {
            Some(posts) => {
                for post in posts {
                    let (label, due) = match post.kind.as_str() {
                        "small_blind" => ("small blind", replay.small_blind),
                        "big_blind" => ("big blind", replay.big_blind),
                        _ => ("blind", None),
                    };
                    let name = self.name(&post.player_id);
                    match (post.amount, due) {
                        (Some(amount), Some(due)) if amount < due => text.push_str(&format!(
                            " {} posts {} of the {} {}: all the chips they had.",
                            name,
                            money(amount),
                            money(due),
                            label
                        )),
                        _ => text.push_str(&format!(" {} posts the {} of {}.", name, label, chips_text(post.amount))),
                    }
                }
            }
            None => text.push_str(" The blind amounts were not recorded for this hand."),
        }
        text
    }

    pub fn gap_text(&self) -> String {
        format!(
            "Actions are missing here: the record of a hand holds at most {} actions and this hand had more. Playback goes straight to the result.",
            self.action_limit()
        )
    }

    /// The result, one fact per line: board, showdown, refunds, awards, nets.
    pub fn result_lines(&self) -> Vec<String> {
        let replay = self.0;
        let settlement = &replay.settlement;
        let mut lines = Vec::new();
        let board = &settlement.community_cards;
        if !board.is_empty() {
            let seen = replay.actions.last().map_or(0, |frame| frame.board.len());
            let mut line = format!("Board: {}", cards_text(board));
            if !replay.truncated && board.len() > seen && !replay.actions.is_empty() {
                let extra = board.len() - seen;
                line.push_str(&format!(
                    " (the last {} dealt with the betting over)",
                    if extra == 1 { "card was".to_string() } else { format!("{} cards were", extra) }
                ));
            }
            lines.push(line);
        }
        for reveal in settlement.showdown.iter().filter(|reveal| !reveal.cards.is_empty()) {
            let mut line = format!("{} shows {}", self.name(&reveal.player_id), cards_text(&reveal.cards));
            if board.len() == 5 {
                if let Some(made) = hand_rank::describe_for(&replay.game_type, &reveal.cards, board) {
                    line.push_str(&format!(" ({})", made));
                }
            }
            lines.push(line);
        }
        for seat in self.seat_order() {
            let line = match self.result_of(&seat.id) {
                Some(player) => format!(
                    "{}: net {} chips (put in {}, got {})",
                    self.name(&seat.id),
                    signed(player.net()),
                    chips_text(player.paid),
                    chips_text(player.award)
                ),
                None => format!("{}: net {}", self.name(&seat.id), DASH),
            };
            lines.push(line);
        }
        for refund in &settlement.refunds {
            lines.push(format!("{} gets an uncalled {} back", self.name(&refund.player_id), chips_text(refund.amount)));
        }
        for pot in self.pot_lines() {
            let awards: Vec<String> =
                pot.awards.iter().map(|(id, amount)| format!("{} collects {}", self.name(id), chips_text(*amount))).collect();
            lines.push(format!("{} as recorded, {}: {}", pot.label, chips_text(pot.amount), awards.join(", ")));
        }
        if let Some((id, amount)) = self.uncalled_in_pot() {
            lines.push(format!(
                "The pot figure includes {} of {}'s own chips that nobody called; they came back with it.",
                chips_text(Some(amount)),
                self.name(&id)
            ));
        }
        if replay.is_tournament() {
            lines.push("These are tournament chips won and lost in this hand, not prizes.".to_string());
        }
        lines
    }

    /// Chips inside the recorded pot that were never matched: when everyone
    /// folds to a bet the server leaves the uncalled part in the pot and the
    /// award instead of listing a refund: that is how hands recorded before
    /// release 77020d9e5749 look. Newer hands list the refund, and this is
    /// `None` for them.
    pub fn uncalled_in_pot(&self) -> Option<(String, i64)> {
        let mut paid: Vec<(&str, i64)> =
            self.0.settlement.players.iter().filter_map(|player| Some((player.id.as_str(), player.paid?))).collect();
        if paid.len() < 2 || paid.len() != self.0.settlement.players.len() {
            return None;
        }
        paid.sort_by_key(|(_, amount)| std::cmp::Reverse(*amount));
        let (top, excess) = (paid[0].0, paid[0].1 - paid[1].1);
        // A hand that lists the refund has already handed the chips back
        // (and `paid` is then what was matched): nothing to add.
        (excess > 0 && self.refund(top).is_none()).then(|| (top.to_string(), excess))
    }

    /// The result in one line, led by the player's own net (award minus
    /// paid); the pot is only quoted as the server's figure.
    pub fn result_summary(&self) -> String {
        let mut text = format!("Result. Your net: {} chips", signed(self.net(&self.0.hero.player_id)));
        if self.0.is_tournament() {
            text.push_str(" (tournament chips, not a prize)");
        }
        let others: Vec<String> = self
            .seat_order()
            .into_iter()
            .filter(|seat| seat.id != self.0.hero.player_id)
            .map(|seat| format!("{} {}", self.name(&seat.id), signed(self.net(&seat.id))))
            .collect();
        if !others.is_empty() {
            text.push_str(&format!(". Others: {}", others.join(", ")));
        }
        text.push_str(&format!(". Pot as recorded: {}.", chips_text(self.0.settlement.pot)));
        text
    }

    /// The line read out for a position.
    pub fn step_text(&self, pos: usize) -> String {
        match self.step(pos) {
            Step::Deal => {
                let mut text = self.deal_text();
                if self.decision_at(pos).is_some() {
                    text.push_str(" Next: your decision.");
                }
                text
            }
            Step::Action(index) => {
                let frame = &self.0.actions[index];
                let mut text = format!("{}: {}", phase_name(&frame.phase), self.action_text(index));
                if self.0.is_decision(index) {
                    text.push_str(". Your decision");
                }
                text.push_str(&format!(". Pot {}", chips_text(frame.pot_after)));
                if self.decision_at(pos).is_some() {
                    text.push_str(". Next: your decision");
                }
                text
            }
            Step::Gap => self.gap_text(),
            Step::Result => self.result_summary(),
        }
    }
}
