// Tournament mode of the table page.
//
// A tournament's tables all live under one table id (the tournament id) and
// one socket per player: the server moves the socket with the player. What
// the socket sends, as observed on the staging server:
//
// - Before the start the socket is accepted and gets a table state with every
//   entrant listed, no hand, and `tournament.status == "registering"`. The
//   first hand's state arrives on the same socket when the event starts.
// - Every table state carries `tournament` (the whole event) and
//   `tableNumber`. A player who is moved gets `tournament_moved` {fromTable,
//   toTable} on their own sockets, and the next `game_started` and table
//   state carry the new `tableNumber` and other players (older servers send
//   only those, so the move is also read from the states). Tables are balanced and closed only between rounds,
//   once every table has finished its hand; until then a finished table keeps
//   showing its last hand.
// - `player_stood_up` (with `tableNumber`) and `player_state_transition` reach
//   every table's sockets; actions, results and chat stay at their table.
// - A player who is eliminated gets `tournament_eliminated` {place, prize}
//   on their own sockets (nobody else does, and the winner gets none); the
//   next state lists them under `tournament.finishes` (the fallback for
//   older servers), and from then on their socket follows table one, as a
//   spectator's does.
// - Someone without a seat chooses the table their socket follows with
//   `spectate_table {tableNumber}`: the answer is `spectator_joined` with
//   that table's state, and from then on the socket carries that table's
//   states, actions, results and chat. A number the event does not have is
//   answered with `INVALID_TABLE_NUMBER`; when the chosen table closes the
//   socket goes back to table one by itself.
// - At the end: `player_stood_up` for everyone left (its chip count is the
//   prize), `tournament_complete` with the final event, then an empty table.
//
// The cash-game routes do not apply: joining answers 409 "Use tournament
// registration for tournament seats", leaving 409 "Tournament stacks stay in
// play until elimination". Registration is the seat.
use std::collections::HashSet;

use serde_json::json;
use yew::prelude::*;
use yew_router::prelude::*;
use yew_router::scope_ext::RouterScopeExt;

use super::{error_text, money, now, GameMsg, GamePage, Stage};
use crate::services::api;
use crate::services::table_service;
use crate::services::protocol::{PlayerDto, TableSnapshot, TourneyInfo};
use crate::services::tournament_service::{self, Finish, Tournament, TournamentStatus};
use crate::services::auth_service;
use crate::types::AppRoute;

/// Seconds between lookups of the event while no hand is being played here.
const EVENT_POLL_TICKS: u32 = 4;
/// Seconds between snapshots of a table that has no live feed.
const WATCH_POLL_TICKS: u32 = 2;
/// How long `spectate_table` may go unanswered before the table is shown
/// from snapshots instead (a server that does not know the message).
const SWITCH_WAIT_MS: f64 = 4_000.0;

/// Tournament state of the page; empty at a cash table.
#[derive(Default)]
pub(super) struct Tourney {
    pub event: Option<Tournament>,
    /// The table the socket is following (ours while we are in).
    pub table_number: Option<u32>,
    /// A table a spectator chose that the socket does not follow; it is
    /// shown from lookups. Only without a connection, or on a server that
    /// does not answer `spectate_table`.
    pub watch: Option<u32>,
    /// The table a spectator asked the socket to follow, to ask again
    /// after a reconnect.
    chosen: Option<u32>,
    /// `spectate_table` was sent for this table and not answered yet.
    switch: Option<(u32, f64)>,
    /// `tournament_moved` already announced our move to this table; the
    /// state that shows it must not announce it again.
    move_noted: Option<u32>,
    /// Finishes already announced in the history.
    seen_finishes: HashSet<String>,
    /// The standings dialog is on screen.
    pub standings_open: bool,
    completed_noted: bool,
    ticks: u32,
    /// Tables whose players' names were asked for (table number, round).
    names_asked: HashSet<(u32, u32)>,
}

pub(super) fn ordinal(place: u32) -> String {
    let suffix = match (place % 10, place % 100) {
        (_, 11..=13) => "th",
        (1, _) => "st",
        (2, _) => "nd",
        (3, _) => "rd",
        _ => "th",
    };
    format!("{}{}", place, suffix)
}

impl Tourney {
    /// The table part of what the socket sends is not the table on screen:
    /// a table shown from lookups, or a switch that is not answered yet.
    pub(super) fn off_feed(&self) -> bool {
        self.watch.is_some() || self.switch.is_some()
    }

    /// `spectator_joined` arrived.
    pub(super) fn switch_answered(&mut self) {
        self.switch = None;
    }
}

impl GamePage {
    pub(super) fn is_tournament(&self) -> bool {
        self.tourney.event.is_some() || self.config.as_ref().map_or(false, |c| c.game_format == "tournament")
    }

    pub(super) fn event(&self) -> Option<&Tournament> {
        self.tourney.event.as_ref()
    }

