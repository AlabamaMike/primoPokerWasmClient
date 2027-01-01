use gloo_timers::callback::{Interval, Timeout};
use yew::prelude::*;
use yew_router::prelude::*;

use super::controls::{focused_element, input_value};
use super::lobby_data::{ListingQuery, LobbyRequest, 
    self, error_text, format_chips, initial, LobbySnapshot, LobbyTable, QuickJoin, RoomSort,
    SocialAction, SocialOutcome, SocialSnapshot, SocialView, StaleTable, WatchAnswer,
};
use super::{
    CreateRoomModal, InviteFriendsDialog, InviteTable, InviteToTableDialog, PlayerProfile, PlayerProfileModal, PlayerSidebar, PrivateJoinModal, RoomCard,
    RoomFilters, StaleTables,
};
use super::matchmaking::{MatchPanel, TicketMark, WaitlistTarget};
use crate::services::seat_reconcile::{self, LeaveEnd, Pending, Verdict};
use crate::services::{auth_service, matchmaking_service, table_service};
use crate::types::{AppRoute, GameRoom, PokerError, RoomFilter, User};

/// How often the table list is reloaded while the lobby is open.
const REFRESH_INTERVAL_MS: u32 = 10_000;
/// Every this many refreshes, all remembered tables are looked up again.
const FULL_LOAD_EVERY: u32 = 6;
/// How long the search text rests before the server is asked.
const SEARCH_REST_MS: u32 = 450;
/// Friends and requests are reloaded on every this-many-th list refresh.
/// Sent by the app's notification socket when a friend request arrives, is
/// answered or is withdrawn. Friends are no longer polled.
const SOCIAL_EVENT: &str = "primo-notify-social";
/// A silent `friendship_changed` frame, re-dispatched by the app's
/// notification socket with detail `{ref}` (the friendship id).
const FRIENDSHIP_EVENT: &str = "primo-friendship";
/// Shortest gap between the lobby's own profile-and-wallet refreshes. The
/// server allows about five wallet reads a minute per player.
const USER_REFRESH_GAP_MS: f64 = 30_000.0;

/// The bankroll to hold buy-ins against. When the wallet could not be read
/// the amount is unknown, and nothing is ruled out on its account: the server
/// decides when the player sits down.
fn spendable(user: &User) -> i64 {
    if user.wallet_known {
        user.chips
    } else {
        i64::MAX
    }
}

#[derive(Clone, PartialEq)]
enum NoticeKind {
    Info,
    Success,
    Error,
}

#[derive(Clone, PartialEq)]
struct Notice {
    kind: NoticeKind,
    text: String,
    /// The player cannot fix this themselves: offer the support form.
    support: bool,
}

pub struct LobbyPage {
    user: Option<User>,
    /// Everything on screen: `mine` first, then `rows` (see `lobby_data::combine`).
    tables: Vec<LobbyTable>,
    /// The rows of the public listing that are loaded, in the server's order.
    rows: Vec<LobbyTable>,
    /// The filters `rows` were loaded with (`ListingQuery::key`).
    rows_key: String,
    /// The tables this browser remembers, most recently visited first.
    mine: Vec<LobbyTable>,
    /// Public tables that pass the filters on the server.
    total: usize,
    /// Listing rows wanted on screen ("Show more" adds a page).
    window: usize,
    /// "Show more" is being read.
    loading_more: bool,
    /// Text searched for in table names (sent to the server).
    search: String,
    _search_timer: Option<Timeout>,
    stale: Vec<StaleTable>,
    /// The server's public table listing answered on the last load.
    public_listing: bool,
    /// The list has been loaded at least once.
    loaded: bool,
    /// A list request is in flight.
    refreshing: bool,
    /// Why the last list request failed, if it did.
    load_error: Option<String>,
    last_updated: Option<String>,
    /// `None` until the first answer (or failure) from the server.
    server_online: Option<bool>,
    filter: RoomFilter,
    sort: RoomSort,
    show_create_room_modal: bool,
    notice: Option<Notice>,
    join_table_id: String,
    join_error: Option<String>,
    join_checking: bool,
    leaving: Option<String>,
    /// Joins and leaves of this account that have no definite result.
    unresolved: Vec<Pending>,
    /// Tables whose unresolved record is being read right now.
    seat_checks: Vec<String>,
    /// Friends, requests and (old backend) browser-only favourites.
    social: SocialView,
    ticks: u32,
    /// When the lobby last re-read profile and wallet (ms since the epoch).
    last_user_refresh: f64,
    /// Names of players opened from search or the leaderboard.
    named: Vec<(String, String)>,
    /// Bumped to bring the sidebar's friend requests into view.
    show_requests: u32,
    selected_player: Option<String>,
    /// Private table being joined from the lobby, with a known password when
    /// the player has just created it.
    private_join: Option<(GameRoom, String)>,
    /// What had focus before a dialog opened, and whether to give it back.
    dialog_opener: Option<web_sys::HtmlElement>,
    restore_focus: bool,
    _refresh_timer: Option<Interval>,
    /// The invitation dialog that is open, if any.
    inviting: Option<Inviting>,
    /// Seat watches this browser set: table id -> when the watch ends (ms).
    watches: std::collections::HashMap<String, f64>,
    /// Table whose watch request is in flight.
    watch_busy: Option<String>,
    /// Friends-list loads that have not answered yet.
    social_loads: std::cell::Cell<u32>,
    /// Presence changes received while a friends list was loading, by player
    /// id: applied on top of that list, which may have been read earlier.
    presence_in_flight: std::collections::HashMap<String, bool>,
    /// Window listeners for presence and notification-socket events.
    _listeners: Vec<gloo_events::EventListener>,
    _location: Option<LocationHandle>,
    /// The table whose waitlist dialog the matchmaking panel should open;
    /// the counter makes a second press on the same card count.
    waitlist: Option<WaitlistTarget>,
    waitlist_seq: u32,
    /// The player's open matchmaking request, for the cards.
    ticket: Option<TicketMark>,
}

/// Which way round the invitation dialog was opened.
#[derive(Clone, PartialEq)]
enum Inviting {
    /// Friends for this table: `(id, name)`.
    Table(String, String),
    /// A table for this friend: `(id, name)`.
    Friend(String, String),
}

/// The lobby was opened from a friend notification (`/lobby?panel=friends`
/// or `/lobby#friends`): the friends panel should be in view.
fn wants_friends_panel() -> bool {
    web_sys::window()
        .map(|window| window.location())
        .map(|location| {
            location.hash().unwrap_or_default().trim_start_matches('#') == "friends"
                || location.search().unwrap_or_default().contains("panel=friends")
        })
        .unwrap_or(false)
}

pub enum LobbyMsg {
    UserDataLoaded(User),
    UserRefreshed(User),
    SessionExpired,
    /// `manual` is true when the player pressed Refresh.
    RefreshRooms { manual: bool },
    Tick,
    LobbyLoaded(LobbySnapshot),
    LobbyLoadFailed(String),
    UpdateFilter(RoomFilter),
    UpdateSort(RoomSort),
    ResetFilters,
    UpdateSearch(String),
    /// The search text has rested: ask the server.
    SearchNow,
    ShowMore,
    ShowCreateRoomModal,
    HideCreateRoomModal,
    RoomCreated((GameRoom, Option<String>)),
    UpdateJoinTableId(String),
    JoinById,
    JoinByIdChecked(String, Result<Option<LobbyTable>, String>),
    JoinRoom(String),
    QuickJoin,
    LeaveTable(String),
    LeftTable(String, LeaveEnd),
    /// The record of joins and leaves without a definite result changed.
    SeatRecord,
    /// The player asks for one more read of a seat. Sends no buy-in.
    SeatCheck(String),
    SeatChecked(String, Verdict),
    RemoveTable(String),
    RemoveMissingTables,
    CopyInvite(String),
    SelectPlayer(String),
    HidePlayerProfile,
    SocialLoaded(Result<Option<SocialSnapshot>, String>),
    Social(SocialAction),
    SocialDone(SocialAction, Result<lobby_data::SocialOutcome, String>),
    ClosePrivateJoin,
    SelectNamedPlayer((String, String)),
    ShowRequests,
    BlockedLoaded(Option<Vec<lobby_data::BlockedPlayer>>),
    /// Seated from the lobby (private table); carries the table id.
    Joined(String),
    DismissNotice,
    /// A friend came online or went offline (live, from the notification socket).
    Presence(String, bool),
    /// Friends or requests changed, or presence may have been missed.
    SocialChanged,
    InviteToTable(String),
    InviteFriend((String, String)),
    CloseInvite,
    Watch((String, bool)),
    WatchDone(String, bool, Result<WatchAnswer, String>),
    /// `primo-friendship`: a friendship changed; its id when the event says.
    FriendshipChanged(Option<i64>),
    /// The seat watches may have changed unseen (socket reconnected).
    WatchesChanged,
    WatchesLoaded(Result<std::collections::HashMap<String, f64>, String>),
    /// The address changed while the lobby stayed open.
    Arrived,
    /// A card's waitlist button; carries the table id.
    Waitlist(String),
    TicketChanged(Option<TicketMark>),
    /// Matchmaking seated the player: the seat is funded, open the table.
    OpenFunded(String),
    /// Matchmaking moved seats or chips: read the list and the wallet again.
    MatchChanged,
    /// The launch status changed: creating a table may switch on or off.
    StatusChanged,
}

