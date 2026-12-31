//! The table side of community games (Phase 8D): a home game or club
//! challenge that only the members of its group can open.
//!
//! - The game's id is the table's id (`communityId` in the table state).
//!   There is no password; the table answers 404 to anyone else.
//! - A member whose role is **viewer** can watch and cannot reserve or buy
//!   a seat (`SPECTATOR_ONLY`). The form is replaced by the reason; the
//!   server decides, the role read here only spares a refused request.
//! - A member without a seat gets the public picture over the table's
//!   socket: `spectator_briefing` (boards with public stacks, pot, phase,
//!   up to five recent hands with winners and amounts, a club challenge's
//!   standings; never cards or an action log), kept current from the
//!   public table states that follow. Nothing here is a seat, and the
//!   socket carries no buy-in.
//! - `community_access_revoked`, then close 4003: our place in the group
//!   ended. Everything on screen is cleared, the reason is said, and the
//!   page does not connect again.
//! - Chat stays with seated players: nothing is offered from this view.

use serde_json::json;
use yew::prelude::*;

use super::launch;
use super::{money, now, ClubGone, GamePage, Stage};
use crate::services::community_service::{self, Role};
use crate::services::protocol::{Briefing, BriefingBoard, CloseCause, PlayerDto, Refusal, TableEvent};

/// The least time between two briefing requests (they count against the
/// table's limit on state requests: ten in ten seconds for a connection).
const BRIEFING_GAP_MS: f64 = 4_000.0;

pub(crate) const WATCH_ONLY_TITLE: &str = "You are watching this game";
pub(crate) const WATCH_ONLY_TEXT: &str = "Your role in this group is viewer: you can watch the game, and you cannot reserve or buy a seat. The group's owner can change your role.";
pub(crate) const REVOKED_TITLE: &str = "You no longer have access to this game";
pub(crate) const REVOKED_TEXT: &str = "Your place in the group this game belongs to has ended (you left, were removed, or the group was archived), so the table has been closed for you. You are still signed in.";

/// What the watching view says about a board's phase.
pub(crate) fn phase_words(phase: &str) -> &'static str {
    match phase {
        "pre_flop" => "Before the flop",
        "flop" => "On the flop",
        "turn" => "On the turn",
        "river" => "On the river",
        "showdown" => "Showdown",
        "" | "waiting" | "finished" => "Between hands",
        _ => "Hand in play",
    }
}

/// Bring one board of a briefing up to date from a public table state.
pub(crate) fn board_from_state(table_number: u32, players: &[PlayerDto], pot: i64, phase: &str) -> BriefingBoard {
    let mut seats: Vec<_> = players.iter().map(|p| (p.id.clone(), p.username.clone(), p.chips, Some(p.position))).collect();
    seats.sort_by_key(|seat| seat.3);
    BriefingBoard { table_number, pot, phase: phase.to_string(), seats }
}

pub(crate) fn merge_board(briefing: &mut Briefing, board: BriefingBoard) {
    match briefing.boards.iter_mut().find(|known| known.table_number == board.table_number) {
        Some(known) => *known = board,
        None => {
            briefing.boards.push(board);
            briefing.boards.sort_by_key(|board| board.table_number);
        }
    }
}

/// The names of a club challenge's sides, by club id, from the game's record.
pub(crate) fn side_names(game: &community_service::Game) -> Vec<(String, String)> {
    [(&game.home, &game.home_name), (&game.away, &game.away_name)]
        .into_iter()
        .filter_map(|(id, name)| Some((id.clone()?, name.clone().filter(|name| !name.trim().is_empty())?)))
        .collect()
}

pub(crate) fn name_of_side(names: &[(String, String)], club_id: &str) -> Option<String> {
    names.iter().find(|(id, _)| id == club_id).map(|(_, name)| name.clone())
}

/// Whether the seat form may be offered: never to a viewer.
pub(crate) fn may_sit(role: Option<Role>, refused_as_viewer: bool) -> bool {
    !refused_as_viewer && role.is_none_or(Role::can_sit)
}

impl GamePage {
    /// A game only its club's or group's members can open.
    pub(super) fn members_only(&self) -> bool {
        self.club.is_some() || self.community.is_some()
    }

    /// The table state names the community game this table is.
    pub(super) fn note_community(&mut self, ctx: &Context<Self>, community_id: Option<&str>) {
        let Some(id) = community_id.filter(|id| !id.is_empty()) else { return };
        if self.community.as_deref() == Some(id) {
            return;
        }
        self.community = Some(id.to_string());
        self.role = community_service::role_at(&self.room);
        self.read_role(ctx);
    }

