use yew::prelude::*;

use super::lobby_data::{
    betting_name, format_chips, format_stakes, game_type_name, time_ago, LobbyTable, StaleTable,
};

#[derive(Properties, PartialEq)]
pub struct RoomCardProps {
    pub table: LobbyTable,
    /// Id of the signed-in player, to recognise their own seat.
    pub my_id: String,
    /// The player's bankroll, to flag tables they cannot buy into.
    pub bankroll: i64,
    /// A leave request for this table is in flight.
    #[prop_or_default]
    pub leaving: bool,
    /// A join or leave here has no definite result yet: what to say. No
    /// buy-in and no leave can be started from the card meanwhile.
    #[prop_or_default]
    pub unresolved: Option<String>,
    pub on_join: Callback<String>,
    pub on_leave: Callback<String>,
    pub on_remove: Callback<String>,
    pub on_copy_link: Callback<String>,
    pub on_player_select: Callback<String>,
    /// Friends can be invited here: a listed public table, and the player
    /// has friends.
    #[prop_or_default]
    pub can_invite: bool,
    #[prop_or_default]
    pub on_invite: Callback<String>,
    /// The player asked to be told when a seat opens here.
    #[prop_or_default]
    pub watching: bool,
    /// When that watch runs out on the server (Unix ms).
    #[prop_or_default]
    pub watch_until: Option<f64>,
    /// A watch request for this table is in flight.
    #[prop_or_default]
    pub watch_busy: bool,
    /// `(table id, turn the watch on)`.
    #[prop_or_default]
    pub on_watch: Callback<(String, bool)>,
    /// The server has waitlists and the player has no open request:
    /// a full table offers its waitlist.
    #[prop_or_default]
    pub can_queue: bool,
    /// The player's own request is for this table.
    #[prop_or_default]
    pub ticket: Option<super::matchmaking::TicketMark>,
    #[prop_or_default]
    pub on_waitlist: Callback<String>,
}