    /// Our finishing place, once we are out (or the event is over).
    pub(super) fn my_finish(&self) -> Option<&Finish> {
        let my_id = self.my_id();
        self.event()?.finishes.iter().find(|finish| finish.player_id == my_id)
    }

    /// Entered and not eliminated.
    pub(super) fn in_event(&self) -> bool {
        let my_id = self.my_id();
        self.event()
            .map_or(false, |event| event.is_entrant(&my_id) && !event.eliminated.contains(&my_id))
    }

    /// More than one table was needed for the field.
    fn multi_table_event(event: &Tournament) -> bool {
        event.seats_per_table > 0 && event.entrants.len() as u32 > event.seats_per_table
    }

    pub(super) fn at_final_table(&self) -> bool {
        self.event().map_or(false, |event| {
            event.status == TournamentStatus::Running && event.tables.len() == 1 && Self::multi_table_event(event)
        })
    }

    /// Other tables are still playing the round this table has finished.
    pub(super) fn waiting_for_tables(&self) -> bool {
        self.event().map_or(false, |event| event.status == TournamentStatus::Running && event.tables.len() > 1)
            && self.game.as_ref().map_or(false, |game| !game.is_betting_round())
    }

    pub(super) fn tournament_name(&self, id: &str) -> String {
        if id == self.my_id() {
            return "You".to_string();
        }
        self.player_name(id).unwrap_or_else(|| tournament_service::display_name(id))
    }

    /// First step of loading a tournament table (`GameMsg::Loaded`). There
    /// is no buy-in step: an entrant connects and plays, anyone else watches.
    pub(super) fn load_tournament(&mut self, ctx: &Context<Self>, snapshot: TableSnapshot) {
        self.config = snapshot.config;
        self.table_active = snapshot.is_active;
        self.modern = true;
        self.sat_out = None;
        self.stage = Stage::Live;
        let info = TourneyInfo { tournament: snapshot.tournament.map(Box::new), table_number: None, names: Vec::new() };
        self.take_tournament_state(ctx, info, &snapshot.players);
        let over = self.event().map_or(false, |event| event.status.is_over());
        if over {
            self.socket = None;
            self.connected = false;
        } else if self.socket.is_none() {
            // (The lookup shows table one, which may not be ours; the
            // socket's first state shows the right table.)
            self.open_socket(ctx);
        }
        if self.event().is_none() {
            // A tournament table whose state did not include the event.
            self.poll_event(ctx);
        }
    }

    /// Take the tournament part of a table state. Returns whether the table
    /// part of that state should be shown (see `Tourney::watch`).
    pub(super) fn take_tournament_state(&mut self, ctx: &Context<Self>, info: TourneyInfo, players: &[PlayerDto]) -> bool {
        for player in players {
            tournament_service::remember_name(&player.id, &player.username);
        }
        for (id, name) in &info.names {
            tournament_service::remember_name(id, name);
        }
        if self.tourney.switch.is_some() {
            // Still the table we are switching away from: take the event,
            // leave the table for `spectator_joined`.
            if let Some(event) = info.tournament {
                self.take_tournament(ctx, *event);
            }
            return false;
        }
        let Some(event) = info.tournament else {
            return !self.is_tournament() || self.tourney.watch.is_none();
        };
        let was_over = self.event().map_or(false, |event| event.status.is_over() || event.status == TournamentStatus::Settling);
        let had_tables = self.event().map_or(0, |event| event.tables.len());
        self.take_tournament(ctx, *event);
        let over = self.event().map_or(false, |event| event.status.is_over() || event.status == TournamentStatus::Settling);
        if over {
            // The last state is an empty table; keep the final hand on screen.
            return !was_over && !players.is_empty();
        }

        let my_id = self.my_id();
        let seated = players.iter().any(|player| player.id == my_id);
        if let Some(number) = info.table_number {
            let previous = self.tourney.table_number.replace(number);
            let final_table = self.at_final_table();
            let became_final = final_table && had_tables > 1;
            if previous.is_some_and(|previous| previous != number) {
                // Other people at another table: not arrivals and departures.
                self.roster_known = false;
                self.hand_open = false;
                self.contributed.clear();
                self.last_chips.clear();
                self.header_key.clear();
                if seated && self.tourney.move_noted.take() == Some(number) {
                    // `tournament_moved` said so already.
                    if became_final {
                        self.system("This is the final table");
                    }
                } else if seated {
                    let text = if became_final {
                        format!("You have been moved to the final table (table {})", number)
                    } else {
                        format!("You have been moved to table {}", number)
                    };
                    self.announce = text.clone();
                    self.hand_note = Some((text.clone(), now()));
                    self.system(text);
                } else {
                    self.hole_cards.clear();
                    self.revealed.clear();
                    self.winners.clear();
                    match self.tourney.chosen {
                        // The table a spectator chose is gone and the
                        // server put the socket back on another.
                        Some(chosen) if chosen == previous.unwrap_or(0) && chosen != number => {
                            self.tourney.chosen = None;
                            self.system(format!("Table {} has closed; now showing table {}", chosen, number));
                        }
                        _ if self.tourney.watch.is_none() => self.system(format!("Now showing table {}", number)),
                        _ => {}
                    }
                }
            } else if previous.is_none() && seated && self.event().map_or(false, |event| event.tables.len() > 1) {
                let tables = self.event().map_or(0, |event| event.tables.len());
                self.system(format!("You are at table {} of {}", number, tables));
            } else if became_final {
                let text = if seated { "This is now the final table" } else { "The final table is set" };
                self.announce = text.to_string();
                self.system(text);
            }
        }
        if info.table_number.is_some() && self.tourney.move_noted == info.table_number {
            self.tourney.move_noted = None;
        }
        if seated {
            // A seat again (the event started, or we were moved): play.
            self.tourney.watch = None;
            self.tourney.chosen = None;
        }
        self.tourney.watch.is_none()
    }