    /// One read of our role in the game's group.
    pub(super) fn read_role(&self, ctx: &Context<Self>) {
        let table_id = self.room.clone();
        let link = ctx.link().clone();
        wasm_bindgen_futures::spawn_local(async move {
            // The answer arrives through `ROLE_EVENT` when it changed; a
            // failure leaves what was known (the server still decides).
            let _ = community_service::refresh_role(&table_id).await;
            link.send_message(super::GameMsg::RoleChanged);
        });
    }

    /// Our role was read again (or changed elsewhere in the app).
    pub(super) fn role_changed(&mut self, ctx: &Context<Self>) -> bool {
        if self.community.is_none() {
            return false;
        }
        let role = community_service::role_at(&self.room);
        if role == self.role {
            return false;
        }
        self.role = role;
        if role.is_some_and(Role::can_sit) && self.refused_as_viewer {
            // Promoted to player: the form is offered again.
            self.refused_as_viewer = false;
        }
        if matches!(self.stage, Stage::BuyIn) {
            self.load_table(ctx);
        }
        true
    }

    /// A viewer: the seat form is not offered.
    pub(super) fn watch_only(&self) -> bool {
        self.community.is_some() && !may_sit(self.role, self.refused_as_viewer)
    }

    /// The server answered `SPECTATOR_ONLY`.
    pub(super) fn refused_as_viewer(&mut self) {
        self.refused_as_viewer = true;
        self.error = None;
        self.announce = WATCH_ONLY_TEXT.to_string();
    }

    /// Without a seat at a community game: the socket is open for the
    /// public picture only.
    pub(super) fn briefing_mode(&self) -> bool {
        self.community.is_some() && matches!(self.stage, Stage::BuyIn | Stage::Joining)
    }

    /// Open the watching socket once the table is known and we hold no seat.
    pub(super) fn watch_community(&mut self, ctx: &Context<Self>) {
        if self.community.is_some() && self.socket.is_none() && !self.halted && !self.leaving {
            self.open_socket(ctx);
        }
    }

    fn ask_briefing(&mut self) {
        let at = now();
        if self.socket.is_none() || !self.connected || at - self.briefing_at < BRIEFING_GAP_MS {
            return;
        }
        self.briefing_at = at;
        self.sync_times.push(at);
        if let Some(socket) = &self.socket {
            socket.send("spectator_briefing", json!({}));
        }
    }

    /// A frame on the watching socket. `None`: not handled here, the
    /// table's ordinary handling applies (restrictions, session, limits).
    pub(super) fn briefing_event(&mut self, ctx: &Context<Self>, event: &TableEvent) -> Option<bool> {
        match event {
            TableEvent::Connected => {
                self.opened = true;
                self.connected = true;
                self.reconnects = 0;
                self.limit_refusals = 0;
                self.briefing_at = 0.0;
                self.ask_briefing();
                Some(true)
            }
            TableEvent::Briefing(briefing) => {
                self.briefing = Some(briefing.clone());
                if !briefing.standings.is_empty() && self.side_names.is_empty() && !std::mem::replace(&mut self.side_names_asked, true) {
                    // The briefing names the sides by club id only; the
                    // game's own record has their names. One read.
                    let table_id = self.room.clone();
                    let link = ctx.link().clone();
                    wasm_bindgen_futures::spawn_local(async move {
                        if let Ok(game) = community_service::game(&table_id).await {
                            link.send_message(super::GameMsg::SideNames(side_names(&game)));
                        }
                    });
                }
                Some(true)
            }
            // Chat: read by everyone; a watching member's own line is
            // taken between hands and refused during one.
            TableEvent::Chat { .. } | TableEvent::ChatRefused(_) => None,
            TableEvent::TableState { players, game, .. } | TableEvent::Synced { players, game, .. } => {
                let me = self.my_id();
                if players.iter().any(|p| p.id == me) {
                    // A seat is ours (taken in another tab): show the table.
                    self.load_table(ctx);
                    return Some(false);
                }
                self.players = players.clone();
                // (Whether a hand is on decides if the table takes a
                // watching member's chat line.)
                self.game = game.clone();
                let (pot, phase) = game.as_ref().map(|g| (g.pot, g.phase.clone())).unwrap_or((0, String::new()));
                let number = self.briefing.as_ref().map_or(1, |b| b.table_number);
                let board = board_from_state(number, players, pot, &phase);
                merge_board(self.briefing.get_or_insert_with(Briefing::default), board);
                Some(true)
            }
            TableEvent::HandResult(_) => {
                // The list of recent hands changed.
                self.briefing_at = self.briefing_at.min(now() - BRIEFING_GAP_MS);
                self.ask_briefing();
                Some(false)
            }
            TableEvent::WatchOnly => {
                self.refused_as_viewer();
                Some(true)
            }
            TableEvent::CommunityAccessRevoked | TableEvent::ClubAccessRevoked => {
                self.end_club(ClubGone::Revoked);
                Some(true)
            }
            TableEvent::Refused(Refusal::TableUnavailable) => {
                self.refusal = Some(Refusal::TableUnavailable);
                self.end_club(ClubGone::Unavailable);
                Some(true)
            }
            TableEvent::Closed(code, reason) => {
                self.socket = None;
                self.connected = false;
                if self.leaving || self.halted {
                    return Some(false);
                }
                if self.refusal.is_some() || self.restriction.is_some() || self.limit_hit.is_some() {
                    return None;
                }
                match CloseCause::of(*code, reason) {
                    CloseCause::ClubRevoked => {
                        self.end_club(ClubGone::Revoked);
                        Some(true)
                    }
                    CloseCause::TableClosed => {
                        self.end_club(ClubGone::Closed);
                        Some(true)
                    }
                    _ if Refusal::of_close(*code, reason).is_some() || launch::revalidate_for(*code).is_some() => None,
                    _ => {
                        // An ordinary drop: look the game up again, a few
                        // times at most. A game closed to us answers 404.
                        self.schedule_reconnect(ctx);
                        Some(true)
                    }
                }
            }
            TableEvent::Version(_)
            | TableEvent::Deal { .. }
            | TableEvent::SyncUnchanged
            | TableEvent::RosterChanged
            | TableEvent::Other(_) => Some(false),
            // Restrictions, the sign-in, connection limits, launch status.
            TableEvent::HeartbeatAck
            | TableEvent::AccountRestricted { .. }
            | TableEvent::ConnectionLimit { .. }
            | TableEvent::Refused(_)
            | TableEvent::ServiceStatus(_)
            | TableEvent::Gated { .. } => None,
            // Everything else describes play at a seat we do not have.
            _ => Some(false),
        }
    }