impl Component for LobbyPage {
    type Message = LobbyMsg;
    type Properties = ();

    fn create(ctx: &Context<Self>) -> Self {
        let link = ctx.link().clone();

        // The lobby needs a signed-in user; anything else goes to the login page.
        match auth_service::stored_user() {
            Some(user) if auth_service::is_signed_in() => {
                link.send_message(LobbyMsg::UserDataLoaded(user));
            }
            _ => link.send_message(LobbyMsg::SessionExpired),
        }

        // Dropped (and so cancelled) together with the component.
        let refresh_timer = {
            let link = link.clone();
            Interval::new(REFRESH_INTERVAL_MS, move || link.send_message(LobbyMsg::Tick))
        };

        let listeners = web_sys::window()
            .map(|window| {
                let presence = {
                    let link = link.clone();
                    gloo_events::EventListener::new(&window, lobby_data::PRESENCE_EVENT, move |event| {
                        let read = |key: &str| {
                            js_sys::Reflect::get(event, &"detail".into())
                                .ok()
                                .and_then(|detail| js_sys::Reflect::get(&detail, &key.into()).ok())
                        };
                        if let (Some(id), Some(online)) = (
                            read("playerId").and_then(|value| value.as_string()),
                            read("online").and_then(|value| value.as_bool()),
                        ) {
                            link.send_message(LobbyMsg::Presence(id, online));
                        }
                    })
                };
                let refetch = |name: &'static str| {
                    let link = link.clone();
                    gloo_events::EventListener::new(&window, name, move |_| {
                        link.send_message(LobbyMsg::SocialChanged)
                    })
                };
                let friendship = {
                    let link = link.clone();
                    gloo_events::EventListener::new(&window, FRIENDSHIP_EVENT, move |event| {
                        // detail {ref}: the friendship id, as text or a number.
                        let id = js_sys::Reflect::get(event, &"detail".into())
                            .ok()
                            .and_then(|detail| js_sys::Reflect::get(&detail, &"ref".into()).ok())
                            .and_then(|value| value.as_string().and_then(|text| text.trim().parse::<i64>().ok()).or_else(|| value.as_f64().map(|number| number as i64)));
                        link.send_message(LobbyMsg::FriendshipChanged(id));
                    })
                };
                let watches = {
                    let link = link.clone();
                    gloo_events::EventListener::new(&window, lobby_data::NOTIFY_RECONNECT_EVENT, move |_| {
                        link.send_message(LobbyMsg::WatchesChanged)
                    })
                };
                let seats = {
                    let link = link.clone();
                    gloo_events::EventListener::new(&window, seat_reconcile::CHANGED_EVENT, move |_| link.send_message(LobbyMsg::SeatRecord))
                };
                vec![presence, refetch(lobby_data::NOTIFY_RECONNECT_EVENT), refetch(SOCIAL_EVENT), friendship, watches, seats]
            })
            .unwrap_or_default();
        let listeners: Vec<gloo_events::EventListener> = listeners
            .into_iter()
            .chain(lobby_data::on_launch_status(link.callback(|_| LobbyMsg::StatusChanged)))
            .collect();
        let location = link.add_location_listener(link.callback(|_| LobbyMsg::Arrived));
        if wants_friends_panel() {
            link.send_message(LobbyMsg::ShowRequests);
        }