    /// Take a newer copy of the event and note what changed in the history.
    pub(super) fn take_tournament(&mut self, ctx: &Context<Self>, event: Tournament) {
        let my_id = self.my_id();
        let first = self.tourney.event.is_none();
        if let Some(old) = &self.tourney.event {
            if old.revision > event.revision {
                return;
            }
        }
        let old = self.tourney.event.replace(event.clone());
        if first {
            // Joining an event under way: its story so far is not news.
            self.tourney.seen_finishes = event.finishes.iter().map(|f| f.player_id.clone()).collect();
            if event.status == TournamentStatus::Running && event.eliminated.contains(&my_id) {
                self.system("You are out of this tournament and watching");
            }
        }
        if let Some(old) = &old {
            if old.status == TournamentStatus::Registering && event.status == TournamentStatus::Running {
                self.roster_known = false;
                // The list of entrants was shown as table one until now.
                self.tourney.table_number = None;
                self.system(format!(
                    "The tournament has started: {} players, prize pool {}",
                    event.entrants.len(),
                    money(event.prize_pool)
                ));
                self.announce = "The tournament has started.".to_string();
            }
            if event.status == TournamentStatus::Running && event.level > old.level {
                self.system(format!(
                    "Level {}: blinds are now {}/{}",
                    event.level,
                    money(event.small_blind),
                    money(event.big_blind)
                ));
            }
            if old.status != TournamentStatus::Cancelled && event.status == TournamentStatus::Cancelled {
                self.system("The tournament was cancelled. Buy-ins are refunded.");
                auth_service::forget_wallet();
            }
        }

        // Eliminations, last place first; the winner is told with the result.
        let mut fresh: Vec<Finish> = event
            .finishes
            .iter()
            .filter(|finish| !self.tourney.seen_finishes.contains(&finish.player_id))
            .cloned()
            .collect();
        fresh.sort_by(|a, b| b.place.cmp(&a.place));
        for finish in fresh {
            self.tourney.seen_finishes.insert(finish.player_id.clone());
            let prize = if finish.prize > 0 { format!(" and wins {}", money(finish.prize)) } else { String::new() };
            if finish.player_id == my_id {
                let prize = prize.replace(" and wins ", " and won ");
                let text = if finish.place == 1 {
                    format!("You won the tournament{}", prize)
                } else {
                    format!("You finished in {} place of {}{}", ordinal(finish.place), event.entrants.len(), prize)
                };
                self.announce = text.clone();
                self.hole_cards.clear();
                self.system(text);
            } else if finish.place == 1 {
                let prize = prize.replace(" and wins ", " and ");
                self.system(format!("{} wins the tournament{}", self.tournament_name(&finish.player_id), prize));
            } else {
                self.system(format!(
                    "{} is out in {} place{}",
                    self.tournament_name(&finish.player_id),
                    ordinal(finish.place),
                    prize
                ));
            }
        }

        if old.as_ref().map_or(false, |old| old.status == TournamentStatus::Settling)
            && event.status == TournamentStatus::Completed
        {
            // Settled: the prizes have reached the wallets.
            auth_service::forget_wallet();
        }
        if event.status == TournamentStatus::Completed {
            // Finishes are recorded (and progress credited) now.
            self.progress_event_done();
        }
        let ended = event.status.is_over() || event.status == TournamentStatus::Settling;
        if ended && !std::mem::replace(&mut self.tourney.completed_noted, true) {
            if event.status != TournamentStatus::Cancelled {
                self.tourney.standings_open = true;
                if !first {
                    self.system("The tournament is over");
                }
            }
            // Prizes (or refunds) are in the wallet now.
            auth_service::forget_wallet();
            self.tourney.watch = None;
            if let Some(game) = &mut self.game {
                game.current_player = None;
                if game.is_betting_round() {
                    game.phase = "finished".to_string();
                }
            }
        }
        self.learn_names(ctx);
    }