    /// The public picture for a member without a seat.
    pub(super) fn view_briefing(&self, ctx: &Context<Self>) -> Html {
        if self.community.is_none() {
            return html! {};
        }
        let name_of = |id: &str, briefing: &Briefing| {
            briefing
                .boards
                .iter()
                .flat_map(|board| board.seats.iter())
                .find(|seat| seat.0 == id)
                .map(|seat| seat.1.clone())
                .unwrap_or_else(|| "A player who has left".to_string())
        };
        let Some(briefing) = &self.briefing else {
            return html! {
                <section class="pp-briefing" aria-label="The game so far" data-testid="briefing" data-briefing="waiting">
                    <p class="pp-note" role="status">{ if self.connected { "Asking the table for the game so far..." } else { "Connecting to the table..." } }</p>
                </section>
            };
        };
        let many = briefing.boards.len() > 1;
        html! {
            <section class="pp-briefing" aria-label="The game so far" data-testid="briefing" data-briefing="ready">
                <h3>{"The game so far"}</h3>
                <p class="pp-note">{ if self.connected { "Live from the table. Cards are not part of this view." } else { "Not connected right now; this is the last picture received. Cards are not part of this view." } }</p>
                { for briefing.boards.iter().map(|board| html! {
                    <div class="pp-briefing-board" data-board={board.table_number.to_string()}>
                        <h4>
                            { if many { format!("Table {} · ", board.table_number) } else { String::new() } }
                            { phase_words(&board.phase) }
                            { format!(" · pot {} chips", money(board.pot)) }
                        </h4>
                        if board.seats.is_empty() {
                            <p class="pp-note">{"Nobody is seated yet."}</p>
                        } else {
                            <table class="pp-briefing-seats">
                                <thead><tr><th scope="col">{"Seat"}</th><th scope="col">{"Player"}</th><th scope="col" class="num">{"Chips"}</th></tr></thead>
                                <tbody>
                                    { for board.seats.iter().map(|(_, username, chips, seat)| html! {
                                        <tr>
                                            <td>{ seat.map(|index| (index + 1).to_string()).unwrap_or_else(|| "–".to_string()) }</td>
                                            <td>{username}</td>
                                            <td class="num">{money(*chips)}</td>
                                        </tr>
                                    }) }
                                </tbody>
                            </table>
                        }
                    </div>
                }) }
                if !briefing.standings.is_empty() {
                    <div class="pp-briefing-standings">
                        <h4>{"Club standings"}</h4>
                        <table class="pp-briefing-seats">
                            <thead><tr><th scope="col">{"Side"}</th><th scope="col" class="num">{"Players"}</th><th scope="col" class="num">{"Points"}</th><th scope="col" class="num">{"Prize chips"}</th></tr></thead>
                            <tbody>
                                { for briefing.standings.iter().enumerate().map(|(index, side)| html! {
                                    <tr data-club={side.club_id.clone()}>
                                        <td>{ name_of_side(&self.side_names, &side.club_id).unwrap_or_else(|| format!("Club {}", index + 1)) }</td>
                                        <td class="num">{side.entrants}</td>
                                        <td class="num">{side.points}</td>
                                        <td class="num">{money(side.prizes)}</td>
                                    </tr>
                                }) }
                            </tbody>
                        </table>
                        <p class="pp-note">{"Standings are per club. Points are counted when the event has finished."}</p>
                    </div>
                }
                <div class="pp-briefing-recent">
                    <h4>{"Recent hands"}</h4>
                    if briefing.recent.is_empty() {
                        <p class="pp-note">{"No hand has finished yet."}</p>
                    } else {
                        <ul>
                            { for briefing.recent.iter().map(|hand| html! {
                                <li>
                                    { if many { format!("Table {}: ", hand.table_number) } else { String::new() } }
                                    { if hand.winners.is_empty() { "No award recorded".to_string() } else {
                                        hand.winners.iter().map(|(id, amount)| format!("{} won {} chips", name_of(id, briefing), money(*amount))).collect::<Vec<_>>().join(", ")
                                    } }
                                </li>
                            }) }
                        </ul>
                    }
                </div>
                <div class="pp-row">
                    <button type="button" class="pp-btn subtle" disabled={!self.connected}
                        onclick={ctx.link().callback(|_| super::GameMsg::AskBriefing)}>{"Refresh"}</button>
                </div>
                // Members who watch can read the chat, and write between
                // hands; the table refuses their lines during a hand.
                <div class="pp-briefing-chat">{ self.view_chat(ctx) }</div>
            </section>
        }
    }