        Self {
            waitlist: None,
            waitlist_seq: 0,
            ticket: None,
            inviting: None,
            watches: std::collections::HashMap::new(),
            watch_busy: None,
            social_loads: std::cell::Cell::new(0),
            presence_in_flight: std::collections::HashMap::new(),
            _listeners: listeners,
            _location: location,
            user: None,
            tables: Vec::new(),
            rows: Vec::new(),
            rows_key: String::new(),
            mine: Vec::new(),
            total: 0,
            window: lobby_data::LISTING_PAGE_SIZE,
            loading_more: false,
            search: String::new(),
            _search_timer: None,
            stale: Vec::new(),
            public_listing: false,
            loaded: false,
            refreshing: false,
            load_error: None,
            last_updated: None,
            server_online: None,
            filter: lobby_data::saved_filter(),
            sort: lobby_data::saved_sort(),
            show_create_room_modal: false,
            notice: None,
            join_table_id: String::new(),
            join_error: None,
            join_checking: false,
            leaving: None,
            unresolved: {
                // What a reload or another tab left unresolved is settled by
                // reading (a few spaced reads); nothing is sent again.
                let unresolved = seat_reconcile::all_unresolved();
                for pending in &unresolved {
                    let table_id = pending.table_id.clone();
                    let link = ctx.link().clone();
                    wasm_bindgen_futures::spawn_local(async move {
                        let verdict = seat_reconcile::settle(&table_id).await;
                        link.send_message(LobbyMsg::SeatChecked(table_id, verdict));
                    });
                }
                unresolved
            },
            seat_checks: seat_reconcile::all_unresolved().into_iter().map(|pending| pending.table_id).collect(),
            social: SocialView {
                favourites: lobby_data::favourites(),
                ..SocialView::default()
            },
            ticks: 0,
            last_user_refresh: 0.0,
            named: Vec::new(),
            show_requests: 0,
            selected_player: None,
            private_join: None,
            dialog_opener: None,
            restore_focus: false,
            _refresh_timer: Some(refresh_timer),
        }
    }

    fn update(&mut self, ctx: &Context<Self>, msg: Self::Message) -> bool {
        match msg {
            LobbyMsg::UserDataLoaded(user) => {
                self.social.sent = lobby_data::sent_requests(&user.id.to_string());
                lobby_data::drop_browser_watches(&user.id.to_string());
                self.fetch_watches(ctx);
                self.user = Some(user);
                self.fetch_lobby(ctx);
                self.fetch_social(ctx);
                self.fetch_blocked(ctx);
                self.refresh_user(ctx, true);
                true
            }
            LobbyMsg::UserRefreshed(user) => {
                let changed = self.user.as_ref() != Some(&user);
                self.user = Some(user);
                changed
            }
            LobbyMsg::SessionExpired => {
                crate::services::api::clear_session();
                if let Some(navigator) = ctx.link().navigator() {
                    navigator.push(&AppRoute::Login);
                }
                false
            }
            LobbyMsg::RefreshRooms { manual } => {
                if self.refreshing {
                    return false;
                }
                if manual {
                    self.refresh_user(ctx, false);
                    self.fetch_social(ctx);
                }
                self.fetch_lobby(ctx);
                true
            }
            LobbyMsg::Tick => {
                // No point polling from a background tab or behind a dialog
                // the player is typing in.
                if self.user.is_some()
                    && !self.refreshing
                    && !lobby_data::polls_paused()
                    && !self.show_create_room_modal
                    && self.private_join.is_none()
                {
                    self.ticks += 1;
                    // One block of the listing per interval; the remembered
                    // tables are all looked up again once a minute.
                    let full = self.ticks % FULL_LOAD_EVERY == 0;
                    let (offset, limit) = self.refresh_block();
                    self.fetch(ctx, offset, limit, full);
                    return true;
                }
                false
            }
            LobbyMsg::LobbyLoaded(snapshot) => {
                self.refreshing = false;
                self.loaded = true;
                self.load_error = None;
                self.server_online = Some(true);
                if snapshot.query_key != self.query().key() {
                    // The filters changed while this was on its way; the
                    // request made for them answers instead.
                    self.refreshing = false;
                    return true;
                }
                self.loading_more = false;
                self.last_updated = Some(lobby_data::clock_time());
                let held: &[LobbyTable] = if self.rows_key == snapshot.query_key { &self.rows } else { &[] };
                self.rows = lobby_data::merge_rows(held, snapshot.rows, snapshot.offset, snapshot.limit, snapshot.total);
                self.rows_key = snapshot.query_key;
                self.total = snapshot.total;
                self.mine = snapshot.mine;
                self.tables = lobby_data::combine(&self.mine, &self.rows);
                // A watch ends on the server when a seat opens or after 24
                // hours: once a watched table shows a seat, or a watch has run
                // out, the list is read again rather than guessed.
                let now = js_sys::Date::now();
                let ended = self.watches.iter().any(|(table_id, until)| {
                    *until <= now || self.tables.iter().any(|table| &table.room.id == table_id && !table.is_full())
                });
                if ended {
                    self.watches.retain(|_, until| *until > now);
                    self.fetch_watches(ctx);
                }
                if snapshot.full {
                    self.stale = snapshot.stale;
                } else {
                    // Only some remembered tables were asked about.
                    self.stale.retain(|table| {
                        !self.tables.iter().any(|known| known.room.id == table.id)
                            && !snapshot.stale.iter().any(|new| new.id == table.id)
                    });
                    self.stale.extend(snapshot.stale);
                }
                self.public_listing = snapshot.public_listing;
                true
            }
            LobbyMsg::LobbyLoadFailed(error) => {
                self.refreshing = false;
                if self.loading_more {
                    // The page was not added: "Show more" can be pressed again.
                    self.loading_more = false;
                    self.window = self.window.saturating_sub(lobby_data::LISTING_PAGE_SIZE).max(lobby_data::LISTING_PAGE_SIZE);
                }
                self.loaded = true;
                // A 429 is an answer: the server is there, and asked us to wait.
                self.server_online = Some(lobby_data::note_rate_limit(&error));
                self.load_error = Some(error);
                true
            }
            LobbyMsg::UpdateFilter(filter) => {
                lobby_data::save_filter(&filter);
                let asked = self.query().key();
                self.filter = filter;
                // The table size is the one filter applied here; the others
                // are the server's, so the list is read again from the top.
                if self.query().key() != asked {
                    self.restart_listing(ctx);
                }
                true
            }
            LobbyMsg::UpdateSort(sort) => {
                lobby_data::save_sort(sort);
                self.sort = sort;
                self.restart_listing(ctx);
                true
            }
            LobbyMsg::UpdateSearch(text) => {
                self.search = text;
                let link = ctx.link().clone();
                self._search_timer = Some(Timeout::new(SEARCH_REST_MS, move || link.send_message(LobbyMsg::SearchNow)));
                true
            }
            LobbyMsg::SearchNow => {
                self._search_timer = None;
                if self.query().key() != self.rows_key || !self.loaded {
                    self.restart_listing(ctx);
                }
                true
            }
            LobbyMsg::ShowMore => {
                if self.refreshing || self.rows.len() >= self.total {
                    return false;
                }
                let offset = self.rows.len();
                self.window = offset + lobby_data::LISTING_PAGE_SIZE;
                self.loading_more = true;
                self.fetch(ctx, offset, lobby_data::LISTING_PAGE_SIZE, false);
                true
            }
            LobbyMsg::ResetFilters => {
                self.filter = lobby_data::default_filter();
                lobby_data::save_filter(&self.filter);
                self.search.clear();
                self._search_timer = None;
                if self.query().key() != self.rows_key {
                    self.restart_listing(ctx);
                }
                true
            }
            LobbyMsg::ShowCreateRoomModal => {
                self.dialog_opener = focused_element();
                self.show_create_room_modal = true;
                true
            }
            LobbyMsg::HideCreateRoomModal => {
                self.show_create_room_modal = false;
                self.restore_focus = true;
                true
            }
            LobbyMsg::RoomCreated((room, password)) => {
                self.show_create_room_modal = false;
                match password {
                    // The current backend asks for a private table's password
                    // on join, which the table page cannot send: seat the
                    // creator from here.
                    Some(password) if self.public_listing => {
                        self.private_join = Some((room, password));
                        self.fetch_lobby(ctx);
                    }
                    // Otherwise the game page takes it from here.
                    _ => {
                        if let Some(navigator) = ctx.link().navigator() {
                            navigator.push(&AppRoute::Game { room_id: room.id });
                        }
                    }
                }
                true
            }
            LobbyMsg::UpdateJoinTableId(value) => {
                self.join_table_id = value;
                self.join_error = None;
                true
            }
            LobbyMsg::JoinById => {
                if self.join_checking {
                    return false;
                }
                if self.join_table_id.trim().is_empty() {
                    self.join_error = Some("Paste a table ID or an invite link first.".to_string());
                    return true;
                }
                let Some(table_id) = lobby_data::parse_table_reference(&self.join_table_id) else {
                    self.join_error = Some(
                        "That is not a table ID. It looks like 123e4567-e89b-12d3-a456-426614174000, on its own or at the end of an invite link."
                            .to_string(),
                    );
                    return true;
                };
                // Check that the table exists before leaving the lobby.
                self.join_checking = true;
                self.join_error = None;
                let link = ctx.link().clone();
                wasm_bindgen_futures::spawn_local(async move {
                    let result = lobby_data::fetch_table(&table_id).await.map_err(error_text);
                    link.send_message(LobbyMsg::JoinByIdChecked(table_id, result));
                });
                true
            }
            LobbyMsg::JoinByIdChecked(table_id, result) => {
                self.join_checking = false;
                match result {
                    Ok(Some(table)) => {
                        self.join_table_id.clear();
                        // Keep what was learned, so a private table is recognised.
                        if !self.tables.iter().any(|known| known.room.id == table_id) {
                            self.tables.push(table);
                        }
                        ctx.link().send_message(LobbyMsg::JoinRoom(table_id));
                    }
                    Ok(None) if lobby_data::is_club_table(&table_id) => {
                        // A club table the player is a member of: it has no
                        // password and is not kept in this lobby.
                        self.join_table_id.clear();
                        if let Some(navigator) = ctx.link().navigator() {
                            navigator.push(&AppRoute::Game { room_id: table_id });
                        }
                    }
                    Ok(None) => {
                        self.join_error = Some(
                            "There is no table with that ID on this server, or it is a club table and you are not a member of that club. Check the ID with the player who shared it."
                                .to_string(),
                        );
                    }
                    Err(error) => {
                        self.join_error = Some(format!("Could not look the table up: {}", error));
                    }
                }
                true
            }
            LobbyMsg::JoinRoom(room_id) => {
                let my_id = self.user.as_ref().map(|user| user.id.to_string()).unwrap_or_default();
                let table = self.tables.iter().find(|table| table.room.id == room_id);
                // A private table on the current backend needs its password,
                // which only the lobby can send.
                // With a join in doubt the table page shows and settles it;
                // the password dialog would only offer a buy-in.
                let needs_password = self.public_listing
                    && seat_reconcile::unresolved(&room_id).is_none()
                    && table.is_some_and(|table| {
                        table.room.is_private && table.seat_of(&my_id).is_none() && !table.is_full()
                    });
                if needs_password {
                    self.selected_player = None;
                    self.private_join = table.map(|table| (table.room.clone(), String::new()));
                    return true;
                }
                // The game page handles buy-in and seating.
                table_service::remember_table(&room_id);
                if let Some(navigator) = ctx.link().navigator() {
                    navigator.push(&AppRoute::Game { room_id });
                }
                false
            }
            LobbyMsg::Joined(room_id) => {
                self.private_join = None;
                if let Some(navigator) = ctx.link().navigator() {
                    navigator.push(&AppRoute::Game { room_id });
                }
                false
            }
            LobbyMsg::ClosePrivateJoin => {
                self.private_join = None;
                true
            }
            LobbyMsg::QuickJoin => {
                let (my_id, bankroll) = self
                    .user
                    .as_ref()
                    .map(|user| (user.id.to_string(), spendable(user)))
                    .unwrap_or_default();
                if !self.loaded {
                    self.notify(NoticeKind::Info, "The table list is still loading. Try again in a moment.");
                    return true;
                }
                let (mut visible, others) = lobby_data::visible_tables(&self.tables, &self.query(), &my_id, js_sys::Date::now());
                visible.extend(others);
                match lobby_data::pick_quick_join(&self.tables, &visible, &my_id, bankroll) {
                    QuickJoin::Table(table_id) => {
                        ctx.link().send_message(LobbyMsg::JoinRoom(table_id));
                        false
                    }
                    QuickJoin::Unavailable(reason) => {
                        self.notify(NoticeKind::Info, &format!("Quick Join found no table. {}", reason));
                        true
                    }
                }
            }
            LobbyMsg::LeaveTable(table_id) => {
                if self.leaving.is_some() {
                    return false;
                }
                self.leaving = Some(table_id.clone());
                let link = ctx.link().clone();
                wasm_bindgen_futures::spawn_local(async move {
                    // Sends the leave once; a lost answer is confirmed by reading.
                    let end = seat_reconcile::leave(&table_id).await;
                    link.send_message(LobbyMsg::LeftTable(table_id, end));
                });
                true
            }
            LobbyMsg::LeftTable(table_id, result) => {
                self.leaving = None;
                let name = self.table_name(&table_id);
                self.unresolved = seat_reconcile::all_unresolved();
                match result {
                    LeaveEnd::Left { returned } => {
                        // Said only once the server's answer or its records confirm it.
                        self.notify(NoticeKind::Success, &match returned {
                            Some(chips) => format!("You left your seat at {}. {} chips are back in your wallet.", name, lobby_data::format_chips(chips)),
                            None => format!("You left your seat at {}. Your chips are back in your wallet.", name),
                        });
                        self.refresh_user(ctx, false);
                    }
                    LeaveEnd::Refused(error) => {
                        let error = error_text(error);
                        self.notify(NoticeKind::Error, &format!("Could not leave {}: {}", name, error));
                        // Chips may be stuck at the table; staff can release them.
                        if !lobby_data::note_rate_limit(&error) {
                            if let Some(notice) = self.notice.as_mut() {
                                notice.support = true;
                            }
                        }
                    }
                    LeaveEnd::StillSeated { stack } => {
                        self.notify(NoticeKind::Error, &format!(
                            "The request to leave {} did not reach the server: you still have your seat there with {} chips. Nothing was sent again. Press Leave seat to try once more.",
                            name, lobby_data::format_chips(stack)));
                    }
                    LeaveEnd::Unresolved { facts, why } => {
                        self.notify(NoticeKind::Error, &format!(
                            "Leaving {} is not confirmed yet, so do not count on the chips being back. {} {} Nothing was sent again.",
                            name, why, facts.text()));
                        if let Some(notice) = self.notice.as_mut() {
                            notice.support = true;
                        }
                    }
                }
                self.fetch_lobby(ctx);
                true
            }
            LobbyMsg::SeatRecord => {
                self.unresolved = seat_reconcile::all_unresolved();
                true
            }
            LobbyMsg::SeatCheck(table_id) => {
                if self.seat_checks.contains(&table_id) {
                    return false;
                }
                self.seat_checks.push(table_id.clone());
                let link = ctx.link().clone();
                wasm_bindgen_futures::spawn_local(async move {
                    // One press: a first read and the few spaced re-reads. Reads only.
                    let verdict = seat_reconcile::settle(&table_id).await;
                    link.send_message(LobbyMsg::SeatChecked(table_id, verdict));
                });
                true
            }
            LobbyMsg::SeatChecked(table_id, verdict) => {
                self.seat_checks.retain(|id| id != &table_id);
                self.unresolved = seat_reconcile::all_unresolved();
                let (settled, text) = lobby_data::verdict_words(&verdict, &self.table_name(&table_id));
                self.notify(if settled { NoticeKind::Success } else { NoticeKind::Error }, &text);
                if settled {
                    self.refresh_user(ctx, false);
                    self.fetch_lobby(ctx);
                } else if let Some(notice) = self.notice.as_mut() {
                    notice.support = true;
                }
                true
            }
            LobbyMsg::RemoveTable(table_id) => {
                table_service::forget_table(&table_id);
                // A table the server lists publicly stays visible either way.
                self.mine.retain(|table| table.room.id != table_id);
                self.tables = lobby_data::combine(&self.mine, &self.rows);
                self.stale.retain(|table| table.id != table_id);
                true
            }
            LobbyMsg::RemoveMissingTables => {
                for table in self.stale.iter().filter(|table| table.gone) {
                    table_service::forget_table(&table.id);
                }
                self.stale.retain(|table| !table.gone);
                true
            }
            LobbyMsg::CopyInvite(table_id) => {
                let link = lobby_data::invite_link(&table_id);
                if lobby_data::copy_to_clipboard(&link) {
                    self.notify(
                        NoticeKind::Success,
                        &format!("Invite link for {} copied. Other players can open it, or paste it into Join by ID.", self.table_name(&table_id)),
                    );
                } else {
                    self.notify(NoticeKind::Info, &format!("Copy this invite link: {}", link));
                }
                true
            }
            LobbyMsg::SelectPlayer(player_id) => {
                if self.selected_player.is_none() {
                    self.dialog_opener = focused_element();
                }
                self.selected_player = Some(player_id);
                true
            }
            LobbyMsg::SelectNamedPlayer((player_id, username)) => {
                self.named.retain(|(id, _)| *id != player_id);
                self.named.push((player_id.clone(), username));
                ctx.link().send_message(LobbyMsg::SelectPlayer(player_id));
                false
            }
            LobbyMsg::ShowRequests => {
                self.show_requests += 1;
                true
            }
            LobbyMsg::BlockedLoaded(blocked) => {
                self.social.blocked = blocked;
                true
            }
            LobbyMsg::HidePlayerProfile => {
                self.selected_player = None;
                self.restore_focus = true;
                true
            }
            LobbyMsg::SocialLoaded(result) => {
                self.social_loads.set(self.social_loads.get().saturating_sub(1));
                match result {
                    Ok(Some(snapshot)) => {
                        let my_id = self.user.as_ref().map(|user| user.id.to_string()).unwrap_or_default();
                        match &snapshot.sent {
                            Some(sent) => {
                                self.social.sent = sent.clone();
                                self.social.sent_from_server = true;
                            }
                            // No listing of sent requests: this browser's own record.
                            None => {
                                self.social.sent = lobby_data::prune_sent_requests(&my_id, &snapshot);
                                self.social.sent_from_server = false;
                            }
                        }
                        self.social.server = Some(true);
                        self.social.friends = snapshot.friends;
                        // Presence that arrived while this list was being
                        // fetched is newer than the list: it stays.
                        let mut changed = false;
                        for friend in self.social.friends.iter_mut() {
                            if let Some(online) = self.presence_in_flight.get(&friend.user_id) {
                                changed |= friend.is_online != *online;
                                friend.is_online = *online;
                            }
                        }
                        if changed {
                            self.social
                                .friends
                                .sort_by_key(|friend| (!friend.is_online, friend.display_name.to_lowercase()));
                        }
                        self.social.incoming = snapshot.incoming;
                    }
                    // No friends API: browser-only favourites stand in.
                    Ok(None) => self.social.server = Some(false),
                    // Keep what is shown; the next refresh tries again (after
                    // the server's Retry-After, when it asked for one).
                    Err(error) => {
                        lobby_data::note_rate_limit(&error);
                    }
                }
                if self.social_loads.get() == 0 {
                    self.presence_in_flight.clear();
                }
                true
            }
            LobbyMsg::Social(action) => {
                if let SocialAction::SetFavourite { user_id, username, on } = &action {
                    self.social.favourites = if *on {
                        lobby_data::add_favourite(user_id, username)
                    } else {
                        lobby_data::remove_favourite(user_id)
                    };
                    return true;
                }
                if self.social.busy.is_some() {
                    return false;
                }
                self.social.busy = Some(action.user_id().to_string());
                let link = ctx.link().clone();
                wasm_bindgen_futures::spawn_local(async move {
                    let result = match &action {
                        SocialAction::SendRequest { user_id, .. } => {
                            lobby_data::send_friend_request(user_id).await
                        }
                        SocialAction::Accept { friendship_id, .. } => {
                            lobby_data::accept_friend_request(*friendship_id).await
                        }
                        SocialAction::Decline { friendship_id, .. } => {
                            lobby_data::reject_friend_request(*friendship_id).await
                        }
                        SocialAction::RemoveFriend { user_id, .. } => {
                            lobby_data::remove_friend(user_id).await
                        }
                        SocialAction::Withdraw { friendship_id, .. } => {
                            lobby_data::withdraw_friend_request(*friendship_id).await
                        }
                        SocialAction::Block { user_id, .. } => lobby_data::block_player(user_id).await,
                        SocialAction::Unblock { user_id, .. } => lobby_data::unblock_player(user_id).await,
                        SocialAction::SetFavourite { .. } => Ok(SocialOutcome::Done),
                    };
                    link.send_message(LobbyMsg::SocialDone(action, result));
                });
                true
            }
            LobbyMsg::SocialDone(action, result) => {
                self.social.busy = None;
                let my_id = self.user.as_ref().map(|user| user.id.to_string()).unwrap_or_default();
                match (&action, result) {
                    (_, Err(error)) => {
                        let what = match &action {
                            SocialAction::SendRequest { username, .. } => format!("send {} a friend request", username),
                            SocialAction::Accept { username, .. } => format!("accept {}'s request", username),
                            SocialAction::Decline { username, .. } => format!("decline {}'s request", username),
                            SocialAction::RemoveFriend { username, .. } => format!("remove {}", username),
                            SocialAction::Withdraw { username, .. } => format!("withdraw your request to {}", username),
                            SocialAction::Block { username, .. } => format!("block {}", username),
                            SocialAction::Unblock { username, .. } => format!("unblock {}", username),
                            SocialAction::SetFavourite { username, .. } => format!("update {}", username),
                        };
                        self.notify(NoticeKind::Error, &format!("Could not {}: {}", what, error));
                    }
                    // The lists were out of date; the reload below shows how things stand.
                    (SocialAction::SendRequest { username, .. }, Ok(SocialOutcome::AlreadyLinked)) => {
                        self.notify(NoticeKind::Info, &format!("You and {} are already friends or already have a request waiting. Your friends list is up to date now.", username));
                    }
                    (SocialAction::RemoveFriend { username, .. }, Ok(SocialOutcome::AlreadyGone)) => {
                        self.notify(NoticeKind::Info, &format!("{} was already out of your friends.", username));
                    }
                    (SocialAction::Accept { username, .. } | SocialAction::Decline { username, .. } | SocialAction::Withdraw { username, .. }, Ok(SocialOutcome::AlreadyGone | SocialOutcome::AlreadyLinked)) => {
                        self.notify(NoticeKind::Info, &format!("The friend request with {} was already answered or withdrawn. Your friends list is up to date now.", username));
                    }
                    (SocialAction::SendRequest { user_id, username }, Ok(_)) => {
                        if !self.social.sent_from_server {
                            self.social.sent = lobby_data::remember_sent_request(&my_id, user_id, username);
                        }
                        self.notify(NoticeKind::Success, &format!("Friend request sent to {}.", username));
                    }
                    (SocialAction::Accept { username, .. }, Ok(_)) => {
                        self.notify(NoticeKind::Success, &format!("You and {} are now friends.", username));
                    }
                    (SocialAction::Decline { username, .. }, Ok(_)) => {
                        self.notify(NoticeKind::Info, &format!("Declined {}'s friend request.", username));
                    }
                    // The request had been accepted before it could be withdrawn.
                    (SocialAction::Withdraw { username, .. }, Ok(SocialOutcome::Removed)) => {
                        self.notify(NoticeKind::Info, &format!("{} had already accepted your request, so they were removed from your friends.", username));
                    }
                    (SocialAction::Withdraw { username, .. }, Ok(_)) => {
                        self.notify(NoticeKind::Info, &format!("Your friend request to {} was withdrawn.", username));
                    }
                    (SocialAction::Block { username, .. }, Ok(_)) => {
                        self.fetch_blocked(ctx);
                        self.notify(NoticeKind::Info, &format!("{} is blocked. They cannot send you friend requests or find you in player search.", username));
                    }
                    (SocialAction::Unblock { username, .. }, Ok(_)) => {
                        self.fetch_blocked(ctx);
                        self.notify(NoticeKind::Info, &format!("{} is no longer blocked.", username));
                    }
                    (SocialAction::RemoveFriend { user_id, username, .. }, Ok(outcome)) => {
                        if !self.social.sent_from_server {
                            self.social.sent = lobby_data::forget_sent_request(&my_id, user_id);
                        }
                        let text = if outcome == SocialOutcome::Withdrawn {
                            format!("Your friend request to {} was withdrawn.", username)
                        } else {
                            format!("{} is no longer in your friends.", username)
                        };
                        self.notify(NoticeKind::Info, &text);
                    }
                    (SocialAction::SetFavourite { .. }, Ok(_)) => {}
                }
                self.fetch_social(ctx);
                true
            }
            LobbyMsg::DismissNotice => {
                self.notice = None;
                true
            }
            LobbyMsg::Presence(player_id, online) => {
                // A friends list still on its way was read before this
                // change (or would agree with it): keep the change for it.
                if self.social_loads.get() > 0 {
                    self.presence_in_flight.insert(player_id.clone(), online);
                }
                match self.social.friends.iter_mut().find(|friend| friend.user_id == player_id) {
                    Some(friend) if friend.is_online != online => {
                        friend.is_online = online;
                        self.social
                            .friends
                            .sort_by_key(|friend| (!friend.is_online, friend.display_name.to_lowercase()));
                        true
                    }
                    _ => false,
                }
            }
            LobbyMsg::SocialChanged => {
                if self.user.is_some() && self.social.server != Some(false) {
                    self.fetch_social(ctx);
                }
                false
            }
            LobbyMsg::FriendshipChanged(friendship_id) => {
                // The server says this friendship changed (accepted, declined,
                // withdrawn or removed, here or on another device): an incoming
                // request it names can no longer be answered, so it goes at
                // once; then the lists are read again.
                let mut changed = false;
                if let Some(id) = friendship_id {
                    let before = self.social.incoming.len();
                    self.social.incoming.retain(|request| request.friendship_id != id);
                    changed = self.social.incoming.len() != before;
                    // A request this player sent stays until the lists come
                    // back: the same event follows the player's own "Add
                    // friend", and dropping it would flash the button back.
                }
                ctx.link().send_message(LobbyMsg::SocialChanged);
                changed
            }
            LobbyMsg::WatchesChanged => {
                if self.user.is_some() {
                    self.fetch_watches(ctx);
                }
                false
            }
            LobbyMsg::WatchesLoaded(result) => {
                // A failed read keeps what is shown; the next refresh asks again.
                match result {
                    Ok(watches) if watches != self.watches => {
                        self.watches = watches;
                        true
                    }
                    _ => false,
                }
            }
            LobbyMsg::Arrived => {
                if wants_friends_panel() {
                    self.fetch_social(ctx);
                    ctx.link().send_message(LobbyMsg::ShowRequests);
                }
                false
            }
            LobbyMsg::InviteToTable(table_id) => {
                self.dialog_opener = focused_element();
                self.inviting = Some(Inviting::Table(table_id.clone(), self.table_name(&table_id)));
                true
            }
            LobbyMsg::InviteFriend((friend_id, name)) => {
                // From the profile dialog: one dialog at a time.
                if self.selected_player.take().is_none() {
                    self.dialog_opener = focused_element();
                }
                self.inviting = Some(Inviting::Friend(friend_id, name));
                true
            }
            LobbyMsg::CloseInvite => {
                self.inviting = None;
                self.restore_focus = true;
                true
            }
            LobbyMsg::Waitlist(table_id) => {
                let Some(table) = self.tables.iter().find(|table| table.room.id == table_id) else { return false };
                let room = &table.room;
                self.waitlist = Some(WaitlistTarget {
                    id: room.id.clone(),
                    name: room.name.clone(),
                    min_buy_in: room.min_buy_in,
                    max_buy_in: room.max_buy_in,
                    rules: format!(
                        "{}{} · blinds {} · {} seats",
                        table.betting.as_deref().map(|betting| format!("{} ", lobby_data::betting_name(betting))).unwrap_or_default(),
                        lobby_data::game_type_name(&room.game_type),
                        lobby_data::format_stakes(room.small_blind, room.big_blind),
                        room.max_players
                    ),
                });
                self.waitlist_seq = self.waitlist_seq.wrapping_add(1);
                true
            }
            LobbyMsg::TicketChanged(ticket) => {
                self.ticket = ticket;
                true
            }
            LobbyMsg::OpenFunded(room_id) => {
                // The seat is already paid for; the table page reads
                // `matchmaking_service::funded_seat` and asks for no buy-in.
                table_service::remember_table(&room_id);
                if let Some(navigator) = ctx.link().navigator() {
                    navigator.push(&AppRoute::Game { room_id });
                }
                false
            }
            LobbyMsg::StatusChanged => true,
            LobbyMsg::MatchChanged => {
                self.fetch_lobby(ctx);
                self.refresh_user(ctx, true);
                false
            }
            LobbyMsg::Watch((table_id, on)) => {
                if self.watch_busy.is_some() {
                    return false;
                }
                self.watch_busy = Some(table_id.clone());
                let link = ctx.link().clone();
                wasm_bindgen_futures::spawn_local(async move {
                    let result = lobby_data::watch_table(&table_id, on).await;
                    link.send_message(LobbyMsg::WatchDone(table_id, on, result));
                });
                true
            }
            LobbyMsg::WatchDone(table_id, on, result) => {
                self.watch_busy = None;
                let name = self.table_name(&table_id);
                match result {
                    Ok(WatchAnswer::Watching) => {
                        // Shown at once; the server's list (with the real
                        // expiry) replaces it a moment later.
                        self.watches.insert(table_id.clone(), js_sys::Date::now() + f64::from(lobby_data::WATCH_HOURS) * 3_600_000.0);
                        self.fetch_watches(ctx);
                        self.notify(
                            NoticeKind::Success,
                            &format!(
                                "You will get a notification when a seat opens at {}. The watch ends after {} hours and does not hold a seat; you can watch up to {} tables.",
                                name, lobby_data::WATCH_HOURS, lobby_data::WATCH_MAX_TABLES
                            ),
                        );
                    }
                    Ok(WatchAnswer::SeatFree) => {
                        self.watches.remove(&table_id);
                        self.notify(
                            NoticeKind::Success,
                            &format!("A seat is free at {} right now, so there is nothing to wait for: join from its card.", name),
                        );
                        self.fetch_lobby(ctx);
                    }
                    Ok(WatchAnswer::NotWatching) => {
                        self.watches.remove(&table_id);
                        self.fetch_watches(ctx);
                        if !on {
                            self.notify(NoticeKind::Info, &format!("You are no longer watching {}.", name));
                        }
                    }
                    Err(error) => {
                        // The list on screen may be what was wrong.
                        self.fetch_watches(ctx);
                        self.notify(
                            NoticeKind::Error,
                            &format!("{}: {}", if on { format!("Could not watch {}", name) } else { format!("Could not stop watching {}", name) }, error),
                        );
                    }
                }
                true
            }
        }
    }

    fn rendered(&mut self, _ctx: &Context<Self>, _first_render: bool) {
        // A dialog just closed: put focus back where the player was.
        if self.restore_focus {
            self.restore_focus = false;
            if let Some(opener) = self.dialog_opener.take() {
                if opener.is_connected() {
                    let _ = opener.focus();
                }
            }
        }
    }

    fn view(&self, ctx: &Context<Self>) -> Html {
        let link = ctx.link();

        let Some(user) = &self.user else {
            return html! {
                <div class="lobby-page lobby-loading" role="status">
                    <div class="lobby-spinner" aria-hidden="true"></div>
                    <p>{"Loading lobby…"}</p>
                </div>
            };
        };
        let my_id = user.id.to_string();

        let query = self.query();
        let (visited, other_tables) = lobby_data::visible_tables(&self.tables, &query, &my_id, js_sys::Date::now());
        let players = lobby_data::players_at_tables(&self.tables);
        let seated_count = self
            .tables
            .iter()
            .filter(|table| table.seat_of(&my_id).is_some())
            .count();

        let on_show_create_modal = link.callback(|_: MouseEvent| LobbyMsg::ShowCreateRoomModal);
        let on_join_by_id = link.callback(|event: SubmitEvent| {
            event.prevent_default();
            LobbyMsg::JoinById
        });
        let on_join_id_input =
            link.callback(|event: InputEvent| LobbyMsg::UpdateJoinTableId(input_value(&event)));

        let (status_class, status_text) = match self.server_online {
            Some(true) => ("connected", "Server online"),
            Some(false) => ("disconnected", "Server unreachable"),
            None => ("pending", "Connecting…"),
        };

        // The tables the player is seated at come first, whatever the filters say.
        let my_seats: Vec<LobbyTable> = self
            .tables
            .iter()
            .filter(|table| table.seat_of(&my_id).is_some())
            .cloned()
            .collect();
        let shown = my_seats.len() + visited.len() + other_tables.len();
        let filters_default = self.filter == lobby_data::default_filter() && query.search_text().is_empty();
        let more = self.public_listing && self.rows.len() < self.total;
        let size_filter = self.filter.max_players_filter.is_some();
        let render_card = |table: &LobbyTable| {
            html! {
                <RoomCard
                    key={table.room.id.clone()}
                    table={table.clone()}
                    my_id={my_id.clone()}
                    bankroll={spendable(user)}
                    leaving={self.leaving.as_deref() == Some(table.room.id.as_str())}
                    unresolved={self.unresolved.iter().find(|pending| pending.table_id == table.room.id).map(lobby_data::unresolved_words)}
                    on_join={link.callback(LobbyMsg::JoinRoom)}
                    on_leave={link.callback(LobbyMsg::LeaveTable)}
                    on_remove={link.callback(LobbyMsg::RemoveTable)}
                    on_copy_link={link.callback(LobbyMsg::CopyInvite)}
                    on_player_select={link.callback(LobbyMsg::SelectPlayer)}
                    can_invite={!self.social.friends.is_empty()}
                    on_invite={link.callback(LobbyMsg::InviteToTable)}
                    watching={self.watches.contains_key(&table.room.id)}
                    watch_until={self.watches.get(&table.room.id).copied().filter(|until| until.is_finite())}
                    watch_busy={self.watch_busy.as_deref() == Some(table.room.id.as_str())}
                    on_watch={link.callback(LobbyMsg::Watch)}
                    can_queue={matchmaking_service::supported() && self.ticket.is_none()}
                    ticket={self.ticket.clone().filter(|ticket| ticket.table_id.as_deref() == Some(table.room.id.as_str()))}
                    on_waitlist={link.callback(LobbyMsg::Waitlist)}
                />
            }
        };

        html! {
            <div class="lobby-page">
                <header class="lobby-header">
                    <div class="lobby-user">
                        <div class="lobby-avatar" aria-hidden="true">{initial(&user.display_name)}</div>
                        <div class="lobby-user-text">
                            <h2 class="lobby-welcome">{format!("Welcome back, {}", user.display_name)}</h2>
                            <p class="lobby-bankroll">
                                if user.wallet_known {
                                    <span class="lobby-bankroll-value">{format_chips(user.chips)}</span>
                                    {" chips in your bankroll"}
                                } else {
                                    <span title="The server did not let this page read your wallet">{"Bankroll not available"}</span>
                                }
                                if seated_count > 0 {
                                    <span class="lobby-seated-count">
                                        {format!(" · seated at {} table{}", seated_count, if seated_count == 1 { "" } else { "s" })}
                                    </span>
                                }
                            </p>
                            <crate::components::activity::ActivitySummary />
                            <super::level_summary::LevelSummary />
                            if !self.social.incoming.is_empty() {
                                <button type="button" class="lobby-requests-btn"
                                    onclick={link.callback(|_: MouseEvent| LobbyMsg::ShowRequests)}>
                                    <span class="sidebar-badge" aria-hidden="true">{self.social.incoming.len()}</span>
                                    { if self.social.incoming.len() == 1 { "friend request waiting" } else { "friend requests waiting" } }
                                </button>
                            }
                        </div>
                    </div>
                    <div class="lobby-header-actions">
                        <div class="connection-status" role="status">
                            <span class={classes!("status-indicator", status_class)}>
                                <span class="status-dot" aria-hidden="true"></span>
                                {status_text}
                            </span>
                        </div>
                        <Link<AppRoute> to={AppRoute::Tournaments} classes="lobby-btn ghost tournaments-button">
                            {"Tournaments"}
                        </Link<AppRoute>>
                        <Link<AppRoute> to={AppRoute::Clubs} classes="lobby-btn ghost clubs-button">
                            {"Clubs"}
                        </Link<AppRoute>>
                        <Link<AppRoute> to={AppRoute::Community} classes="lobby-btn ghost community-button">
                            {"Community"}
                        </Link<AppRoute>>
                        <Link<AppRoute> to={AppRoute::Profile} classes="lobby-btn ghost profile-button">
                            {"Profile"}
                        </Link<AppRoute>>
                    </div>
                </header>

                if let Some(notice) = &self.notice {
                    <div
                        class={classes!("lobby-notice", match notice.kind {
                            NoticeKind::Info => "info",
                            NoticeKind::Success => "success",
                            NoticeKind::Error => "error",
                        })}
                        role={ if notice.kind == NoticeKind::Error { "alert" } else { "status" } }
                    >
                        <span class="lobby-notice-text">
                            {&notice.text}
                            if notice.support {
                                {" If it keeps failing, "}
                                <Link<AppRoute, lobby_data::SupportQuery>
                                    to={AppRoute::SupportNew}
                                    query={Some(lobby_data::SupportQuery::help())}
                                    classes="lobby-notice-link contact-support">
                                    {"contact support"}
                                </Link<AppRoute, lobby_data::SupportQuery>>
                                {"."}
                            }
                        </span>
                        <button type="button" class="lobby-notice-close" aria-label="Dismiss"
                            onclick={link.callback(|_: MouseEvent| LobbyMsg::DismissNotice)}>{"×"}</button>
                    </div>
                }

                <div class="lobby-layout">
                    <main class="lobby-main">
                        <section class="lobby-actions action-buttons" aria-label="Start playing">
                            <div class="lobby-actions-buttons">
                                <button type="button" class="lobby-btn primary create-room-btn" onclick={on_show_create_modal.clone()}
                                    disabled={lobby_data::new_table_blocked().is_some()} title={lobby_data::new_table_blocked()}>
                                    {"Create table"}
                                </button>
                                if let Some(reason) = lobby_data::new_table_blocked() {
                                    <p class="lobby-hint warning launch-blocked" role="status">{reason}</p>
                                }
                                if !matchmaking_service::supported() {
                                    // A server without matchmaking: the browser picks a table and the table page takes the buy-in.
                                    <button
                                        type="button"
                                        class="lobby-btn secondary quick-join-btn"
                                        title="Sit at the busiest open table your bankroll covers"
                                        onclick={link.callback(|_: MouseEvent| LobbyMsg::QuickJoin)}
                                    >
                                        {"Quick join"}
                                    </button>
                                }
                            </div>
                            <form class="join-by-id" onsubmit={on_join_by_id} novalidate=true>
                                <label class="join-by-id-label" for="join-by-id-input">{"Have an invite?"}</label>
                                <div class="join-by-id-row">
                                    <input
                                        id="join-by-id-input"
                                        type="text"
                                        class={classes!("lobby-input", "join-by-id-input", self.join_error.is_some().then_some("invalid"))}
                                        placeholder="Table ID or invite link"
                                        autocomplete="off"
                                        spellcheck="false"
                                        value={self.join_table_id.clone()}
                                        aria-invalid={self.join_error.is_some().to_string()}
                                        aria-describedby={self.join_error.is_some().then_some("join-by-id-error")}
                                        oninput={on_join_id_input}
                                    />
                                    <button type="submit" class="lobby-btn secondary join-by-id-btn" disabled={self.join_checking}>
                                        { if self.join_checking { "Checking…" } else { "Join by ID" } }
                                    </button>
                                </div>
                                if let Some(error) = &self.join_error {
                                    <p class="lobby-field-error" id="join-by-id-error" role="alert">{error}</p>
                                }
                            </form>
                        </section>

                        { self.view_unresolved(ctx) }

                        <MatchPanel
                            bankroll={spendable(user)}
                            table_name={{
                                let names: std::collections::HashMap<String, String> = self.tables.iter().map(|table| (table.room.id.clone(), table.room.name.clone())).collect();
                                Callback::from(move |id: String| names.get(&id).cloned())
                            }}
                            seated_at={{
                                let my_id = user.id.to_string();
                                let seats: std::collections::HashMap<String, bool> = self.tables.iter().map(|table| (table.room.id.clone(), table.seat_of(&my_id).is_some())).collect();
                                Callback::from(move |id: String| seats.get(&id).copied())
                            }}
                            waitlist={self.waitlist.clone()}
                            waitlist_seq={self.waitlist_seq}
                            on_open_table={link.callback(LobbyMsg::OpenFunded)}
                            on_changed={link.callback(|_| LobbyMsg::MatchChanged)}
                            on_ticket={link.callback(LobbyMsg::TicketChanged)}
                            on_create_table={link.callback(|_| LobbyMsg::ShowCreateRoomModal)}
                            create_blocked={lobby_data::new_table_blocked()}
                        />

                        <section class="rooms-section" aria-label="Tables">
                            <div class="rooms-header">
                                <h3>{format!("{} ({})", if self.public_listing { "Tables" } else { "Your tables" },
                                    if self.public_listing && !size_filter { self.total.max(other_tables.len()) } else { shown })}</h3>
                                <div class="rooms-header-tools">
                                    <span class="rooms-updated" aria-live="off">
                                        { if self.refreshing {
                                            "Updating…".to_string()
                                        } else if let Some(time) = &self.last_updated {
                                            format!("Updated {}", time)
                                        } else {
                                            String::new()
                                        } }
                                    </span>
                                    <button
                                        type="button"
                                        class="lobby-btn ghost small refresh-btn"
                                        disabled={self.refreshing}
                                        onclick={link.callback(|_: MouseEvent| LobbyMsg::RefreshRooms { manual: true })}
                                    >
                                        {"Refresh"}
                                    </button>
                                </div>
                            </div>

                            if self.public_listing || !self.tables.is_empty() {
                                <RoomFilters
                                    current_filter={self.filter.clone()}
                                    sort={self.sort}
                                    search={self.search.clone()}
                                    shown={shown}
                                    total={self.total}
                                    server_filtered={self.public_listing}
                                    on_filter_change={link.callback(LobbyMsg::UpdateFilter)}
                                    on_sort_change={link.callback(LobbyMsg::UpdateSort)}
                                    on_search={link.callback(LobbyMsg::UpdateSearch)}
                                    on_reset_filters={link.callback(|_| LobbyMsg::ResetFilters)}
                                />
                            }

                            if let Some(error) = &self.load_error {
                                <div class="lobby-notice error inline" role="alert">
                                    <span class="lobby-notice-text">
                                        <strong>{"Could not load tables. "}</strong>
                                        {error}
                                        if !self.tables.is_empty() {
                                            {" Showing the last list that loaded."}
                                        }
                                        { if lobby_data::rate_limit_wait_ms(error).is_some() {
                                            " Updates are paused until then.".to_string()
                                        } else {
                                            format!(" Trying again every {} seconds.", REFRESH_INTERVAL_MS / 1000)
                                        } }
                                    </span>
                                    <button type="button" class="lobby-btn ghost small" disabled={self.refreshing}
                                        onclick={link.callback(|_: MouseEvent| LobbyMsg::RefreshRooms { manual: true })}>
                                        {"Retry now"}
                                    </button>
                                </div>
                            }

                            if !self.loaded {
                                <div class="rooms-grid" aria-busy="true" aria-label="Loading tables">
                                    { for (0..3).map(|_| html! { <div class="room-card skeleton" aria-hidden="true"></div> }) }
                                </div>
                            } else if shown == 0 {
                                if self.load_error.is_none() {
                                    <div class="rooms-empty">
                                        if !self.public_listing {
                                            <h4>{"No tables in your list yet"}</h4>
                                            <p>
                                                {"Tables you create or join are kept here. The server has no public table list, so to play with someone, create a table and send them its invite link, or paste the ID they sent you above."}
                                            </p>
                                        } else if filters_default {
                                            <h4>{"Nobody is playing right now"}</h4>
                                            <p>{"This list shows tables with players seated. Include the empty tables to sit down first, or create a table; a table ID or invite link from another player also works above."}</p>
                                        } else {
                                            <h4>{"No tables match your filters"}</h4>
                                            <p>{ if self.filter.show_empty_rooms {
                                                "Change or reset the filters above."
                                            } else {
                                                "Change or reset the filters above, or include the empty tables."
                                            } }</p>
                                        }
                                        <div class="rooms-empty-actions">
                                            if self.public_listing && !self.filter.show_empty_rooms {
                                                <button type="button" class="lobby-btn secondary include-empty-btn"
                                                    onclick={{
                                                        let mut filter = self.filter.clone();
                                                        filter.show_empty_rooms = true;
                                                        link.callback(move |_: MouseEvent| LobbyMsg::UpdateFilter(filter.clone()))
                                                    }}>
                                                    {"Include empty tables"}
                                                </button>
                                            }
                                            if self.public_listing && !filters_default {
                                                <button type="button" class="lobby-btn secondary"
                                                    onclick={link.callback(|_: MouseEvent| LobbyMsg::ResetFilters)}>
                                                    {"Reset filters"}
                                                </button>
                                            }
                                            <button type="button" class="lobby-btn primary" onclick={on_show_create_modal.clone()}
                                                disabled={lobby_data::new_table_blocked().is_some()} title={lobby_data::new_table_blocked()}>
                                                {"Create a table"}
                                            </button>
                                        </div>
                                    </div>
                                }
                            } else {
                                if !my_seats.is_empty() {
                                    <h4 class="rooms-group-title">{format!("Your seats ({})", my_seats.len())}</h4>
                                    <div class="rooms-grid your-seats">
                                        { for my_seats.iter().map(&render_card) }
                                    </div>
                                }
                                if !visited.is_empty() {
                                    <h4 class="rooms-group-title">{format!("Tables you visited ({})", visited.len())}</h4>
                                    <div class="rooms-grid visited-tables">
                                        { for visited.iter().map(&render_card) }
                                    </div>
                                }
                                if self.public_listing && (!my_seats.is_empty() || !visited.is_empty()) {
                                    <h4 class="rooms-group-title">{format!("Other public tables ({})", other_tables.len())}</h4>
                                }
                                if !other_tables.is_empty() {
                                    <div class="rooms-grid public-tables">
                                        { for other_tables.iter().map(&render_card) }
                                    </div>
                                } else if self.public_listing {
                                    <p class="rooms-group-empty">
                                        { if more {
                                            "No other table among the ones loaded so far."
                                        } else if filters_default {
                                            "No other table has players right now."
                                        } else {
                                            "No other public table matches your filters."
                                        } }
                                    </p>
                                }
                            }
                            if self.loaded && self.public_listing && (more || self.rows.len() > lobby_data::LISTING_PAGE_SIZE) {
                                <div class="rooms-more" role="status">
                                    <span class="rooms-more-count">
                                        {format!("{} of {} public tables loaded.", self.rows.len().min(self.total), self.total)}
                                        if size_filter && more {
                                            {" The table size narrows only the tables loaded so far."}
                                        }
                                    </span>
                                    if more {
                                        <button type="button" class="lobby-btn secondary small show-more-btn"
                                            disabled={self.refreshing}
                                            onclick={link.callback(|_: MouseEvent| LobbyMsg::ShowMore)}>
                                            { if self.loading_more { "Loading…" } else { "Show more" } }
                                        </button>
                                    }
                                </div>
                            }

                            <StaleTables
                                tables={self.stale.clone()}
                                on_remove={link.callback(LobbyMsg::RemoveTable)}
                                on_remove_all={link.callback(|_| LobbyMsg::RemoveMissingTables)}
                            />
                        </section>
                    </main>

                    <PlayerSidebar
                        players={players.clone()}
                        social={self.social.clone()}
                        my_id={my_id.clone()}
                        loaded={self.loaded}
                        public_listing={self.public_listing}
                        show_requests={self.show_requests}
                        on_player_select={link.callback(LobbyMsg::SelectPlayer)}
                        on_named_select={link.callback(LobbyMsg::SelectNamedPlayer)}
                        on_action={link.callback(LobbyMsg::Social)}
                        on_invite={link.callback(LobbyMsg::InviteFriend)}
                    />
                </div>

                { match &self.inviting {
                    Some(Inviting::Table(table_id, name)) => html! {
                        <InviteFriendsDialog
                            table_id={table_id.clone()}
                            table_name={name.clone()}
                            friends={Some(self.social.friends.clone())}
                            on_close={link.callback(|_| LobbyMsg::CloseInvite)}
                        />
                    },
                    Some(Inviting::Friend(friend_id, name)) => {
                        // Only listed public tables can be shared; the
                        // player's own seats come first.
                        let mut tables: Vec<InviteTable> = self
                            .tables
                            .iter()
                            .filter(|table| table.listed && !table.room.is_private)
                            .map(|table| InviteTable {
                                id: table.room.id.clone(),
                                name: table.room.name.clone(),
                                detail: format!(
                                    "{} · {}/{} seated",
                                    lobby_data::format_stakes(table.room.small_blind, table.room.big_blind),
                                    table.room.current_players,
                                    table.room.max_players
                                ),
                                seated: table.seat_of(&my_id).is_some(),
                            })
                            .collect();
                        tables.sort_by_key(|table| !table.seated);
                        tables.truncate(40);
                        html! {
                            <InviteToTableDialog
                                friend_id={friend_id.clone()}
                                friend_name={name.clone()}
                                {tables}
                                on_close={link.callback(|_| LobbyMsg::CloseInvite)}
                            />
                        }
                    }
                    None => html! {},
                } }

                if self.show_create_room_modal {
                    <CreateRoomModal
                        bankroll={spendable(user)}
                        public_listing={self.public_listing}
                        on_close={link.callback(|_| LobbyMsg::HideCreateRoomModal)}
                        on_created={link.callback(LobbyMsg::RoomCreated)}
                    />
                }

                if let Some(profile) = self.selected_profile(&players, &my_id) {
                    <PlayerProfileModal
                        player={profile}
                        profiles_available={self.social.server == Some(true)}
                        can_block={self.social.blocked.is_some()}
                        on_close={link.callback(|_| LobbyMsg::HidePlayerProfile)}
                        on_action={link.callback(LobbyMsg::Social)}
                        on_go_to_table={link.callback(LobbyMsg::JoinRoom)}
                        on_invite={link.callback(LobbyMsg::InviteFriend)}
                    />
                }

                if let Some((room, password)) = &self.private_join {
                    <PrivateJoinModal
                        key={room.id.clone()}
                        room={room.clone()}
                        bankroll={spendable(user)}
                        password={password.clone()}
                        on_close={link.callback(|_| LobbyMsg::ClosePrivateJoin)}
                        on_joined={link.callback(LobbyMsg::Joined)}
                    />
                }
            </div>
        }
    }
}