    /// Fallback for a server that lists entrants by id only (newer ones
    /// name them in `entrantDetails` and `finishes[].username`, which the
    /// table states and `tournament_service` put in the name cache): look
    /// at the tables whose players we still cannot name, once a round.
    fn learn_names(&mut self, ctx: &Context<Self>) {
        let Some(event) = self.event() else { return };
        if event.status != TournamentStatus::Running {
            return;
        }
        let round = event.hand_number;
        let wanted: Vec<u32> = event
            .tables
            .iter()
            .filter(|table| table.player_ids.iter().any(|id| tournament_service::known_name(id).is_none()))
            .map(|table| table.table_number)
            .filter(|number| !self.tourney.names_asked.contains(&(*number, round)))
            .collect();
        for number in wanted {
            self.tourney.names_asked.insert((number, round));
            let path = format!("/api/tables/{}?table={}", ctx.props().room_id, number);
            let link = ctx.link().clone();
            wasm_bindgen_futures::spawn_local(async move {
                if let Ok(snapshot) = api::get::<TableSnapshot>(&path, table_service::read_auth()).await {
                    for player in &snapshot.players {
                        tournament_service::remember_name(&player.id, &player.username);
                    }
                    link.send_message(GameMsg::NamesLearned);
                }
            });
        }
    }

    fn poll_event(&self, ctx: &Context<Self>) {
        let id = ctx.props().room_id.clone();
        let link = ctx.link().clone();
        wasm_bindgen_futures::spawn_local(async move {
            // (With the token: a club's event is described to members only.)
            let result = api::get::<Tournament>(&format!("/api/tournaments/{}", id), table_service::read_auth()).await;
            link.send_message(GameMsg::EventLoaded(result.map(Box::new).map_err(error_text)));
        });
    }

    fn poll_watched_table(&self, ctx: &Context<Self>, number: u32) {
        let path = format!("/api/tables/{}?table={}", ctx.props().room_id, number);
        let link = ctx.link().clone();
        wasm_bindgen_futures::spawn_local(async move {
            let result = api::get::<TableSnapshot>(&path, table_service::read_auth()).await;
            link.send_message(GameMsg::WatchLoaded(number, result.map(Box::new).map_err(error_text)));
        });
    }

    /// Once a second (see `tick`).
    pub(super) fn tournament_tick(&mut self, ctx: &Context<Self>) {
        let Some(status) = self.event().map(|event| event.status) else { return };
        if status.is_over() || self.replaced {
            return;
        }
        self.tourney.ticks += 1;
        // The socket says everything while a hand is being played here.
        // Between rounds, before the start and without a connection, look
        // the event up: assignments change after each round.
        let quiet = status != TournamentStatus::Running || !self.connected || self.betting_game().is_none();
        // (With a live connection the table states carry the event, so the
        // lookup is only a slow safety net there.)
        let every = if self.connected && self.tourney.watch.is_none() { EVENT_POLL_TICKS * 4 } else { EVENT_POLL_TICKS };
        if (quiet || self.tourney.watch.is_some()) && self.tourney.ticks % every == 0 {
            self.poll_event(ctx);
        }
        if let Some(number) = self.tourney.watch {
            if self.tourney.ticks % WATCH_POLL_TICKS == 0 {
                self.poll_watched_table(ctx, number);
            }
        }
        if let Some((number, at)) = self.tourney.switch {
            if now() - at > SWITCH_WAIT_MS {
                // No answer to `spectate_table`: a server without it.
                self.tourney.switch = None;
                self.tourney.chosen = None;
                if Some(number) == self.tourney.table_number {
                    self.resync_wanted = true;
                } else {
                    self.watch_from_snapshots(ctx, number);
                }
            }
        }
    }

    /// We were moved to another table (`tournament_moved`). The state that
    /// shows the new table follows; say so now.
    pub(super) fn note_move(&mut self, to_table: u32) -> bool {
        if !self.is_tournament() || self.tourney.table_number == Some(to_table) {
            // (Already there: the state came first and said it.)
            return false;
        }
        if self.tourney.move_noted.replace(to_table) == Some(to_table) {
            return false;
        }
        let text = format!("You have been moved to table {}", to_table);
        self.announce = text.clone();
        self.hand_note = Some((text.clone(), now()));
        self.system(text);
        true
    }