    pub(super) fn briefing_asked(&mut self) -> bool {
        self.ask_briefing();
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn player(id: &str, name: &str, chips: i64, position: i64) -> PlayerDto {
        serde_json::from_value(json!({"id": id, "username": name, "chips": chips, "position": position, "status": "active"})).unwrap()
    }

    #[test]
    fn a_viewer_is_never_offered_a_seat() {
        assert!(may_sit(None, false));
        assert!(may_sit(Some(Role::Player), false));
        assert!(may_sit(Some(Role::Owner), false));
        assert!(!may_sit(Some(Role::Viewer), false));
        // The server's refusal counts whatever was read before.
        assert!(!may_sit(Some(Role::Player), true));
        assert!(!may_sit(None, true));
        assert!(WATCH_ONLY_TEXT.contains("cannot reserve or buy a seat"));
    }

    #[test]
    fn the_briefing_is_read_and_kept_current_without_cards() {
        // As answered on staging (a7df43d41f70) to a viewer.
        let frame = json!({"tableId":"t","tableNumber":1,
            "recent":[{"gameId":"g2","tableNumber":1,"winners":[{"playerId":"a","amount":4}]},{"gameId":"g1","tableNumber":1,"winners":[{"playerId":"b","amount":4}]}],
            "boards":[{"tableNumber":1,"pot":0,"phase":"finished","seats":[{"id":"a","username":"pt_a","chips":200,"seat":0},{"id":"b","username":"pt_b","chips":200,"seat":1}]}],
            "stateVersion":36});
        let mut briefing = Briefing::from_payload(&frame);
        assert_eq!((briefing.table_number, briefing.boards.len(), briefing.recent.len(), briefing.standings.len()), (1, 1, 2, 0));
        assert_eq!(briefing.boards[0].seats[1], ("b".to_string(), "pt_b".to_string(), 200, Some(1)));
        assert_eq!(briefing.recent[0].winners, vec![("a".to_string(), 4)]);
        // A later public state moves the board on; the recent hands stay.
        let players = [player("b", "pt_b", 190, 1), player("a", "pt_a", 195, 0)];
        merge_board(&mut briefing, board_from_state(1, &players, 15, "flop"));
        assert_eq!((briefing.boards.len(), briefing.boards[0].pot, briefing.boards[0].phase.as_str()), (1, 15, "flop"));
        assert_eq!(briefing.boards[0].seats[0], ("a".to_string(), "pt_a".to_string(), 195, Some(0)));
        assert_eq!(briefing.recent.len(), 2);
        // A club challenge's sides.
        let challenge = Briefing::from_payload(&json!({"tableNumber":2,"boards":[],"recent":[],
            "standings":[{"clubId":"c1","entrants":3,"points":9,"prizes":1200},{"clubId":"c2","entrants":3,"points":4,"prizes":0}]}));
        assert_eq!((challenge.table_number, challenge.standings[0].points, challenge.standings[1].club_id.as_str()), (2, 9, "c2"));
        let names = vec![("c1".to_string(), "pt Aces".to_string())];
        assert_eq!(name_of_side(&names, "c1").as_deref(), Some("pt Aces"));
        assert_eq!(name_of_side(&names, "c2"), None, "an unnamed side keeps its number");
        assert_eq!(phase_words("finished"), "Between hands");
        assert_eq!(phase_words("river"), "On the river");
    }
}