impl LobbyPage {
    /// Joins and leaves without a definite result: what is known, one more
    /// read on request, the table and support. Never a buy-in.
    fn view_unresolved(&self, ctx: &Context<Self>) -> Html {
        if self.unresolved.is_empty() {
            return html! {};
        }
        let link = ctx.link();
        html! {
            <section class="lobby-panel lobby-unresolved" aria-labelledby="lobby-unresolved-title" role="status">
                <h3 id="lobby-unresolved-title">{"Waiting for confirmation"}</h3>
                <ul class="lobby-unresolved-list">
                    { for self.unresolved.iter().map(|pending| {
                        let checking = self.seat_checks.contains(&pending.table_id);
                        let table_id = pending.table_id.clone();
                        html! {
                            <li class="lobby-unresolved-row" key={pending.table_id.clone()} data-kind={ if pending.kind == seat_reconcile::Kind::Join { "join" } else { "leave" } }>
                                <p>
                                    <strong>{self.table_name(&pending.table_id)}</strong>{": "}
                                    {lobby_data::unresolved_words(pending)}
                                </p>
                                <p class="lobby-unresolved-actions">
                                    <button type="button" class="lobby-btn secondary small seat-check-btn" disabled={checking}
                                        title="Reads your seat and wallet again. It does not buy in."
                                        onclick={link.callback(move |_: MouseEvent| LobbyMsg::SeatCheck(table_id.clone()))}>
                                        { if checking { "Checking…" } else { "Check again" } }
                                    </button>
                                    <Link<AppRoute> to={AppRoute::Game { room_id: pending.table_id.clone() }} classes="lobby-btn ghost small seat-open-table">{"Open the table"}</Link<AppRoute>>
                                    <Link<AppRoute> to={AppRoute::Support} classes="lobby-btn ghost small">{"Contact support"}</Link<AppRoute>>
                                    <span class="lobby-hint">{format!("Request {}", pending.attempt_id)}</span>
                                </p>
                            </li>
                        }
                    }) }
                </ul>
            </section>
        }
    }