    /// We are out (`tournament_eliminated`, sent to the player's own
    /// sockets). The event's `finishes` say the same a moment later.
    pub(super) fn note_elimination(&mut self, player_id: &str, place: u32, prize: i64) -> bool {
        if player_id != self.my_id() || place <= 1 || !self.tourney.seen_finishes.insert(player_id.to_string()) {
            return false;
        }
        let entrants = self.event().map_or(0, |event| event.entrants.len());
        let mut text = format!("You finished in {} place", ordinal(place));
        if entrants > 0 {
            text.push_str(&format!(" of {}", entrants));
        }
        if prize > 0 {
            text.push_str(&format!(" and won {}", money(prize)));
        }
        self.announce = text.clone();
        self.hole_cards.clear();
        self.system(text);
        if prize > 0 {
            auth_service::forget_wallet();
        }
        true
    }

    /// `spectate_table` named a table the event does not have (it closed
    /// between the event we hold and the click): back to table one.
    pub(super) fn board_unknown(&mut self) -> bool {
        if !self.opened {
            // Refused at the connection itself (`&table=N` in the socket
            // URL): close 4000 follows; see `board_refused`.
            return self.board_refused();
        }
        let Some((number, _)) = self.tourney.switch.take() else { return false };
        self.tourney.chosen = None;
        if number == 1 {
            self.system("Table 1 is not being played right now");
            self.resync_wanted = true;
        } else {
            self.system(format!("Table {} is no longer in play; showing table 1", number));
            self.spectate(1);
        }
        true
    }

    /// The socket was opened on a table the event no longer has (it closed
    /// while we were away): forget the choice; the next connection follows
    /// table one. True the first time (frame and close both report it).
    pub(super) fn board_refused(&mut self) -> bool {
        let Some(number) = self.tourney.chosen.take() else { return false };
        self.tourney.switch = None;
        self.system(format!("Table {} is no longer in play; showing table 1", number));
        true
    }

    /// The table a spectator's new connection should open on.
    pub(super) fn connect_board(&self) -> Option<u32> {
        self.tourney.chosen.filter(|_| self.is_tournament() && !self.in_event())
    }

    /// Ask the socket to follow a table. False without a connection.
    fn spectate(&mut self, number: u32) -> bool {
        let Some(socket) = self.socket.as_ref().filter(|_| self.connected) else { return false };
        socket.send("spectate_table", json!({ "tableNumber": number }));
        self.tourney.switch = Some((number, now()));
        self.tourney.chosen = (number != 1).then_some(number);
        true
    }

    /// A new connection follows table one; go back to the table a
    /// spectator had chosen.
    pub(super) fn resume_spectating(&mut self) {
        if let Some(number) = self.tourney.chosen {
            // (Not needed when the connection was opened on that table.)
            if self.is_tournament() && !self.in_event() && self.socket_board != Some(number) {
                self.spectate(number);
            }
        }
    }

    fn watch_from_snapshots(&mut self, ctx: &Context<Self>, number: u32) {
        self.tourney.watch = Some(number);
        self.system(format!(
            "Showing table {} from snapshots taken every {} seconds: there is no live connection to it. Play-by-play, shown hands and chat are missing.",
            number, WATCH_POLL_TICKS
        ));
        self.poll_watched_table(ctx, number);
    }

    pub(super) fn event_loaded(&mut self, ctx: &Context<Self>, result: Result<Box<Tournament>, String>) -> bool {
        let Ok(event) = result else { return false };
        let before = self.event().map(|event| event.revision);
        self.take_tournament(ctx, *event);
        let my_id = self.my_id();
        let assigned = self.event().and_then(|event| event.table_of(&my_id));
        if self.connected && assigned.is_some() && assigned != self.tourney.table_number {
            // We were moved and the socket has not said so yet.
            self.resync_wanted = true;
        }
        if let (Some(number), Some(event)) = (self.tourney.watch, self.event()) {
            if !event.tables.iter().any(|table| table.table_number == number) {
                self.stop_watching(format!("Table {} has closed; its players were moved", number));
            }
        }
        before != self.event().map(|event| event.revision)
    }

    fn stop_watching(&mut self, why: String) {
        self.tourney.watch = None;
        self.players.clear();
        self.game = None;
        self.roster_known = false;
        self.system(why);
        // Back to the table the socket follows.
        self.resync_wanted = true;
    }

    /// A spectator picks a table: the socket is asked to follow it
    /// (`spectate_table`). Without a connection it is shown from lookups.
    pub(super) fn watch_table(&mut self, ctx: &Context<Self>, number: u32) -> bool {
        if self.me().is_some() && self.tourney.watch.is_none() {
            return false;
        }
        let live = self.tourney.table_number.unwrap_or(1);
        self.players.clear();
        self.game = None;
        self.hole_cards.clear();
        self.revealed.clear();
        self.winners.clear();
        self.hand_note = None;
        self.contributed.clear();
        self.last_chips.clear();
        self.hand_open = false;
        self.roster_known = false;
        self.tourney.watch = None;
        self.header_key.clear();
        if self.spectate(number) {
            // `spectator_joined` brings the table and says which it is.
        } else if number == live {
            self.tourney.chosen = None;
            self.system(format!("Showing table {} live", number));
            self.resync_wanted = true;
        } else {
            self.watch_from_snapshots(ctx, number);
        }
        true
    }