#[function_component(RoomCard)]
pub fn room_card(props: &RoomCardProps) -> Html {
    let table = &props.table;
    let room = &table.room;
    let my_seat = table.seat_of(&props.my_id);
    let seated = my_seat.is_some();
    let full = table.is_full();
    let too_expensive = !seated && room.min_buy_in > props.bankroll;
    // Free seats that are all reserved or held for waiting players.
    let held = table.seats_held();
    let queueable = !seated && table.listed && !room.is_private && (full || held);

    let (status_class, status_text) = if full {
        ("full", "Full")
    } else if held && !seated {
        ("full", "Seat held")
    } else if table.hand_in_progress {
        ("playing", "In play")
    } else if room.current_players == 0 {
        ("empty", "Empty")
    } else {
        ("waiting", "Waiting")
    };

    let emit_id = |callback: &Callback<String>| {
        let callback = callback.clone();
        let id = room.id.clone();
        Callback::from(move |_: MouseEvent| callback.emit(id.clone()))
    };

    // Only tables in the public list can be watched.
    let can_watch = full && !seated && table.listed && !room.is_private;
    let emit_watch = |on: bool| {
        let callback = props.on_watch.clone();
        let id = room.id.clone();
        Callback::from(move |_: MouseEvent| callback.emit((id.clone(), on)))
    };

    let seats_label = format!(
        "{} of {} seats taken",
        room.current_players, room.max_players
    );
    let short_id: String = room.id.chars().take(8).collect();

    html! {
        <article
            class={classes!("room-card", status_class, seated.then_some("seated"))}
            aria-label={format!("Table {}", room.name)}
        >
            <header class="room-card-head">
                <div class="room-card-title">
                    <h4 class="room-name" title={room.name.clone()}>{&room.name}</h4>
                    if room.is_private {
                        <span class="room-private" title="Private table: not in the public list">{"🔒 Private"}</span>
                    }
                </div>
                <span class={classes!("room-status", status_class)}>{status_text}</span>
            </header>

            <p class="room-game">
                {game_type_name(&room.game_type)}
                <span class="room-game-sep" aria-hidden="true">{"·"}</span>
                { match &table.betting {
                    Some(betting) => format!("{} cash game", betting_name(betting)),
                    None => "Cash game".to_string(),
                } }
            </p>

            <dl class="room-facts">
                <div class="room-fact">
                    <dt>{"Blinds"}</dt>
                    <dd class="room-blinds">{format_stakes(room.small_blind, room.big_blind)}</dd>
                </div>
                <div class="room-fact">
                    <dt>{"Buy-in (chips)"}</dt>
                    <dd>{format!("{} – {}", format_chips(room.min_buy_in), format_chips(room.max_buy_in))}</dd>
                </div>
                <div class="room-fact seats">
                    <dt>{"Seats"}</dt>
                    <dd>
                        <span class="room-seat-count">{format!("{}/{}", room.current_players, room.max_players)}</span>
                        if let Some(available) = table.available.filter(|open| *open != i64::from(room.max_players) - i64::from(room.current_players)) {
                            <span class="room-seat-open" title="Free seats that are not reserved or held for a waiting player">
                                {format!("{} open", available.max(0))}
                            </span>
                        }
                        <span class="room-seat-dots" role="img" aria-label={seats_label}>
                            { for (0..room.max_players).map(|index| html! {
                                <span class={classes!("seat-dot", (index < room.current_players).then_some("taken"))}></span>
                            }) }
                        </span>
                    </dd>
                </div>
            </dl>

            <div class="room-players">
                if room.current_players == 0 {
                    <span class="room-players-empty">{"Nobody is seated yet"}</span>
                } else if !table.players_known {
                    <span class="room-players-empty">
                        {format!("{} player{} seated", room.current_players, if room.current_players == 1 { "" } else { "s" })}
                    </span>
                } else {
                    { for table.players.iter().map(|player| {
                        let is_me = player.id == props.my_id;
                        let onclick = {
                            let callback = props.on_player_select.clone();
                            let id = player.id.clone();
                            Callback::from(move |_: MouseEvent| callback.emit(id.clone()))
                        };
                        html! {
                            <button
                                type="button"
                                class={classes!("room-player-chip", is_me.then_some("me"))}
                                title={format!("{} · {} chips · seat {}", player.username, format_chips(player.chips), player.seat + 1)}
                                {onclick}
                            >
                                {&player.username}
                                if is_me { <span class="room-player-you">{" (you)"}</span> }
                            </button>
                        }
                    }) }
                }
            </div>

            if let Some(seat) = my_seat {
                <p class="room-note seated-note">
                    {format!("You are in seat {} with {} chips.", seat.seat + 1, format_chips(seat.chips))}
                    if table.waiting > 0 { <span class="room-waiting">{format!(" {} waiting for a seat.", table.waiting)}</span> }
                </p>
            } else if let Some(ticket) = props.ticket.as_ref().filter(|_| !seated) {
                <p class="room-note queued-note">
                    { if ticket.offered {
                        "A seat is held for you here. Accept it in Quick Seat above before the time runs out.".to_string()
                    } else {
                        match ticket.position {
                            Some(position) => format!("You are on the waitlist: position {}. You are offered the seat when it is your turn.", position),
                            None => "You are on the waitlist. You are offered the seat when it is your turn.".to_string(),
                        }
                    } }
                </p>
            } else if held {
                <p class="room-note">
                    {"The free seat is held for a waiting player. "}
                    if table.waiting > 0 { {format!("{} waiting. ", table.waiting)} }
                    {"Join the waitlist to get your turn."}
                </p>
            } else if full {
                <p class="room-note">
                    if table.waiting > 0 { <span class="room-waiting">{format!("{} waiting. ", table.waiting)}</span> }
                    { if props.watching {
                        match props.watch_until {
                            Some(until) => format!(
                                "Every seat is taken. You will get a notification when a seat opens. The watch ends {} and does not hold the seat for you.",
                                crate::components::tournaments::util::local_time(until)
                            ),
                            None => "Every seat is taken. You will get a notification when a seat opens (the watch ends after 24 hours). It does not hold the seat for you.".to_string(),
                        }
                    } else {
                        "Every seat is taken. A seat opens when a player leaves.".to_string()
                    } }
                </p>
            } else if too_expensive {
                <p class="room-note warning">
                    {format!(
                        "Minimum buy-in is {} chips; your bankroll is {}.",
                        format_chips(room.min_buy_in),
                        format_chips(props.bankroll)
                    )}
                </p>
            }

            if let Some(text) = &props.unresolved {
                <p class="room-unresolved" role="status">{text.clone()}</p>
            }
            <div class="room-actions">
                if props.unresolved.is_some() {
                    // Opening the table sends no buy-in: the table page
                    // shows the same unresolved state and settles it.
                    <button type="button" class="lobby-btn secondary join-btn unresolved-open-btn" onclick={emit_id(&props.on_join)}>
                        {"Open the table"}
                    </button>
                } else if seated {
                    <button type="button" class="lobby-btn primary join-btn" onclick={emit_id(&props.on_join)}>
                        {"Return to table"}
                    </button>
                    <button
                        type="button"
                        class="lobby-btn ghost leave-btn"
                        disabled={props.leaving}
                        onclick={emit_id(&props.on_leave)}
                    >
                        { if props.leaving { "Leaving…" } else { "Leave seat" } }
                    </button>
                } else if props.ticket.is_some() {
                    <button type="button" class="lobby-btn primary join-btn" disabled=true>
                        { if props.ticket.as_ref().is_some_and(|ticket| ticket.offered) { "Seat held for you" } else { "On the waitlist" } }
                    </button>
                } else if queueable && props.can_queue {
                    <button type="button" class="lobby-btn primary waitlist-btn"
                        title="Queue for a seat here. No chips are taken until you accept the seat."
                        onclick={emit_id(&props.on_waitlist)}>
                        {"Join the waitlist"}
                    </button>
                    if can_watch {
                        <button type="button" class={classes!("lobby-btn", "ghost", "watch-btn", props.watching.then_some("watching"))}
                            disabled={props.watch_busy} aria-pressed={props.watching.to_string()}
                            title="Only a notification when a seat opens; it does not hold a seat or a place in the queue."
                            onclick={emit_watch(!props.watching)}>
                            { if props.watch_busy { "Working…" } else if props.watching { "Watching · cancel" } else { "Tell me when a seat opens" } }
                        </button>
                    }
                } else if held {
                    <button type="button" class="lobby-btn primary join-btn" disabled=true>{"Seat held"}</button>
                } else if can_watch && props.watching {
                    <button type="button" class="lobby-btn secondary watch-btn watching" disabled={props.watch_busy}
                        aria-pressed="true" onclick={emit_watch(false)}>
                        { if props.watch_busy { "Cancelling…" } else { "Watching · cancel" } }
                    </button>
                } else if can_watch {
                    <button type="button" class="lobby-btn primary watch-btn" disabled={props.watch_busy}
                        aria-pressed="false"
                        title="Get a notification when a seat opens at this table. Lasts up to 24 hours; you can watch 20 tables."
                        onclick={emit_watch(true)}>
                        { if props.watch_busy { "Setting…" } else { "Tell me when a seat opens" } }
                    </button>
                } else if full {
                    <button type="button" class="lobby-btn primary join-btn" disabled=true>
                        {"Table full"}
                    </button>
                } else {
                    <button
                        type="button"
                        class="lobby-btn primary join-btn"
                        disabled={too_expensive}
                        onclick={emit_id(&props.on_join)}
                    >
                        { if too_expensive { "Not enough chips" } else { "Join table" } }
                    </button>
                }
                <button
                    type="button"
                    class="lobby-btn ghost copy-link-btn"
                    title="Copy an invite link other players can open or paste into Join by ID"
                    onclick={emit_id(&props.on_copy_link)}
                >
                    {"Copy invite"}
                </button>
                if props.can_invite && table.listed && !room.is_private {
                    <button
                        type="button"
                        class="lobby-btn ghost invite-friend-btn"
                        title="Send a friend a notification with a link to this table"
                        onclick={emit_id(&props.on_invite)}
                    >
                        {"Invite a friend"}
                    </button>
                }
            </div>

            <footer class="room-meta">
                <span class="room-id" title={format!("Table ID {}", room.id)}>{format!("ID {}…", short_id)}</span>
                if let Some(last_activity) = table.last_activity_ms {
                    <span class="room-activity">{format!("Active {}", time_ago(last_activity))}</span>
                } else if let Some(created) = table.created_ms {
                    <span class="room-activity">{format!("Opened {}", time_ago(created))}</span>
                }
                if table.avg_pot > 0 {
                    <span class="room-activity">{format!("Avg pot {} chips", format_chips(table.avg_pot))}</span>
                }
                if table.hands_per_hour > 0 {
                    <span class="room-activity">{format!("{} hands/h", table.hands_per_hour)}</span>
                }
                if table.remembered && !table.listed && !seated {
                    <button
                        type="button"
                        class="room-remove"
                        title="Remove this table from your list (the table itself is not affected)"
                        aria-label={format!("Remove {} from your list", room.name)}
                        onclick={emit_id(&props.on_remove)}
                    >
                        {"Remove from list"}
                    </button>
                }
            </footer>
        </article>
    }
}