    fn notify(&mut self, kind: NoticeKind, text: &str) {
        self.notice = Some(Notice {
            kind,
            text: text.to_string(),
            support: false,
        });
    }

    fn table_name(&self, table_id: &str) -> String {
        self.tables
            .iter()
            .find(|table| table.room.id == table_id)
            .map(|table| table.room.name.clone())
            .unwrap_or_else(|| "the table".to_string())
    }

    /// What the server is asked for: the filters, the search text, the order.
    fn query(&self) -> ListingQuery {
        ListingQuery {
            filter: self.filter.clone(),
            search: self.search.clone(),
            sort: self.sort,
        }
    }

    /// The block of the listing a refresh reads: everything on screen when
    /// that fits one request, else the hundred-row blocks in turn. One read
    /// per interval either way.
    fn refresh_block(&self) -> (usize, usize) {
        let max = lobby_data::LISTING_MAX_LIMIT;
        if self.window <= max {
            return (0, self.window);
        }
        let blocks = self.window.div_ceil(max);
        let offset = (self.ticks as usize % blocks) * max;
        (offset, max.min(self.window - offset))
    }

    /// The filters, search or order changed: back to the first page.
    fn restart_listing(&mut self, ctx: &Context<Self>) {
        self.window = lobby_data::LISTING_PAGE_SIZE;
        self.loading_more = false;
        self.fetch(ctx, 0, lobby_data::LISTING_PAGE_SIZE, false);
    }