    pub(super) fn watch_loaded(&mut self, number: u32, result: Result<Box<TableSnapshot>, String>) -> bool {
        if self.tourney.watch != Some(number) {
            return false;
        }
        match result {
            Ok(snapshot) => {
                for player in &snapshot.players {
                    tournament_service::remember_name(&player.id, &player.username);
                }
                // A snapshot, not a feed: show it as it is, with no history.
                self.players = snapshot.players;
                self.game = snapshot.game_state;
                self.pot_complete = false;
                self.contributed.clear();
                self.finished_since = None;
                true
            }
            Err(error) if error.to_ascii_lowercase().contains("not found") => {
                // "A retired table number returns 404 after consolidation."
                self.stop_watching(format!("Table {} has closed; its players were moved", number));
                true
            }
            Err(_) => false,
        }
    }

    /// Leaving the page does not give up a tournament seat (nothing does,
    /// short of elimination): the socket is simply dropped.
    pub(super) fn leave_tournament(&mut self, ctx: &Context<Self>) {
        self.socket = None;
        self.connected = false;
        self.leaving = true;
        if let Some(navigator) = ctx.link().navigator() {
            navigator.push(&AppRoute::Tournament { id: ctx.props().room_id.clone() });
        }
    }

    // ---- Text -----------------------------------------------------------

    /// What the centre of the table says when no hand is being played.
    pub(super) fn tournament_idle_text(&self) -> String {
        let Some(event) = self.event() else { return "Loading the tournament...".to_string() };
        match event.status {
            TournamentStatus::Registering => {
                let mut text = format!(
                    "Waiting for the tournament to start. {} of {} players registered.",
                    event.registered.max(event.entrants.len() as u32),
                    event.max_players
                );
                if let Some(at) = event.starts_at {
                    let date = js_sys::Date::new(&at.into());
                    let when: String = date.to_locale_string("default", &js_sys::Object::new()).into();
                    text.push_str(&format!(" Scheduled start: {}.", when));
                } else {
                    text.push_str(" It starts when the field is full or the organiser starts it.");
                }
                text
            }
            TournamentStatus::Running if self.tourney.watch.is_some() => "Loading the table...".to_string(),
            TournamentStatus::Running if event.tables.len() > 1 => {
                "Waiting for the other tables to finish this round".to_string()
            }
            TournamentStatus::Running => "The next hand is being dealt...".to_string(),
            TournamentStatus::Settling => "The tournament is over. Prizes are being paid.".to_string(),
            TournamentStatus::Completed => "The tournament is over.".to_string(),
            TournamentStatus::Cancelled => "The tournament was cancelled. Buy-ins are refunded.".to_string(),
            TournamentStatus::Unknown => "Waiting for the tournament.".to_string(),
        }
    }

    /// "Blinds go up after this hand: 20/40".
    fn next_level_text(event: &Tournament) -> Option<String> {
        if event.status != TournamentStatus::Running || event.hands_per_level == 0 || event.hand_number == 0 {
            return None;
        }
        // The blinds double between levels, up to the prize pool.
        let next_big = (event.big_blind * 2).min(event.prize_pool.max(event.big_blind));
        if next_big <= event.big_blind {
            return Some("Blinds are at their maximum".to_string());
        }
        let left = event.hands_per_level - (event.hand_number - 1) % event.hands_per_level;
        let when = if left == 1 { "after this hand".to_string() } else { format!("in {} hands", left) };
        Some(format!("Blinds go up {}: {}/{}", when, money(next_big / 2), money(next_big)))
    }

    // ---- Views ----------------------------------------------------------

    fn event_link(&self, ctx: &Context<Self>, class: &'static str, text: &'static str) -> Html {
        html! {
            <Link<AppRoute> to={AppRoute::Tournament { id: ctx.props().room_id.clone() }} classes={class}>{text}</Link<AppRoute>>
        }
    }