#[derive(Properties, PartialEq)]
pub struct StaleTablesProps {
    pub tables: Vec<StaleTable>,
    pub on_remove: Callback<String>,
    pub on_remove_all: Callback<()>,
}

/// Remembered tables that could not be shown, with a way to drop them.
#[function_component(StaleTables)]
pub fn stale_tables(props: &StaleTablesProps) -> Html {
    if props.tables.is_empty() {
        return html! {};
    }
    let gone_count = props.tables.iter().filter(|table| table.gone).count();
    let on_remove_all = {
        let callback = props.on_remove_all.clone();
        Callback::from(move |_: MouseEvent| callback.emit(()))
    };

    html! {
        <section class="stale-tables" aria-label="Tables that could not be loaded">
            <div class="stale-head">
                <h4>{format!("{} table{} in your list could not be shown", props.tables.len(), if props.tables.len() == 1 { "" } else { "s" })}</h4>
                if gone_count > 0 {
                    <button type="button" class="lobby-btn ghost small" onclick={on_remove_all}>
                        { if gone_count == 1 { "Remove it".to_string() } else { format!("Remove all {} missing", gone_count) } }
                    </button>
                }
            </div>
            <ul class="stale-list">
                { for props.tables.iter().map(|table| {
                    let onclick = {
                        let callback = props.on_remove.clone();
                        let id = table.id.clone();
                        Callback::from(move |_: MouseEvent| callback.emit(id.clone()))
                    };
                    html! {
                        <li class="stale-item">
                            <code class="stale-id">{&table.id}</code>
                            <span class="stale-reason">{&table.reason}</span>
                            <button type="button" class="room-remove" {onclick}
                                aria-label={format!("Remove table {} from your list", table.id)}>
                                {"Remove"}
                            </button>
                        </li>
                    }
                }) }
            </ul>
        </section>
    }
}