    /// Reload the table list from the backend: the top of the listing and
    /// every remembered table.
    fn fetch_lobby(&mut self, ctx: &Context<Self>) {
        let limit = self.window.min(lobby_data::LISTING_MAX_LIMIT);
        self.fetch(ctx, 0, limit, true);
    }

    /// One listing read (rows `offset..offset + limit`) plus the lookups of
    /// remembered tables that are due.
    fn fetch(&mut self, ctx: &Context<Self>, offset: usize, limit: usize, full: bool) {
        self.refreshing = true;
        let request = LobbyRequest {
            query: self.query(),
            offset,
            limit,
            full: full || !self.loaded,
            previous: self.tables.clone(),
            my_id: self.user.as_ref().map(|user| user.id.to_string()).unwrap_or_default(),
        };
        let link = ctx.link().clone();
        wasm_bindgen_futures::spawn_local(async move {
            match lobby_data::load_lobby(request).await {
                Ok(snapshot) => link.send_message(LobbyMsg::LobbyLoaded(snapshot)),
                Err(error) => link.send_message(LobbyMsg::LobbyLoadFailed(error_text(error))),
            }
        });
    }

    /// Confirm the session with the backend and pick up the current bankroll;
    /// an expired session returns to login.
    ///
    /// Each refresh reads the wallet, which the server rate-limits, so unless
    /// `force`d (once, when the lobby opens) refreshes are spaced out.
    fn refresh_user(&mut self, ctx: &Context<Self>, force: bool) {
        let now = js_sys::Date::now();
        if !force && now - self.last_user_refresh < USER_REFRESH_GAP_MS {
            return;
        }
        self.last_user_refresh = now;
        let link = ctx.link().clone();
        wasm_bindgen_futures::spawn_local(async move {
            match auth_service::refresh_stored_user().await {
                Ok(user) => link.send_message(LobbyMsg::UserRefreshed(user)),
                Err(PokerError::AuthenticationError(_)) => link.send_message(LobbyMsg::SessionExpired),
                Err(error) => {
                    lobby_data::note_rate_limit(&error_text(error));
                }
            }
        });
    }