    /// The strip under the page header: where the event stands.
    pub(super) fn view_tournament_bar(&self, ctx: &Context<Self>) -> Html {
        let Some(event) = self.event() else {
            return html! { <section class="pp-tourney" aria-label="Tournament"><span>{"Loading the tournament..."}</span></section> };
        };
        let link = ctx.link();
        let running = event.status == TournamentStatus::Running;
        let seated = self.me().is_some() && self.tourney.watch.is_none();
        let shown = self.tourney.watch.or(self.tourney.table_number);
        let table_text = if !running {
            None
        } else if self.at_final_table() {
            Some("Final table".to_string())
        } else {
            shown.map(|number| format!("Table {} of {}", number, event.tables.len().max(1)))
        };
        let payouts: Vec<String> = event
            .prizes
            .iter()
            .enumerate()
            .filter(|(_, prize)| **prize > 0)
            .map(|(index, prize)| format!("{} {}", ordinal(index as u32 + 1), money(*prize)))
            .collect();
        let my_finish = self.my_finish().filter(|_| !event.status.is_over() || !self.tourney.standings_open);
        let can_pick = running && !seated && event.tables.len() > 1;
        let live_table = self.tourney.table_number.unwrap_or(1);
        html! {
            <section class="pp-tourney" aria-label="Tournament">
                <div class="pp-tourney-facts">
                    <span class={classes!("pp-tourney-status", event.status.wire())}>{event.status.label()}</span>
                    if running {
                        <span class="pp-tourney-level">{format!("Level {}", event.level)}</span>
                    }
                    if event.status == TournamentStatus::Cancelled {
                        // The field and the pool are emptied by the refund.
                        <span class="pp-tourney-left">{"Buy-ins refunded"}</span>
                    } else {
                        <span class="pp-tourney-blinds">{format!("Blinds {}/{}", money(event.small_blind), money(event.big_blind))}</span>
                        if let Some(next) = Self::next_level_text(event) {
                            <span class="pp-tourney-next">{next}</span>
                        }
                        if event.status == TournamentStatus::Registering {
                            <span class="pp-tourney-left">{format!("{} of {} registered", event.entrants.len(), event.max_players)}</span>
                        } else {
                            <span class="pp-tourney-left">{format!("{} of {} players left", event.players_left(), event.entrants.len())}</span>
                        }
                        <span class="pp-tourney-pool">{format!("Prize pool {}", money(event.prize_pool))}</span>
                        if !payouts.is_empty() {
                            <span class="pp-tourney-payouts" title="What each finishing place pays">{format!("Pays {}", payouts.join(", "))}</span>
                        }
                    }
                    if let Some(text) = table_text {
                        <span class="pp-tourney-table">{text}</span>
                    }
                    { self.event_link(ctx, "pp-tourney-link", "Event page") }
                    if event.status.is_over() && !self.tourney.standings_open && !event.finishes.is_empty() {
                        <button type="button" class="pp-btn small subtle" onclick={link.callback(|_| GameMsg::Standings(true))}>{"Final standings"}</button>
                    }
                </div>
                if let Some(finish) = my_finish {
                    <div class={classes!("pp-tourney-result", (finish.prize > 0).then_some("paid"))} role="status">
                        <strong>{ if finish.place == 1 {
                            "You won the tournament".to_string()
                        } else {
                            format!("You finished in {} place of {}", ordinal(finish.place), event.entrants.len())
                        } }</strong>
                        <span>{ if finish.prize > 0 {
                            format!(" and won {} chips. They are in your wallet once the event has settled.", money(finish.prize))
                        } else {
                            ", outside the prizes.".to_string()
                        } }</span>
                        if running {
                            <span>{" You can keep watching."}</span>
                        }
                        if event.status == TournamentStatus::Completed {
                            {" "}{ self.view_progress_link() }
                        }
                    </div>
                }
                if can_pick {
                    <div class="pp-tourney-tables" role="group" aria-label="Table to watch">
                        <span>{"Watch:"}</span>
                        { for event.tables.iter().map(|table| {
                            let number = table.table_number;
                            let current = shown == Some(number);
                            html! {
                                <button type="button" class={classes!("pp-chip-btn", current.then_some("current"))}
                                    aria-pressed={current.to_string()}
                                    onclick={link.callback(move |_| GameMsg::WatchTable(number))}>
                                    { format!("Table {} · {} players", number, table.player_ids.len()) }
                                </button>
                            }
                        }) }
                        <span class="pp-note">{ if self.tourney.watch.is_some() {
                            format!("This table is refreshed every {} seconds, without hand history, shown hands or chat: there is no live connection to it right now.", WATCH_POLL_TICKS)
                        } else if let Some((number, _)) = self.tourney.switch {
                            format!("Switching to table {}...", number)
                        } else {
                            format!("Table {} is shown live.", live_table)
                        } }</span>
                    </div>
                }
            </section>
        }
    }

