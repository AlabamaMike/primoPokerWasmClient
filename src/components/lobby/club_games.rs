// A club's games, for the club page: its cash tables and tournaments, and for
// managers and owners the controls to open a table or tournament and to close
// an empty table.
//
// Club games are private to the club's active members. They never appear in
// the public lobby or tournament list, have no password and no public invite
// link; every read of one needs the member's token (anyone else gets 404).
// The lists come from `GET /api/clubs/{id}/lobby` (read by the club page and
// passed in as raw JSON):
//   tables[]:      { id, clubId, name, format: "cash", players, maxPlayers,
//                    status: "waiting" | "running", gameType, bettingStructure,
//                    smallBlind, bigBlind, minBuyIn, maxBuyIn, handNumber, .. }
//   tournaments[]: the usual tournament object with `clubId`, ongoing first.
use serde_json::Value;
use yew::prelude::*;
use yew_router::prelude::*;

use super::create_room_modal::CreateRoomModal;
use super::lobby_data::{self, betting_name, format_chips};
use crate::components::tournaments::create::CreateTournamentModal;
use crate::components::tournaments::util::start_text;
use crate::services::tournament_service::{self as tournaments, Tournament, TournamentStatus, CLUB_MAX_OPEN_ROOMS};
use crate::types::AppRoute;

#[derive(Properties, PartialEq)]
pub struct ClubGamesProps {
    pub club_id: String,
    pub club_name: String,
    /// The signed-in player is a manager or the owner of the club.
    pub can_host: bool,
    /// `tables` of the club lobby, as the server sent them.
    pub tables: Vec<Value>,
    /// `tournaments` of the club lobby, as the server sent them.
    pub tournaments: Vec<Value>,
    /// Something here changed the lists: read the club lobby again.
    pub on_changed: Callback<()>,
}

/// One cash table of a club, from the club lobby.
#[derive(Debug, Clone, PartialEq)]
pub struct ClubTable {
    pub id: String,
    pub name: String,
    pub players: u32,
    pub max_players: u32,
    pub running: bool,
    pub game_type: String,
    pub betting: String,
    pub small_blind: i64,
    pub big_blind: i64,
    pub min_buy_in: i64,
    pub max_buy_in: i64,
}

impl ClubTable {
    pub fn is_full(&self) -> bool {
        self.max_players > 0 && self.players >= self.max_players
    }

    fn game_line(&self) -> String {
        let game = match self.game_type.as_str() {
            "omaha" => "Omaha",
            _ => "Texas Hold'em",
        };
        format!("{} · {} cash game", game, betting_name(&self.betting))
    }
}

/// Read one `tables[]` entry. `None` for an entry without an id, and for a
/// tournament's room should one ever be listed among the tables.
pub fn club_table_from(entry: &Value) -> Option<ClubTable> {
    let text = |key: &str| entry.get(key).and_then(Value::as_str).map(str::to_string);
    let number = |key: &str| entry.get(key).and_then(Value::as_i64).unwrap_or(0);
    if text("format").is_some_and(|format| format == "tournament") {
        return None;
    }
    let id = text("id").filter(|id| !id.is_empty())?;
    Some(ClubTable {
        name: text("name").unwrap_or_else(|| "Club table".to_string()),
        players: number("players").max(0) as u32,
        max_players: number("maxPlayers").max(0) as u32,
        running: text("status").is_some_and(|status| status == "running"),
        game_type: text("gameType").unwrap_or_default(),
        betting: text("bettingStructure").unwrap_or_default(),
        small_blind: number("smallBlind"),
        big_blind: number("bigBlind"),
        min_buy_in: number("minBuyIn"),
        max_buy_in: number("maxBuyIn"),
        id,
    })
}

/// Read the `tournaments[]` entries: play in progress first, then events
/// taking entries, then finished and cancelled ones (the server's order is
/// kept inside each group).
pub fn club_tournaments_from(entries: &[Value]) -> Vec<Tournament> {
    let mut events: Vec<Tournament> = entries
        .iter()
        .filter_map(|entry| serde_json::from_value::<Tournament>(entry.clone()).ok())
        .filter(|event| !event.id.is_empty())
        .collect();
    events.sort_by_key(|event| match event.status {
        TournamentStatus::Running | TournamentStatus::Settling => 0,
        TournamentStatus::Registering => 1,
        _ => 2,
    });
    events
}

#[derive(Clone, PartialEq)]
enum Dialog {
    None,
    Table,
    Tournament,
}