    /// Reload the block list (when the lobby opens and after a block changes).
    fn fetch_blocked(&self, ctx: &Context<Self>) {
        let link = ctx.link().clone();
        wasm_bindgen_futures::spawn_local(async move {
            link.send_message(LobbyMsg::BlockedLoaded(lobby_data::load_blocked().await));
        });
    }

    /// Read the player's seat watches from the server.
    fn fetch_watches(&self, ctx: &Context<Self>) {
        let link = ctx.link().clone();
        wasm_bindgen_futures::spawn_local(async move {
            link.send_message(LobbyMsg::WatchesLoaded(lobby_data::fetch_watches().await));
        });
    }

    /// Reload friends and incoming requests.
    fn fetch_social(&self, ctx: &Context<Self>) {
        self.social_loads.set(self.social_loads.get() + 1);
        let link = ctx.link().clone();
        wasm_bindgen_futures::spawn_local(async move {
            let result = lobby_data::load_social().await.map_err(error_text);
            link.send_message(LobbyMsg::SocialLoaded(result));
        });
    }

    /// What is known about the player whose profile is open.
    fn selected_profile(
        &self,
        players: &[lobby_data::SeenPlayer],
        my_id: &str,
    ) -> Option<PlayerProfile> {
        let id = self.selected_player.as_ref()?;
        let seen = players.iter().find(|player| &player.id == id);
        let social = &self.social;
        let username = seen
            .map(|player| player.username.clone())
            .or_else(|| {
                social
                    .friends
                    .iter()
                    .chain(social.incoming.iter())
                    .find(|friend| &friend.user_id == id)
                    .map(|friend| friend.username.clone())
            })
            .or_else(|| {
                social
                    .sent
                    .iter()
                    .find(|request| &request.user_id == id)
                    .map(|request| request.username.clone())
            })
            .or_else(|| {
                social
                    .favourites
                    .iter()
                    .find(|favourite| &favourite.id == id)
                    .map(|favourite| favourite.username.clone())
            })
            .or_else(|| {
                self.named
                    .iter()
                    .find(|(named_id, _)| named_id == id)
                    .map(|(_, username)| username.clone())
            })
            .or_else(|| {
                // The signed-in player, opened from somewhere they are not seated.
                self.user
                    .as_ref()
                    .filter(|user| user.id.to_string() == *id)
                    .map(|user| user.username.clone())
            })?;
        Some(PlayerProfile {
            id: id.clone(),
            username,
            seats: seen.map(|player| player.seats.clone()).unwrap_or_default(),
            relation: social.relation(id, my_id),
            busy: social.is_busy(id),
        })
    }
}