    /// The controls panel of someone who is not playing a hand: before the
    /// start, as a spectator, after elimination and after the end.
    pub(super) fn view_tournament_status(&self, ctx: &Context<Self>) -> Html {
        let Some(event) = self.event() else {
            return html! { <div class="pp-status" role="status">{"Loading the tournament..."}</div> };
        };
        let my_id = self.my_id();
        let entrant = event.is_entrant(&my_id);
        let (status, note) = match event.status {
            TournamentStatus::Registering if entrant => (
                "You are registered. Waiting for the tournament to start.".to_string(),
                "Stay on this page: the first hand is dealt here as soon as the event starts. Registration and withdrawal are on the event page.".to_string(),
            ),
            TournamentStatus::Registering => (
                "This tournament has not started yet.".to_string(),
                "You are not registered. Register on the event page to play; without a registration you can watch from here once it starts.".to_string(),
            ),
            TournamentStatus::Running if self.my_finish().is_some() => (
                "You are out of the tournament and watching.".to_string(),
                "Your finishing place is final. The event page shows the standings as players go out.".to_string(),
            ),
            TournamentStatus::Running if entrant => (
                "Waiting for your table...".to_string(),
                "You are in this tournament. Your table appears here as soon as the server sends it.".to_string(),
            ),
            TournamentStatus::Running => (
                "You are watching this tournament.".to_string(),
                "Registration closed when it started. There are no late entries or rebuys.".to_string(),
            ),
            TournamentStatus::Cancelled => (
                "The tournament was cancelled.".to_string(),
                "Every buy-in is refunded to the wallet it came from.".to_string(),
            ),
            _ => (
                "The tournament is over.".to_string(),
                "Prizes are paid into the winners' wallets.".to_string(),
            ),
        };
        html! {
            <>
                <div class="pp-status" role="status">{status}</div>
                <p class="pp-note">{note}</p>
                <div class="pp-notice-actions">
                    { self.event_link(ctx, "pp-btn small", "Event page") }
                    <Link<AppRoute> to={AppRoute::Tournaments} classes="pp-btn small subtle">{"All tournaments"}</Link<AppRoute>>
                </div>
            </>
        }
    }

    /// Final standings, shown when `tournament_complete` arrives (or the
    /// page is opened on a finished event).
    pub(super) fn view_standings(&self, ctx: &Context<Self>) -> Html {
        let Some(event) = self.event() else { return html! {} };
        let link = ctx.link();
        let my_id = self.my_id();
        let mut finishes = event.finishes.clone();
        finishes.sort_by(|a, b| a.place.cmp(&b.place).then(b.prize.cmp(&a.prize)));
        let mine = finishes.iter().find(|finish| finish.player_id == my_id);
        let winner = event
            .winner_id
            .clone()
            .or_else(|| finishes.first().filter(|f| f.place == 1).map(|f| f.player_id.clone()));
        let settling = event.status == TournamentStatus::Settling;
        html! {
            <div class="pp-overlay">
                <div class="pp-dialog pp-standings" role="dialog" aria-modal="true" aria-labelledby="pp-standings-title">
                    <h2 id="pp-standings-title">{format!("{}: final standings", event.name)}</h2>
                    if let Some(winner) = &winner {
                        <p class="pp-standings-winner">
                            { if *winner == my_id {
                                "You won the tournament!".to_string()
                            } else {
                                format!("{} won the tournament.", self.tournament_name(winner))
                            } }
                        </p>
                    }
                    if let Some(finish) = mine {
                        <p class={classes!("pp-standings-mine", (finish.prize > 0).then_some("paid"))}>
                            { if finish.prize > 0 {
                                format!("You finished {} of {} and won {} chips.", ordinal(finish.place), event.entrants.len(), money(finish.prize))
                            } else {
                                format!("You finished {} of {}, outside the prizes.", ordinal(finish.place), event.entrants.len())
                            } }
                        </p>
                    }
                    <table class="pp-standings-table">
                        <thead>
                            <tr><th scope="col">{"Place"}</th><th scope="col">{"Player"}</th><th scope="col">{"Prize"}</th></tr>
                        </thead>
                        <tbody>
                            { for finishes.iter().map(|finish| html! {
                                <tr class={classes!((finish.player_id == my_id).then_some("me"), (finish.place == 1).then_some("first"))}>
                                    <td>{ordinal(finish.place)}</td>
                                    <td>{ if finish.player_id == my_id {
                                        format!("{} (you)", self.user.as_ref().map_or("You".to_string(), |u| u.username.clone()))
                                    } else {
                                        self.tournament_name(&finish.player_id)
                                    } }</td>
                                    <td>{ if finish.prize > 0 { money(finish.prize) } else { "–".to_string() } }</td>
                                </tr>
                            }) }
                        </tbody>
                    </table>
                    <p class="pp-note">
                        { if settling {
                            format!("Prize pool {}. Prizes are being paid; your wallet shows yours once the event has settled.", money(event.prize_pool))
                        } else {
                            format!("Prize pool {}. Prizes are in the winners' wallets.", money(event.prize_pool))
                        } }
                        if event.status == TournamentStatus::Completed && self.my_finish().is_some() {
                            {" "}{ self.view_progress_link() }
                        }
                    </p>
                    <div class="pp-notice-actions">
                        { self.event_link(ctx, "pp-btn", "Event page") }
                        <Link<AppRoute> to={AppRoute::Tournaments} classes="pp-btn subtle">{"All tournaments"}</Link<AppRoute>>
                        <button type="button" class="pp-btn subtle" onclick={link.callback(|_| GameMsg::Standings(false))}>{"Close"}</button>
                    </div>
                </div>
            </div>
        }
    }
}