#[function_component(ClubGames)]
pub fn club_games(props: &ClubGamesProps) -> Html {
    let dialog = use_state(|| Dialog::None);
    // Spendable chips, read when a host opens a create dialog.
    let bankroll = use_state(|| None::<i64>);
    // Table whose "Close table" is waiting for a second press.
    let confirming = use_state(|| None::<String>);
    let closing = use_state(|| None::<String>);
    // (is an error, text, optional link to what was created)
    let notice = use_state(|| None::<(bool, String, Option<AppRoute>)>);

    let tables: Vec<ClubTable> = props.tables.iter().filter_map(club_table_from).collect();
    let events = club_tournaments_from(&props.tournaments);
    // A club table must never be taken for a lobby table by this browser.
    for table in &tables {
        lobby_data::note_club_table(&table.id);
    }
    let open_events = events.iter().filter(|event| !event.status.is_over()).count();
    let open_rooms = tables.len() + open_events;
    let at_limit = open_rooms as u32 >= CLUB_MAX_OPEN_ROOMS;
    let now = js_sys::Date::now();
    let club = (props.club_id.clone(), props.club_name.clone());

    let open_dialog = |which: Dialog| {
        let (dialog, bankroll, notice) = (dialog.clone(), bankroll.clone(), notice.clone());
        Callback::from(move |_: MouseEvent| {
            notice.set(None);
            dialog.set(which.clone());
            let bankroll = bankroll.clone();
            wasm_bindgen_futures::spawn_local(async move {
                if let Some((available, _)) = tournaments::bankroll(false).await {
                    bankroll.set(Some(available));
                }
            });
        })
    };
    let close_dialog = {
        let dialog = dialog.clone();
        Callback::from(move |_| dialog.set(Dialog::None))
    };
    let table_created = {
        let (dialog, notice, on_changed) = (dialog.clone(), notice.clone(), props.on_changed.clone());
        Callback::from(move |(room, _): (crate::types::GameRoom, Option<String>)| {
            dialog.set(Dialog::None);
            notice.set(Some((
                false,
                format!("{} is open for club members.", room.name),
                Some(AppRoute::Game { room_id: room.id }),
            )));
            on_changed.emit(());
        })
    };
    let tournament_created = {
        let (dialog, notice, on_changed) = (dialog.clone(), notice.clone(), props.on_changed.clone());
        Callback::from(move |event: Tournament| {
            dialog.set(Dialog::None);
            notice.set(Some((
                false,
                format!("{} was created for club members.", event.name),
                Some(AppRoute::Tournament { id: event.id }),
            )));
            on_changed.emit(());
        })
    };
    let close_table = |table: &ClubTable| {
        let (confirming, closing, notice, on_changed) =
            (confirming.clone(), closing.clone(), notice.clone(), props.on_changed.clone());
        let (id, name) = (table.id.clone(), table.name.clone());
        Callback::from(move |_: MouseEvent| {
            if confirming.as_deref() != Some(id.as_str()) {
                confirming.set(Some(id.clone()));
                return;
            }
            confirming.set(None);
            closing.set(Some(id.clone()));
            let (closing, notice, on_changed) = (closing.clone(), notice.clone(), on_changed.clone());
            let (id, name) = (id.clone(), name.clone());
            wasm_bindgen_futures::spawn_local(async move {
                let result = lobby_data::close_club_table(&id).await;
                closing.set(None);
                notice.set(Some(match result {
                    Ok(()) => (false, format!("{} is closed.", name), None),
                    Err(error) => (true, format!("{} was not closed. {}", name, error), None),
                }));
                // Also after a refusal: the list on screen was out of date.
                on_changed.emit(());
            });
        })
    };
    let keep_table = {
        let confirming = confirming.clone();
        Callback::from(move |_: MouseEvent| confirming.set(None))
    };
    let dismiss = {
        let notice = notice.clone();
        Callback::from(move |_: MouseEvent| notice.set(None))
    };

    html! {
        <div class="lobby-page tournaments-page club-host">
            <section class="club-games" aria-label={format!("Games of {}", props.club_name)}>
                if let Some((is_error, text, target)) = &*notice {
                    <div class={classes!("lobby-notice", "club-games-notice", if *is_error { "error" } else { "success" })}
                        role={ if *is_error { "alert" } else { "status" } }>
                        <span>
                            {text}
                            if let Some(route) = target {
                                {" "}
                                <Link<AppRoute> to={route.clone()} classes="lobby-notice-link club-open-created">{"Open it"}</Link<AppRoute>>
                            }
                        </span>
                        <button type="button" class="lobby-notice-close" aria-label="Dismiss" onclick={dismiss}>{"×"}</button>
                    </div>
                }

                <div class="club-games-block club-tables">
                    <header class="club-games-head">
                        <h3>{format!("Cash tables ({})", tables.len())}</h3>
                        if props.can_host {
                            <button type="button" class="lobby-btn primary small club-new-table"
                                disabled={at_limit || super::lobby_data::new_table_blocked().is_some()} title={super::lobby_data::new_table_blocked()}
                                onclick={open_dialog(Dialog::Table)}>{"New club table"}</button>
                        }
                    </header>
                    if tables.is_empty() {
                        <p class="club-games-empty">
                            { if props.can_host { "No club table is open. Open one for the members." }
                              else { "No club table is open right now. A manager or the owner can open one." } }
                        </p>
                    } else {
                        <ul class="club-game-list">
                            { for tables.iter().map(|table| {
                                let state = if table.is_full() { ("full", "Full") }
                                    else if table.running { ("running", "Hand in progress") }
                                    else if table.players == 0 { ("empty", "Empty") }
                                    else { ("waiting", "Waiting for players") };
                                let asking = confirming.as_deref() == Some(table.id.as_str());
                                let busy = closing.as_deref() == Some(table.id.as_str());
                                html! {
                                    <li class={classes!("club-game", "club-table", state.0)} key={table.id.clone()}>
                                        <div class="club-game-main">
                                            <span class="club-game-name">{&table.name}</span>
                                            <span class="club-game-line">{table.game_line()}</span>
                                        </div>
                                        <dl class="club-game-facts">
                                            <div><dt>{"Blinds"}</dt><dd>{format!("{}/{}", format_chips(table.small_blind), format_chips(table.big_blind))}</dd></div>
                                            <div><dt>{"Buy-in (chips)"}</dt><dd>{format!("{} – {}", format_chips(table.min_buy_in), format_chips(table.max_buy_in))}</dd></div>
                                            <div><dt>{"Seats"}</dt><dd class="club-seat-count">{format!("{}/{}", table.players, table.max_players)}</dd></div>
                                            <div><dt>{"Now"}</dt><dd>{state.1}</dd></div>
                                        </dl>
                                        <div class="club-game-actions">
                                            <Link<AppRoute> to={AppRoute::Game { room_id: table.id.clone() }}
                                                classes={classes!("lobby-btn", "small", "club-open-table", if table.is_full() { "ghost" } else { "secondary" })}>
                                                { if table.is_full() { "Watch" } else { "Open table" } }
                                            </Link<AppRoute>>
                                            if props.can_host && table.players == 0 {
                                                <button type="button" class={classes!("lobby-btn", "ghost", "small", "club-close-table", asking.then_some("danger"))}
                                                    disabled={busy} onclick={close_table(table)}>
                                                    { if busy { "Closing…" } else if asking { "Confirm close" } else { "Close table" } }
                                                </button>
                                                if asking {
                                                    <button type="button" class="lobby-btn ghost small club-keep-table" onclick={keep_table.clone()}>{"Keep it"}</button>
                                                }
                                            }
                                        </div>
                                    </li>
                                }
                            }) }
                        </ul>
                    }
                </div>

                <div class="club-games-block club-tournaments">
                    <header class="club-games-head">
                        <h3>{format!("Tournaments ({})", events.len())}</h3>
                        if props.can_host {
                            <button type="button" class="lobby-btn primary small club-new-tournament"
                                disabled={at_limit || super::lobby_data::tournaments_blocked().is_some()} title={super::lobby_data::tournaments_blocked()}
                                onclick={open_dialog(Dialog::Tournament)}>{"New club tournament"}</button>
                        }
                    </header>
                    if events.is_empty() {
                        <p class="club-games-empty">
                            { if props.can_host { "No club tournament yet. Create one for the members." }
                              else { "No club tournament yet. A manager or the owner can create one." } }
                        </p>
                    } else {
                        <ul class="club-game-list">
                            { for events.iter().map(|event| {
                                let status_class = match event.status {
                                    TournamentStatus::Registering => "registering",
                                    TournamentStatus::Running | TournamentStatus::Settling => "running",
                                    TournamentStatus::Completed => "completed",
                                    _ => "cancelled",
                                };
                                let when = match event.status {
                                    TournamentStatus::Registering => ("Start", start_text(event, now)),
                                    TournamentStatus::Running | TournamentStatus::Settling => (
                                        "Progress",
                                        format!("Level {} · {} of {} left", event.level.max(1), event.players_left(), event.entrants.len()),
                                    ),
                                    TournamentStatus::Completed => ("Result", match event.finishes.first().and_then(|finish| finish.username.clone()) {
                                        Some(winner) => format!("Won by {}", winner),
                                        None => "Finished".to_string(),
                                    }),
                                    _ => ("Result", "Cancelled, entries refunded".to_string()),
                                };
                                html! {
                                    <li class={classes!("club-game", "club-tournament", status_class)} key={event.id.clone()}>
                                        <div class="club-game-main">
                                            <span class="club-game-name">{&event.name}</span>
                                            <span class="club-game-line">{format!("{} · {}", event.game_name(), event.betting_name())}</span>
                                            <span class="tournament-badges">
                                                <span class={classes!("tournament-badge", status_class)}>{event.status.label()}</span>
                                                if event.status == TournamentStatus::Registering && event.paused {
                                                    <span class="tournament-badge paused">{"Registration paused"}</span>
                                                }
                                                if event.season_id.is_some() {
                                                    <span class="tournament-badge club league" title="Opened by a league season; its result counts toward the season's standings">{"League game"}</span>
                                                }
                                            </span>
                                        </div>
                                        <dl class="club-game-facts">
                                            <div><dt>{"Buy-in (chips)"}</dt><dd>{format_chips(event.buy_in)}</dd></div>
                                            <div><dt>{"Entrants"}</dt><dd>{format!("{}/{}", event.registered.max(event.entrants.len() as u32), event.max_players)}</dd></div>
                                            <div class="wide"><dt>{when.0}</dt><dd>{when.1}</dd></div>
                                        </dl>
                                        <div class="club-game-actions">
                                            <Link<AppRoute> to={AppRoute::Tournament { id: event.id.clone() }}
                                                classes="lobby-btn secondary small club-open-tournament">
                                                { if event.status == TournamentStatus::Registering { "Open and register" } else { "Open" } }
                                            </Link<AppRoute>>
                                        </div>
                                    </li>
                                }
                            }) }
                        </ul>
                    }
                </div>

                <p class="club-games-foot">
                    {format!("Only active members can see, watch or join these games; they are not in the public lobby or tournament list and have no password. {} of {} open tables and tournaments in use.", open_rooms, CLUB_MAX_OPEN_ROOMS)}
                    if props.can_host && at_limit {
                        {" The club is at its limit: close an empty table or wait for a tournament to finish before opening another."}
                    }
                </p>

                { match &*dialog {
                    Dialog::Table => html! {
                        <CreateRoomModal bankroll={(*bankroll).unwrap_or(i64::MAX)} public_listing={true} club={Some(club.clone())}
                            on_close={close_dialog.clone()} on_created={table_created} />
                    },
                    Dialog::Tournament => html! {
                        <CreateTournamentModal bankroll={*bankroll} club={Some(club.clone())}
                            on_close={close_dialog.clone()} on_created={tournament_created} />
                    },
                    Dialog::None => html! {},
                } }
            </section>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_a_club_table() {
        let table = club_table_from(&json!({"id": "t1", "clubId": "c1", "name": "pt cash", "private": true, "format": "cash",
            "players": 1, "status": "running", "gameType": "omaha", "bettingStructure": "pot_limit", "minBuyIn": 100,
            "maxBuyIn": 400, "bigBlind": 2, "smallBlind": 1, "maxPlayers": 2}))
        .unwrap();
        assert_eq!((table.players, table.max_players, table.running, table.is_full()), (1, 2, true, false));
        assert_eq!(table.game_line(), "Omaha · Pot-limit cash game");
        assert_eq!(club_table_from(&json!({"name": "no id"})), None);
        assert_eq!(club_table_from(&json!({"id": "e1", "format": "tournament"})), None);
    }

    #[test]
    fn ongoing_tournaments_come_first() {
        let events = club_tournaments_from(&[
            json!({"id": "a", "status": "completed"}),
            json!({"id": "b", "status": "registering"}),
            json!({"id": "c", "status": "running"}),
            json!({"status": "running"}),
        ]);
        assert_eq!(events.iter().map(|event| event.id.as_str()).collect::<Vec<_>>(), ["c", "b", "a"]);
    }
}
