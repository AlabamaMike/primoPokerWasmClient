// Player inbox and live notifications (`/api/notifications`).
//
// One socket for the whole app:
//   wss://<host>/api/notifications/socket?browser=1
// opened with the subprotocols ["primo.notifications.v1", <access JWT>]. The
// token travels only in that header: never in the URL and never in a log.
// `browser=1` makes a refusal readable: the socket opens just long enough for
// `{"type":"error","payload":{"code","error","retryAfter"?}}` and a close
// (4001 INVALID_PROTOCOL / AUTH_REQUIRED, 4008 CONNECTION_LIMIT). An
// established socket ends with the same frame and 4003 (TOKEN_EXPIRED:
// refresh and reconnect; SESSION_REVOKED: the session is over). A browser can
// lose that last frame, so a bare 4003 or 1006 is never read as a ban or a
// password reset: the token refresh and one ordinary request decide.
// The link counts as live only once the first snapshot has arrived.
// The server sends `{"type":"notification_sync","items":[..],"unread":n,
// "nextBefore":id|null}` on connect, after every change, and in answer to the
// literal text `sync` (at most 10 a minute per socket; anything else closes
// the socket with 1008). `{"type":"friend_presence","playerId","online"}`
// frames are passed on as window events for the lobby.
// Three silent frames carry no items and never raise a toast, also during
// quiet time; each replaces the badge with its `unread`:
//   {"type":"club_changed","clubId","action","unread","silent":true}
//   {"type":"friendship_changed","ref","unread","silent":true}
//   {"type":"preferences_changed","unread","silent":true}
//   {"type":"matchmaking_changed","kind","unread","silent":true}
//       the player's matchmaking ticket, offer or seat changed. `kind` is
//       `seat_offered`, `offer_expired` or `table_move` when an inbox item
//       was stored with it, `refresh` when not (tables notifications off).
//       It is permission for nothing: the lobby reads its status again.
// And one that is not about the inbox at all:
//   {"type":"service_status","payload":{…public launch status…}}
//       handed to `status_service::note_frame`.
//
// The socket is opened when a player is signed in, kept across pages, and
// closed with every piece of state cleared when the session ends or changes
// account. Other parts of the app only see window events:
//   `primo-presence`          CustomEvent, detail `{playerId, online}`
//   `primo-notify-reconnect`  each time the socket (re)connects
//   `primo-notify-social`     a friend_* item arrived or went away
//   `primo-notify-social`     also on `friendship_changed`
//   `primo-friendship`        CustomEvent, detail `{ref}` (the friendship id)
//   `primo-club`              CustomEvent, detail `{clubId, action}`: the club
//                             or the player's place in it changed
//                             (`club_changed`; `action` is "inbox" when it is
//                             only a club_* item arriving or going away)
//   `primo-preferences`       the notification settings changed elsewhere
//   `primo-matchmaking`       CustomEvent, detail `{kind}`: read
//                             `GET /api/matchmaking` again
//   `primo-status`            (from `status_service`) the launch status changed
//   `primo-inbox`             the inbox, toasts or link state changed
use std::cell::RefCell;

use gloo_events::EventListener;
use gloo_timers::callback::Timeout;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use web_sys::{CloseEvent, Event, MessageEvent, WebSocket};

use crate::config;
use crate::services::api::{self, Auth};
use crate::services::auth_service;
use crate::types::PokerError;

pub const PROTOCOL: &str = "primo.notifications.v1";
/// Friend presence, re-dispatched for every `friend_presence` frame.
pub const PRESENCE_EVENT: &str = "primo-presence";
/// The notification socket connected or reconnected: presence may have been
/// missed, so consumers read `GET /api/friends` again.
pub const RECONNECT_EVENT: &str = "primo-notify-reconnect";
/// A friend request, acceptance or refusal arrived, or one left the list.
pub const SOCIAL_EVENT: &str = "primo-notify-social";
/// Fired on `window` (CustomEvent, detail `{clubId}`) when a `club_*` item
/// arrives or goes away: that club changed and should be read again.
pub const CLUB_EVENT: &str = "primo-club";
/// A friendship changed (`friendship_changed`); detail `{ref}`.
pub const FRIENDSHIP_EVENT: &str = "primo-friendship";
/// The notification settings were changed on another tab or device.
pub const PREFERENCES_EVENT: &str = "primo-preferences";
/// `CustomEvent` on `window`, detail `{kind}`: the player's matchmaking
/// ticket, offer or seat changed (`matchmaking_changed`). `kind` is
/// `seat_offered`, `offer_expired`, `table_move` or `refresh`. Whoever shows
/// matchmaking reads its status again; the event never funds a seat.
pub const MATCHMAKING_EVENT: &str = "primo-matchmaking";
/// Inbox, toasts or connection state changed (for this module's own UI).
pub const INBOX_EVENT: &str = "primo-inbox";

pub const PAGE_SIZE: usize = 20;
/// The server accepts at most this many ids in one read acknowledgement.
pub const READ_BATCH: usize = 50;
pub const BACKOFF_START_MS: f64 = 500.0;
pub const BACKOFF_CAP_MS: f64 = 8_000.0;
/// Wait after a 1008 close or a refused handshake that is not the network.
const SLOW_RETRY_MS: f64 = 60_000.0;
/// Explicit `sync` frames: the server allows 10 a minute per socket.
const SYNC_PER_MINUTE: usize = 6;
const SYNC_MIN_GAP_MS: f64 = 5_000.0;
/// Refresh the access token before connecting when it is this close to expiry.
const TOKEN_MARGIN_MS: f64 = 15_000.0;
const TOAST_MS: u32 = 8_000;
/// Re-read the preferences on returning to the tab when older than this.
const MAX_TOASTS: usize = 3;
/// Quiet time can be set at most this far ahead.
pub const QUIET_MAX_MS: i64 = 30 * 86_400_000;

// ---------------------------------------------------------------------------
// Wire types
// ---------------------------------------------------------------------------

/// One inbox item. Times are UTC epoch milliseconds.
#[derive(Debug, Clone, PartialEq)]
pub struct Notification {
    pub id: i64,
    pub kind: String,
    pub actor_id: Option<String>,
    pub username: Option<String>,
    /// `ref`: friendship, table, tournament or case id, by kind.
    pub reference: Option<String>,
    pub detail: Value,
    pub created_at: f64,
    pub read_at: Option<f64>,
}

impl Notification {
    pub fn is_unread(&self) -> bool {
        self.read_at.is_none()
    }

    fn from_value(value: &Value) -> Option<Self> {
        let text = |key: &str| match value.get(key) {
            Some(Value::String(text)) if !text.is_empty() => Some(text.clone()),
            Some(Value::Number(number)) => Some(number.to_string()),
            _ => None,
        };
        Some(Self {
            id: value.get("id")?.as_i64()?,
            kind: value.get("kind")?.as_str()?.to_string(),
            actor_id: text("actorId"),
            username: text("username"),
            reference: text("ref"),
            detail: value.get("detail").cloned().unwrap_or(Value::Null),
            created_at: value.get("createdAt").and_then(Value::as_f64).unwrap_or(0.0),
            read_at: value.get("readAt").and_then(Value::as_f64),
        })
    }
}

/// The latest page (socket snapshot) or any page read over HTTP.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Snapshot {
    pub items: Vec<Notification>,
    pub unread: u32,
    pub next_before: Option<i64>,
}

impl Snapshot {
    /// Items that cannot be read are skipped rather than failing the page.
    pub fn from_value(value: &Value) -> Option<Self> {
        let items = value.get("items")?.as_array()?;
        // One row per inbox id, whatever the server repeats.
        let mut seen = std::collections::HashSet::new();
        Some(Self {
            items: items.iter().filter_map(Notification::from_value).filter(|item| seen.insert(item.id)).collect(),
            unread: value.get("unread").and_then(Value::as_u64).unwrap_or(0) as u32,
            next_before: value.get("nextBefore").and_then(Value::as_i64),
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Frame {
    Sync(Snapshot),
    Presence { player_id: String, online: bool },
    /// The server's reason for refusing or ending this socket.
    Error { code: String, retry_after: Option<u64> },
    /// Silent: a club, or the player's role or membership in it, changed.
    ClubChanged { club_id: String, action: String, unread: u32 },
    /// Silent: a friend request or friendship went away or changed.
    FriendshipChanged { reference: String, unread: u32 },
    /// Silent: the notification settings changed on another connection.
    PreferencesChanged { unread: u32 },
    /// Silent: the player's matchmaking ticket, offer or seat changed.
    MatchmakingChanged { kind: String, unread: Option<u32> },
    /// The public launch status (the whole frame, for `status_service`).
    ServiceStatus(Value),
    /// Anything else: ignored, so a newer server can add frame types.
    Unknown,
}

pub fn parse_frame(text: &str) -> Frame {
    let Ok(value) = serde_json::from_str::<Value>(text) else {
        return Frame::Unknown;
    };
    let unread = || value.get("unread").and_then(Value::as_u64).map(|unread| unread as u32);
    match value.get("type").and_then(Value::as_str) {
        Some("error") => {
            let payload = value.get("payload").unwrap_or(&Value::Null);
            match payload.get("code").and_then(Value::as_str).map(str::trim).filter(|code| !code.is_empty()) {
                Some(code) => Frame::Error {
                    code: code.to_string(),
                    retry_after: payload
                        .get("retryAfter")
                        .and_then(|seconds| seconds.as_u64().or_else(|| seconds.as_f64().map(|s| s.max(0.0).ceil() as u64))),
                },
                None => Frame::Unknown,
            }
        }
        Some("club_changed") => match (value.get("clubId").and_then(Value::as_str), unread()) {
            (Some(club_id), Some(unread)) if !club_id.is_empty() => Frame::ClubChanged {
                club_id: club_id.to_string(),
                action: value.get("action").and_then(Value::as_str).unwrap_or_default().to_string(),
                unread,
            },
            _ => Frame::Unknown,
        },
        Some("friendship_changed") => match unread() {
            Some(unread) => Frame::FriendshipChanged {
                // The friendship id: a string today, tolerated as a number.
                reference: match value.get("ref") {
                    Some(Value::String(reference)) => reference.clone(),
                    Some(Value::Number(reference)) => reference.to_string(),
                    _ => String::new(),
                },
                unread,
            },
            None => Frame::Unknown,
        },
        Some("preferences_changed") => unread().map_or(Frame::Unknown, |unread| Frame::PreferencesChanged { unread }),
        // The badge is replaced when the frame carries a count; the lobby is
        // told either way.
        Some("matchmaking_changed") => Frame::MatchmakingChanged {
            kind: value.get("kind").and_then(Value::as_str).map(str::trim).filter(|kind| !kind.is_empty()).unwrap_or("refresh").to_string(),
            unread: unread(),
        },
        Some("service_status") if value.get("payload").is_some_and(Value::is_object) => Frame::ServiceStatus(value),
        Some("notification_sync") => Snapshot::from_value(&value).map_or(Frame::Unknown, Frame::Sync),
        Some("friend_presence") => match (
            value.get("playerId").and_then(Value::as_str),
            value.get("online").and_then(Value::as_bool),
        ) {
            (Some(player_id), Some(online)) => Frame::Presence { player_id: player_id.to_string(), online },
            _ => Frame::Unknown,
        },
        _ => Frame::Unknown,
    }
}

// ---------------------------------------------------------------------------
// What an item says and where it leads
// ---------------------------------------------------------------------------

/// Where an item leads. The resource is looked at again on arrival: an item
/// never promises that a seat, table or event is still there.
#[derive(Debug, Clone, PartialEq)]
pub enum Target {
    /// The friends panel of the lobby.
    Friends,
    Table(String),
    Tournament(String),
    Case(String),
    /// Account security on the profile.
    Security,
    /// A private club's page (`ref` of every `club_*` item).
    Club(String),
    /// A league season on its club's page: `/clubs/{club}?season={season}`.
    ClubSeason(String, String),
    /// The player's own level and badges (`progression` items).
    Progress,
    /// The challenges page (`progression` items about challenges and
    /// rewards only).
    Challenges,
    /// The private activity board (`activity_recap` items).
    Activity,
    /// The community page: friend groups, poker nights and club
    /// competitions. Its dashboard is the truth; an item grants nothing.
    Community,
    /// The lobby, where the matchmaking panel shows the ticket: an offered
    /// seat is accepted (and paid for) there, never by opening the table.
    Seating,
    None,
}

/// `club_invite`, `club_request`, `club_joined`, `club_announcement`,
/// `club_game`, `club_seat`, and any club kind added later.
pub fn is_club(kind: &str) -> bool {
    kind.starts_with("club_") && !is_community(kind)
}

/// Community items (friend groups, poker nights, club competitions). Two
/// of them begin with `club_` but are not about a club page.
pub fn is_community(kind: &str) -> bool {
    matches!(kind, "group_invite" | "poker_night" | "poker_night_changed" | "club_challenge" | "club_competition")
}

pub fn is_social(kind: &str) -> bool {
    matches!(kind, "friend_request" | "friend_accepted" | "friend_rejected")
}

/// The tournament a `club_game` item is about: `detail.tournamentId` when
/// the server names one, else `detail.tableId` of a game that has a start
/// time (a tournament's room carries the tournament's id; a cash table has
/// no `startsAt`).
fn club_tournament(detail: &Value) -> Option<String> {
    let text = |key: &str| detail.get(key).and_then(Value::as_str).map(str::trim).filter(|id| !id.is_empty());
    let scheduled = detail.get("startsAt").is_some_and(|starts| !starts.is_null());
    text("tournamentId").or_else(|| text("tableId").filter(|_| scheduled)).map(str::to_string)
}

/// The club's page, opened on a season when the detail names one
/// (`detail.seasonId`).
fn club_or_season(club: Option<String>, detail: &Value) -> Target {
    let season = detail.get("seasonId").and_then(Value::as_str).map(str::trim).filter(|id| !id.is_empty());
    match (club, season) {
        (Some(club), Some(season)) => Target::ClubSeason(club, season.to_string()),
        (Some(club), None) => Target::Club(club),
        (None, _) => Target::None,
    }
}

pub fn target(item: &Notification) -> Target {
    let reference = || item.reference.clone().filter(|reference| !reference.trim().is_empty());
    match item.kind.as_str() {
        kind if is_social(kind) => Target::Friends,
        "table_invite" | "seat_available" => reference().map_or(Target::None, Target::Table),
        // An offer is accepted in the lobby after the amount is confirmed;
        // a lapsed one is requested again there.
        "seat_offered" | "offer_expired" => Target::Seating,
        // A move that went through: the destination table (`ref`), where
        // the seat is already funded. One that did not: the lobby.
        "table_move" => match item.detail.get("state").and_then(Value::as_str) {
            Some("seated") => reference().map_or(Target::Seating, Target::Table),
            _ => Target::Seating,
        },
        "activity_recap" => Target::Activity,
        // Community items carry a group or game id, which is not a club:
        // the community page lists what is really there now.
        kind if is_community(kind) => Target::Community,
        "tournament" | "tournament_result" => reference().map_or(Target::None, Target::Tournament),
        "support" => reference().map_or(Target::None, Target::Case),
        "security" => Target::Security,
        "progression"
            if crate::services::progression_service::Notice::from_detail(&item.detail).only_challenges() =>
        {
            Target::Challenges
        }
        "progression" => Target::Progress,
        // A club tournament (a league game is one): its own page has the
        // registration, the start time and, for a league, the season.
        "club_game" => match club_tournament(&item.detail) {
            Some(tournament) => Target::Tournament(tournament),
            None => club_or_season(reference(), &item.detail),
        },
        // A club table or seat: the club's lobby is read afresh there, and
        // says whether the game is still open.
        kind if is_club(kind) => club_or_season(reference(), &item.detail),
        _ => Target::None,
    }
}

pub fn action_label(target: &Target) -> &'static str {
    match target {
        Target::Friends => "Open friends",
        Target::Table(_) => "Go to the table",
        Target::Tournament(_) => "Open the tournament",
        Target::Case(_) => "Open the case",
        Target::Security => "Review account security",
        Target::Club(_) => "Open the club",
        Target::ClubSeason(..) => "Open the season",
        Target::Progress => "See your progress",
        Target::Challenges => "See your challenges",
        Target::Seating => "Review in the lobby",
        Target::Activity => "See your activity",
        Target::Community => "Open Community",
        Target::None => "",
    }
}

fn ordinal(place: i64) -> String {
    let suffix = match (place % 10, place % 100) {
        (_, 11..=13) => "th",
        (1, _) => "st",
        (2, _) => "nd",
        (3, _) => "rd",
        _ => "th",
    };
    format!("{}{}", place, suffix)
}

fn grouped(amount: i64) -> String {
    let digits = amount.abs().to_string();
    let mut out = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index) % 3 == 0 {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

/// Unix milliseconds as "14:30:05 UTC" (an offer lasts at most a minute, so
/// the date adds nothing).
fn clock_text(value: Option<&Value>) -> Option<String> {
    let millis = value?.as_f64().filter(|millis| *millis > 0.0)? as i64;
    Some(chrono::DateTime::<chrono::Utc>::from_timestamp_millis(millis)?.format("%H:%M:%S UTC").to_string())
}

/// `detail.startsAt` (ISO text or Unix milliseconds) as "5 Mar 2027, 14:30 UTC".
fn starts_text(detail: &Value) -> Option<String> {
    let rfc = match detail.get("startsAt")? {
        Value::String(text) if !text.trim().is_empty() => text.trim().to_string(),
        Value::Number(number) => chrono::DateTime::<chrono::Utc>::from_timestamp_millis(number.as_f64()? as i64)?
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        _ => return None,
    };
    Some(crate::utils::format::timestamp(&rfc))
}

/// The item as one plain sentence, from its kind, username and detail.
pub fn describe(item: &Notification) -> String {
    let who = item.username.as_deref().map(str::trim).filter(|name| !name.is_empty()).unwrap_or("A player");
    let message = || {
        item.detail.get("message").and_then(Value::as_str).map(str::trim).filter(|text| !text.is_empty())
    };
    let named = || item.detail.get("name").and_then(Value::as_str).map(str::trim).filter(|name| !name.is_empty());
    let club = |otherwise: &str| named().map_or_else(|| otherwise.to_string(), |name| format!("the club {}", name));
    match item.kind.as_str() {
        "friend_request" => format!("{} sent you a friend request.", who),
        "friend_accepted" => format!("{} accepted your friend request.", who),
        "friend_rejected" => format!("{} declined your friend request.", who),
        "table_invite" => format!("{} invited you to a table. No seat is held for you.", who),
        "seat_available" => "A seat opened at a table you were watching. It may be taken before you get there.".to_string(),
        // Matchmaking. None of these moves chips by being read or opened.
        "seat_offered" => match clock_text(item.detail.get("expiresAt")) {
            Some(until) => format!(
                "A seat is being held for you until {}. Accepting it in the lobby takes the buy-in from your wallet; nothing is taken before that.",
                until
            ),
            None => "A seat is being held for you for a short time. Accepting it in the lobby takes the buy-in from your wallet; nothing is taken before that."
                .to_string(),
        },
        "offer_expired" => {
            "The seat that was held for you was not accepted in time and has been released. No chips were taken.".to_string()
        }
        "table_move" => match item.detail.get("state").and_then(Value::as_str) {
            Some("seated") => "You were moved to a busier table with your chips, as you allowed. Your seat there is already paid for.".to_string(),
            Some("failed") => {
                "A move to a busier table did not go through after your old seat was cashed out. Those chips are in your wallet and you are not seated."
                    .to_string()
            }
            _ => "A move to another table is being checked. Do not buy in again; look at your seat and wallet in the lobby.".to_string(),
        },
        // The text is built from the four period fields of the snapshot
        // and says which kind of recap it is.
        "activity_recap" => match crate::services::engagement_service::Recap::parse(&item.detail) {
            Some(recap) if recap.automatic => format!("Your weekly recap. {}", recap.sentence()),
            Some(recap) => format!("The recap you saved. {}", recap.sentence()),
            None => "A recap of your recent activity.".to_string(),
        },
        // Community. Hints only: nothing is joined, accepted or paid by
        // reading or opening one, and the item does not say how things
        // stand now.
        "group_invite" => format!("{} invited you to a friend group. You can accept or decline it on the Community page; nothing happens until you do.", who),
        "poker_night" => format!("{} scheduled a poker night in one of your friend groups. No seat is held and no chips are taken until you sit down.", who),
        "poker_night_changed" => format!("{} changed a poker night in one of your friend groups: it was moved or cancelled. Check the Community page for how it stands now.", who),
        "club_challenge" => format!("{} proposed a challenge between clubs, or a proposed challenge was declined or withdrawn. The Community page shows how it stands now.", who),
        "club_competition" => format!("{} set up, confirmed or cancelled a club competition. The Community page shows how it stands now.", who),
        "tournament" => "A tournament you entered starts soon.".to_string(),
        "tournament_result" => {
            let place = item.detail.get("place").and_then(Value::as_i64).filter(|place| *place > 0);
            let prize = item.detail.get("prize").and_then(Value::as_i64).unwrap_or(0);
            match (place, prize > 0) {
                (Some(place), true) => format!(
                    "You finished {} in a tournament and won {} chips.",
                    ordinal(place),
                    grouped(prize)
                ),
                (Some(place), false) => format!("You finished {} in a tournament.", ordinal(place)),
                (None, _) => "A tournament you played has finished.".to_string(),
            }
        }
        "security" => "Your password was reset and every session was signed out. If that was not you, open a support case.".to_string(),
        "support" => "There is an update on one of your support cases.".to_string(),
        // A new level, new badges, or both. Decoration only: no chips.
        "progression" => crate::services::progression_service::Notice::from_detail(&item.detail)
            .text(crate::services::progression_service::badge_name),
        "announcement" => message().map_or_else(|| "Announcement from Primo Poker.".to_string(), |text| format!("Announcement: {}", text)),
        "service" => message().map_or_else(|| "Service notice from Primo Poker.".to_string(), |text| format!("Service notice: {}", text)),
        // For the first four `detail.name` is the club; for a game or a
        // seat it is the table or tournament.
        "club_invite" => format!("{} invited you to {}.", who, club("a club")),
        "club_request" => format!("{} asked to join {}.", who, club("one of your clubs")),
        "club_joined" => format!("You are now a member of {}.", club("a club")),
        "club_announcement" => match message() {
            Some(text) => format!("{} announced in {}: {}", who, club("one of your clubs"), text),
            None => format!("{} sent an announcement in {}.", who, club("one of your clubs")),
        },
        "club_game" => match (starts_text(&item.detail), named()) {
            (Some(when), Some(name)) => format!("A tournament was scheduled in one of your clubs: {}, starting {}.", name, when),
            (Some(when), None) => format!("A tournament was scheduled in one of your clubs, starting {}.", when),
            (None, Some(name)) => format!("A game opened in one of your clubs: {}.", name),
            (None, None) => "A game opened in one of your clubs.".to_string(),
        },
        "club_seat" => format!(
            "A seat opened at {}. It may be taken before you get there.",
            named().map_or_else(|| "a club table".to_string(), |name| format!("the club table {}", name))
        ),
        _ => message().map_or_else(|| "You have a new notification.".to_string(), str::to_string),
    }
}

// ---------------------------------------------------------------------------
// Preferences
// ---------------------------------------------------------------------------

/// The in-app categories. A category this client does not know must never
/// make the settings unreadable (a server release added `progression` and
/// the form stayed disabled): unknown members are ignored when reading, and
/// a missing one counts as on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct InApp {
    #[serde(default = "on")]
    pub social: bool,
    #[serde(default = "on")]
    pub presence: bool,
    #[serde(default = "on")]
    pub tables: bool,
    #[serde(default = "on")]
    pub tournaments: bool,
    #[serde(default = "on")]
    pub support: bool,
    #[serde(default = "on")]
    pub announcements: bool,
    /// Level and badge notices. `None` for a server that never sent the
    /// member: it is then left out when saving, so an older server gets
    /// exactly its six categories, and the form shows no switch for it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progression: Option<bool>,
}

fn on() -> bool {
    true
}

impl Default for InApp {
    fn default() -> Self {
        Self { social: true, presence: true, tables: true, tournaments: true, support: true, announcements: true, progression: None }
    }
}

/// `GET`/`POST /api/notifications/preferences`. The POST replaces the stored
/// settings, so the complete object is always sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Preferences {
    #[serde(default)]
    pub in_app: InApp,
    /// Absolute UTC epoch milliseconds; 0 means quiet time is off.
    #[serde(default)]
    pub quiet_until: i64,
}

impl Preferences {
    pub fn is_quiet(&self, now_ms: f64) -> bool {
        self.quiet_until as f64 > now_ms
    }

    /// Whether items of this kind are wanted. Security alerts always are.
    pub fn allows(&self, kind: &str) -> bool {
        match kind {
            kind if is_social(kind) => self.in_app.social,
            "group_invite" => self.in_app.social,
            "poker_night" | "poker_night_changed" => self.in_app.tables,
            "club_challenge" | "club_competition" => self.in_app.tournaments,
            "club_invite" | "club_request" | "club_joined" => self.in_app.social,
            "club_announcement" => self.in_app.announcements,
            "club_seat" => self.in_app.tables,
            "club_game" => self.in_app.tables || self.in_app.tournaments,
            "table_invite" | "seat_available" | "seat_offered" | "offer_expired" | "table_move" => self.in_app.tables,
            "tournament" | "tournament_result" => self.in_app.tournaments,
            "support" => self.in_app.support,
            "announcement" | "service" => self.in_app.announcements,
            "progression" | "activity_recap" => self.in_app.progression.unwrap_or(true),
            _ => true,
        }
    }

    /// The same settings with quiet time already over stored as off.
    pub fn normalized(mut self, now_ms: f64) -> Self {
        if !self.is_quiet(now_ms) {
            self.quiet_until = 0;
        }
        self
    }
}

/// Quiet-time choices offered on the profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Quiet {
    Off,
    OneHour,
    EightHours,
    /// Until 08:00 tomorrow, local time.
    Tomorrow,
    /// Leave the stored end time as it is.
    Keep,
}

impl Quiet {
    pub fn key(self) -> &'static str {
        match self {
            Quiet::Off => "off",
            Quiet::OneHour => "1h",
            Quiet::EightHours => "8h",
            Quiet::Tomorrow => "tomorrow",
            Quiet::Keep => "keep",
        }
    }

    pub fn from_key(key: &str) -> Quiet {
        match key {
            "1h" => Quiet::OneHour,
            "8h" => Quiet::EightHours,
            "tomorrow" => Quiet::Tomorrow,
            "keep" => Quiet::Keep,
            _ => Quiet::Off,
        }
    }

    /// The `quietUntil` to store. `tomorrow_ms` is 08:00 tomorrow local time.
    pub fn until(self, now_ms: i64, tomorrow_ms: i64, current: i64) -> i64 {
        let wanted = match self {
            Quiet::Off => return 0,
            Quiet::OneHour => now_ms + 3_600_000,
            Quiet::EightHours => now_ms + 8 * 3_600_000,
            Quiet::Tomorrow => tomorrow_ms,
            Quiet::Keep => current,
        };
        if wanted <= now_ms {
            0
        } else {
            // A little inside the limit: the server compares with its own clock.
            wanted.min(now_ms + QUIET_MAX_MS - 60_000)
        }
    }
}

/// 08:00 tomorrow in the browser's time zone, as UTC epoch milliseconds.
pub fn tomorrow_morning_ms() -> i64 {
    let date = js_sys::Date::new_0();
    date.set_date(date.get_date() + 1);
    date.set_hours(8);
    date.set_minutes(0);
    date.set_seconds(0);
    date.set_milliseconds(0);
    date.get_time() as i64
}

// ---------------------------------------------------------------------------
// Inbox state (no browser APIs: unit tested)
// ---------------------------------------------------------------------------

/// What applying a snapshot changed.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Change {
    /// Unread items never seen before in this session, newest first. Empty
    /// for the first snapshot of an account: old items are not announced.
    pub fresh: Vec<Notification>,
    /// A friend_* item arrived or left the latest page.
    pub social: bool,
    /// Clubs (`ref`) whose `club_*` items arrived or went away.
    pub clubs: Vec<String>,
    /// A `progression` item arrived (each id counts once).
    pub progress: bool,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Inbox {
    /// Newest first: the latest page, then any older pages read over HTTP.
    pub items: Vec<Notification>,
    pub unread: u32,
    pub next_before: Option<i64>,
    /// A first page has been received for this account.
    pub loaded: bool,
    /// Highest id ever seen: a repeated snapshot never announces an id twice.
    high_water: i64,
}

impl Inbox {
    /// Replace the latest page with `snapshot`, reconciling by id. Older pages
    /// already read stay below it (their ids are lower than everything in the
    /// snapshot) when the snapshot says there is more to page through.
    pub fn apply_snapshot(&mut self, snapshot: Snapshot) -> Change {
        let first = !self.loaded;
        let floor = snapshot.items.iter().map(|item| item.id).min();
        let fresh: Vec<Notification> = if first {
            Vec::new()
        } else {
            snapshot.items.iter().filter(|item| item.id > self.high_water && item.is_unread()).cloned().collect()
        };
        let arrived = !first && snapshot.items.iter().any(|item| item.id > self.high_water && is_social(&item.kind));
        let progress = !first && snapshot.items.iter().any(|item| item.id > self.high_water && item.kind == "progression");
        // Gone: a friend item of the old list that the new page should hold.
        let covered = |id: i64| snapshot.next_before.is_none() || floor.is_some_and(|floor| id >= floor);
        let left = self.items.iter().any(|old| {
            is_social(&old.kind) && covered(old.id) && !snapshot.items.iter().any(|item| item.id == old.id)
        });

        // Clubs with a new item, or with one that went away (the server
        // withdraws a player's club items when the membership changes).
        let mut clubs: Vec<String> = Vec::new();
        let mut note = |item: &Notification| {
            if let Some(club) = item.reference.as_ref().filter(|club| is_club(&item.kind) && !clubs.contains(club)) {
                clubs.push(club.clone());
            }
        };
        if !first {
            snapshot.items.iter().filter(|item| item.id > self.high_water).for_each(&mut note);
        }
        self.items
            .iter()
            .filter(|old| covered(old.id) && !snapshot.items.iter().any(|item| item.id == old.id))
            .for_each(&mut note);

        let had_older = floor.is_some_and(|floor| self.items.iter().any(|item| item.id < floor));
        let mut older: Vec<Notification> = match (floor, snapshot.next_before) {
            (Some(floor), Some(_)) => self.items.drain(..).filter(|item| item.id < floor).collect(),
            _ => Vec::new(),
        };
        if snapshot.unread == 0 {
            // Everything was acknowledged somewhere else.
            let stamp = snapshot.items.iter().filter_map(|item| item.read_at).fold(0.0, f64::max);
            for item in older.iter_mut().filter(|item| item.read_at.is_none()) {
                item.read_at = Some(stamp);
            }
        }
        if !(had_older && !older.is_empty()) {
            self.next_before = snapshot.next_before;
        }
        self.high_water = snapshot.items.iter().map(|item| item.id).fold(self.high_water, i64::max);
        self.items = snapshot.items;
        self.items.extend(older);
        self.unread = snapshot.unread;
        self.loaded = true;
        Change { fresh, social: arrived || left, clubs, progress }
    }

    /// A silent frame's `unread` replaces the count; nothing else changes.
    pub fn set_unread(&mut self, unread: u32) {
        self.unread = unread;
    }

    /// Forget the friend items of one friendship (`friendship_changed`): the
    /// request they offer to answer is gone. True when something was removed.
    pub fn drop_friendship(&mut self, reference: &str) -> bool {
        let before = self.items.len();
        if !reference.is_empty() {
            self.items.retain(|item| !(is_social(&item.kind) && item.reference.as_deref() == Some(reference)));
        }
        self.items.len() != before
    }

    /// Add a page of older items read with `before`.
    pub fn append_older(&mut self, page: Snapshot) {
        for item in page.items {
            if !self.items.iter().any(|known| known.id == item.id) {
                self.items.push(item);
            }
        }
        self.items.sort_by(|a, b| b.id.cmp(&a.id));
        self.unread = page.unread;
        self.next_before = page.next_before;
    }

    /// Mark items read here, ahead of the snapshot that confirms it.
    pub fn mark_read(&mut self, ids: &[i64], now_ms: f64) {
        for item in self.items.iter_mut().filter(|item| item.read_at.is_none() && ids.contains(&item.id)) {
            item.read_at = Some(now_ms);
            self.unread = self.unread.saturating_sub(1);
        }
    }

    pub fn mark_through(&mut self, through: i64, now_ms: f64) {
        for item in self.items.iter_mut().filter(|item| item.read_at.is_none() && item.id <= through) {
            item.read_at = Some(now_ms);
            self.unread = self.unread.saturating_sub(1);
        }
        if through >= self.high_water {
            self.unread = 0;
        }
    }

    /// The high-water mark for "mark all read".
    pub fn newest_id(&self) -> Option<i64> {
        (self.high_water > 0).then_some(self.high_water)
    }
}

/// Reconnect delay: doubles from 500 ms to an 8 s cap, with the upper half
/// randomised (`random` in 0..1) so tabs do not reconnect in step.
pub fn backoff_ms(attempt: u32, random: f64) -> f64 {
    let base = (BACKOFF_START_MS * 2f64.powi(attempt.min(8) as i32)).min(BACKOFF_CAP_MS);
    base / 2.0 + base / 2.0 * random.clamp(0.0, 1.0)
}

/// Whether one more explicit `sync` fits the client's own budget.
pub fn sync_allowed(sent: &[f64], now_ms: f64) -> bool {
    let recent = sent.iter().filter(|at| now_ms - **at < 60_000.0).count();
    recent < SYNC_PER_MINUTE && sent.last().map_or(true, |last| now_ms - last >= SYNC_MIN_GAP_MS)
}

// ---------------------------------------------------------------------------
// REST
// ---------------------------------------------------------------------------

pub async fn fetch_page(before: Option<i64>) -> Result<Snapshot, PokerError> {
    let path = match before {
        Some(before) => format!("/api/notifications?limit={}&before={}", PAGE_SIZE, before),
        None => format!("/api/notifications?limit={}", PAGE_SIZE),
    };
    let value: Value = api::get(&path, Auth::Bearer).await?;
    Snapshot::from_value(&value)
        .ok_or_else(|| PokerError::GameError("The server sent a notification list this page did not understand.".to_string()))
}

async fn post_read(body: Value) -> Result<(), PokerError> {
    api::post::<Value, Value>("/api/notifications/read", &body, Auth::Bearer).await.map(|_| ())
}

pub async fn fetch_preferences() -> Result<Preferences, PokerError> {
    let value: Value = api::get("/api/notifications/preferences", Auth::Bearer).await?;
    serde_json::from_value(value).map_err(PokerError::SerializationError)
}

/// Replace the stored settings with the complete object. The inbox uses the
/// saved settings at once (quiet time and disabled kinds stop toasts).
pub async fn save_preferences(preferences: Preferences) -> Result<Preferences, PokerError> {
    let epoch = store(|store| store.epoch);
    let value: Value = api::post("/api/notifications/preferences", &preferences, Auth::Bearer).await?;
    let saved: Preferences = serde_json::from_value(value).unwrap_or(preferences);
    if store(|store| store.epoch == epoch && store.account.is_some()) {
        set_preferences(saved);
    }
    Ok(saved)
}

// ---------------------------------------------------------------------------
// The app-wide store and socket
// ---------------------------------------------------------------------------

/// State of the live connection, for the inbox page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Link {
    /// Signed out.
    #[default]
    Off,
    Connecting,
    /// The first snapshot of this connection has arrived.
    Live,
    /// Lost; a reconnect is scheduled.
    Waiting,
    /// The server refused the connection because the account already has
    /// eight (`CONNECTION_LIMIT`), or keeps refusing it without a readable
    /// reason although the session works.
    Limited,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Toast {
    pub key: u32,
    pub text: String,
    pub target: Target,
    /// The item to acknowledge when the toast is followed.
    pub id: Option<i64>,
}

/// What the UI reads.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct View {
    pub inbox: Inbox,
    pub toasts: Vec<Toast>,
    pub link: Link,
    pub preferences: Option<Preferences>,
    /// With `Link::Limited`: the server said `CONNECTION_LIMIT`, and the
    /// seconds it asked to wait before the next try.
    pub limit_retry: Option<u64>,
}

struct Connection {
    socket: WebSocket,
    _on_message: Closure<dyn FnMut(MessageEvent)>,
    _on_close: Closure<dyn FnMut(CloseEvent)>,
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.socket.set_onmessage(None);
        self.socket.set_onclose(None);
        let _ = self.socket.close();
    }
}

#[derive(Default)]
struct Store {
    started: bool,
    /// Id of the signed-in player whose inbox this is.
    account: Option<String>,
    /// Bumped whenever the account changes: late replies are dropped.
    epoch: u32,
    inbox: Inbox,
    preferences: Option<Preferences>,
    toasts: Vec<Toast>,
    next_toast: u32,
    link: Link,
    connection: Option<Connection>,
    /// Connections whose handlers may still be running; dropped later.
    retired: Vec<Connection>,
    /// Bumped per socket: events of an earlier socket are ignored.
    generation: u32,
    /// The first snapshot of the current socket has arrived.
    established: bool,
    /// The error frame the current socket sent before it closed.
    refusal: Option<(String, Option<u64>)>,
    /// `CONNECTION_LIMIT` refusals in a row, and the wait the last one named.
    limit_refusals: u32,
    limit_retry: Option<u64>,
    /// Token renewals after `AUTH_REQUIRED` without a snapshot in between.
    auth_retries: u32,
    attempt: u32,
    /// Handshakes refused in a row while ordinary requests worked.
    refused_handshakes: u32,
    /// 4003 closes in a row without a snapshot in between.
    sign_in_closes: u32,
    last_connect: f64,
    retry: Option<Timeout>,
    refreshing: bool,
    syncs: Vec<f64>,
    /// Fires when quiet time ends.
    quiet_end: Option<Timeout>,
    preferences_read: f64,
}

thread_local! {
    static STORE: RefCell<Store> = RefCell::new(Store::default());
}

/// Never dispatch an event or call back into the app inside `action`.
fn store<R>(action: impl FnOnce(&mut Store) -> R) -> R {
    STORE.with(|store| action(&mut store.borrow_mut()))
}

pub fn view() -> View {
    store(|store| View {
        inbox: store.inbox.clone(),
        toasts: store.toasts.clone(),
        link: store.link,
        preferences: store.preferences,
        limit_retry: store.limit_retry.filter(|_| store.link == Link::Limited),
    })
}

/// The settings as this tab last read them, if it has.
pub fn known_preferences() -> Option<Preferences> {
    store(|store| store.preferences)
}

/// How long the settings form waits before reading again after a failed
/// read, by attempt; `None` when it stops trying by itself. The last wait
/// is longer than the half minute the REST layer leaves an endpoint alone
/// after the browser could not reach it.
pub fn preferences_retry_ms(attempt: u32) -> Option<u32> {
    [2_000, 8_000, 32_000].get(attempt as usize).copied()
}

pub fn unread() -> u32 {
    store(|store| store.inbox.unread)
}

fn signed_in_account() -> Option<String> {
    auth_service::stored_user().filter(|_| auth_service::is_signed_in()).map(|user| user.id.to_string())
}

fn dispatch_presence(player_id: &str, online: bool) {
    dispatch_detail(PRESENCE_EVENT, &[("playerId", player_id.into()), ("online", online.into())]);
}

/// Fire a CustomEvent on the window with these members as its `detail`.
fn dispatch_detail(name: &str, members: &[(&str, wasm_bindgen::JsValue)]) {
    let Some(window) = web_sys::window() else { return };
    let init = js_sys::Object::new();
    let detail = js_sys::Object::new();
    for (key, value) in members {
        let _ = js_sys::Reflect::set(&detail, &(*key).into(), value);
    }
    let _ = js_sys::Reflect::set(&init, &"detail".into(), &detail);
    let event = js_sys::Reflect::get(&window, &"CustomEvent".into())
        .ok()
        .and_then(|constructor| constructor.dyn_into::<js_sys::Function>().ok())
        .and_then(|constructor| {
            js_sys::Reflect::construct(&constructor, &js_sys::Array::of2(&name.into(), &init)).ok()
        })
        .and_then(|event| event.dyn_into::<Event>().ok());
    if let Some(event) = event {
        let _ = window.dispatch_event(&event);
    }
}

/// Start following the session. Called once by the app shell; safe to call
/// again. The listeners live as long as the page.
pub fn start() {
    if store(|store| std::mem::replace(&mut store.started, true)) {
        return;
    }
    let Some(window) = web_sys::window() else { return };
    EventListener::new(&window, api::SESSION_EVENT, |_| reconcile()).forget();
    EventListener::new(&window, "online", |_| resume()).forget();
    EventListener::new(&window, "offline", |_| went_offline()).forget();
    if let Some(document) = window.document() {
        EventListener::new(&document, "visibilitychange", |_| resume()).forget();
    }
    reconcile();
}

/// Match the store to the stored session: clear everything when the player
/// signs out or another account signs in, connect when one is signed in.
fn reconcile() {
    let current = signed_in_account();
    let mut replaced_an_account = false;
    let changed = store(|store| {
        if store.account == current {
            return false;
        }
        replaced_an_account = store.account.is_some();
        let started = store.started;
        let epoch = store.epoch.wrapping_add(1);
        let generation = store.generation.wrapping_add(1);
        // Dropping the old store closes the socket and cancels the timer.
        *store = Store { started, epoch, generation, account: current.clone(), ..Store::default() };
        true
    });
    if !changed {
        return;
    }
    api::notify(INBOX_EVENT);
    // Private progress never outlives the account it belongs to.
    crate::services::progression_service::forget();
    // When the app starts signed in nobody holds another account's
    // progress, and every page reads its own on mount: saying "progress
    // changed" then would only make them read twice.
    if replaced_an_account || current.is_none() {
        api::notify(crate::services::progression_service::PROGRESS_EVENT);
    }
    if current.is_some() {
        connect(true);
        load_preferences();
        // Badge names for the notices; the catalog is public and kept.
        wasm_bindgen_futures::spawn_local(async {
            let _ = crate::services::progression_service::catalog().await;
        });
        // Challenge and reward names, the same way.
        crate::services::challenge_service::ensure_catalog();
    } else {
        // Nothing of the last account stays with the other parts of the app.
        api::notify(PREFERENCES_EVENT);
    }
}

fn load_preferences() {
    let epoch = store(|store| store.epoch);
    wasm_bindgen_futures::spawn_local(async move {
        if let Ok(preferences) = fetch_preferences().await {
            if store(|store| store.epoch == epoch && store.account.is_some()) {
                set_preferences(preferences);
            }
        }
    });
}

fn set_link(link: Link) {
    if store(|store| std::mem::replace(&mut store.link, link) != link) {
        api::notify(INBOX_EVENT);
    }
}

fn schedule(delay_ms: f64) {
    let timer = Timeout::new(delay_ms.max(0.0) as u32, || {
        store(|store| store.retry = None);
        connect(true);
    });
    store(|store| store.retry = Some(timer));
}

fn schedule_backoff() {
    let attempt = store(|store| {
        let attempt = store.attempt;
        store.attempt = attempt.saturating_add(1);
        attempt
    });
    schedule(backoff_ms(attempt, js_sys::Math::random()));
}

/// Open the socket for the signed-in account, unless one is already there.
fn connect(may_refresh: bool) {
    let ready = store(|store| {
        store.retired.clear();
        store.account.is_some() && store.connection.is_none() && !store.refreshing
    });
    if !ready {
        return;
    }
    let Some(token) = api::access_token() else { return };
    let expiring = api::jwt_expiry_ms(&token).is_some_and(|expiry| expiry - js_sys::Date::now() < TOKEN_MARGIN_MS);
    if expiring && may_refresh {
        refresh_then_connect();
        return;
    }

    let url = format!("{}/api/notifications/socket?browser=1", config::ws_base());
    let protocols = js_sys::Array::of2(&JsValue::from_str(PROTOCOL), &JsValue::from_str(&token));
    let Ok(socket) = WebSocket::new_with_str_sequence(&url, &protocols) else {
        set_link(Link::Waiting);
        schedule_backoff();
        return;
    };
    let generation = store(|store| {
        store.generation = store.generation.wrapping_add(1);
        store.generation
    });
    let current = move || store(|store| store.generation == generation);

    // Opening is not being live: a refused connection opens too, for its
    // one error frame. The first snapshot makes the link live.
    let on_message = Closure::<dyn FnMut(MessageEvent)>::new(move |event: MessageEvent| {
        if !current() {
            return;
        }
        let Some(text) = event.data().as_string() else { return };
        match parse_frame(&text) {
            Frame::Sync(snapshot) => {
                let (first, reread) = store(|store| {
                    store.attempt = 0;
                    store.refused_handshakes = 0;
                    store.sign_in_closes = 0;
                    store.limit_refusals = 0;
                    store.limit_retry = None;
                    store.auth_retries = 0;
                    let first = !std::mem::replace(&mut store.established, true);
                    // Settings may have changed while this tab was not
                    // connected: nothing announced it then.
                    // (Not on the first connection of a page: the settings
                    // are being read for it already.)
                    let reread = first
                        && store.preferences_read > 0.0
                        && js_sys::Date::now() - store.preferences_read > 5_000.0;
                    (first, reread)
                });
                apply(snapshot);
                if first {
                    set_link(Link::Live);
                    api::notify(RECONNECT_EVENT);
                    if reread {
                        load_preferences();
                    }
                }
            }
            Frame::Presence { player_id, online } => dispatch_presence(&player_id, online),
            Frame::Error { code, retry_after } => store(|store| store.refusal = Some((code, retry_after))),
            Frame::ClubChanged { club_id, action, unread } => {
                silent(unread);
                dispatch_detail(CLUB_EVENT, &[("clubId", club_id.as_str().into()), ("action", action.as_str().into())]);
            }
            Frame::FriendshipChanged { reference, unread } => {
                store(|store| store.inbox.drop_friendship(&reference));
                silent(unread);
                api::notify(SOCIAL_EVENT);
                dispatch_detail(FRIENDSHIP_EVENT, &[("ref", reference.as_str().into())]);
            }
            Frame::PreferencesChanged { unread } => {
                silent(unread);
                reload_preferences_then_announce();
            }
            Frame::MatchmakingChanged { kind, unread } => {
                if let Some(unread) = unread {
                    silent(unread);
                }
                dispatch_detail(MATCHMAKING_EVENT, &[("kind", kind.as_str().into())]);
            }
            Frame::ServiceStatus(frame) => crate::services::status_service::note_frame(&frame),
            Frame::Unknown => {}
        }
    });
    let on_close = Closure::<dyn FnMut(CloseEvent)>::new(move |event: CloseEvent| {
        if current() {
            closed(event.code());
        }
    });
    socket.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
    socket.set_onclose(Some(on_close.as_ref().unchecked_ref()));
    store(|store| {
        store.established = false;
        store.refusal = None;
        store.last_connect = js_sys::Date::now();
        store.syncs.clear();
        store.connection = Some(Connection { socket, _on_message: on_message, _on_close: on_close });
    });
    if store(|store| store.link != Link::Limited) {
        set_link(Link::Connecting);
    }
}

/// Get a new access token (one exchange, shared with the REST layer), then
/// connect. A refused exchange ends the session, which leads to sign-in.
fn refresh_then_connect() {
    let epoch = store(|store| {
        store.refreshing = true;
        store.epoch
    });
    wasm_bindgen_futures::spawn_local(async move {
        let outcome = api::refresh_tokens().await;
        if !store(|store| {
            store.refreshing = false;
            store.epoch == epoch && store.account.is_some()
        }) {
            return;
        }
        match outcome {
            Ok(()) => connect(false),
            Err(PokerError::AuthenticationError(_)) => {
                // A revoked session was already ended with its own notice.
                api::session_expired();
            }
            Err(_) => {
                set_link(Link::Waiting);
                schedule_backoff();
            }
        }
    });
}

/// A silent frame: the badge takes its `unread`; no toast, no item.
fn silent(unread: u32) {
    store(|store| store.inbox.set_unread(unread));
    api::notify(INBOX_EVENT);
}

/// `preferences_changed`: read the settings again, then tell the page that
/// shows them. Quiet time may have started, ended or moved.
fn reload_preferences_then_announce() {
    let epoch = store(|store| store.epoch);
    wasm_bindgen_futures::spawn_local(async move {
        if let Ok(preferences) = fetch_preferences().await {
            if store(|store| store.epoch == epoch && store.account.is_some()) {
                set_preferences(preferences);
            }
        }
        api::notify(PREFERENCES_EVENT);
    });
}

/// What to do when a socket ends, from the server's error frame when it
/// arrived and from the close code alone when it did not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ending {
    /// Eight connections already: wait as told, then try again.
    Limit,
    /// The access token ran out: renew it and reconnect.
    RenewToken,
    /// The server refused the token at the handshake: renew it once; the
    /// renewal fails for a session that is over, which signs out.
    Reauthenticate,
    /// The server ended the session: clear it and go to sign-in.
    SessionOver,
    /// The server's policy close (too many `sync`): wait a minute.
    SlowRetry,
    /// An established socket was lost: reconnect with backoff.
    Backoff,
    /// Never established and no readable reason: find out with a request.
    Probe,
}

/// `code` is the error frame's code, if one arrived on this socket.
pub fn ending(code: Option<&str>, close: u16, established: bool) -> Ending {
    match (code, close) {
        (Some("CONNECTION_LIMIT"), _) | (None, 4008) => Ending::Limit,
        (Some("TOKEN_EXPIRED"), _) => Ending::RenewToken,
        (Some("SESSION_REVOKED"), _) => Ending::SessionOver,
        (Some("AUTH_REQUIRED"), _) | (None, 4001) => Ending::Reauthenticate,
        // The client sent no protocol or token: nothing a retry soon fixes.
        (Some("INVALID_PROTOCOL"), _) => Ending::SlowRetry,
        // 4003 without its frame does not say whether the token ran out or
        // the session was ended: the renewal tells.
        (_, api::RESTRICTED_CLOSE_CODE) if established => Ending::RenewToken,
        (_, 1008) if established => Ending::SlowRetry,
        _ if established => Ending::Backoff,
        _ => Ending::Probe,
    }
}

/// The current socket closed (or never opened).
fn closed(code: u16) {
    let (established, refusal, sign_in_closes) = store(|store| {
        if let Some(connection) = store.connection.take() {
            // This runs inside one of its handlers: drop it later.
            store.retired.push(connection);
        }
        let established = std::mem::replace(&mut store.established, false);
        if established && code == api::RESTRICTED_CLOSE_CODE {
            store.sign_in_closes += 1;
        }
        (established, store.refusal.take(), store.sign_in_closes)
    });
    if store(|store| store.account.is_none()) {
        return;
    }
    let slow = || schedule(SLOW_RETRY_MS + 5_000.0 * js_sys::Math::random());
    match ending(refusal.as_ref().map(|(code, _)| code.as_str()), code, established) {
        Ending::Limit => {
            let retry = refusal.and_then(|(_, retry)| retry).unwrap_or(10).clamp(1, 600);
            let tries = store(|store| {
                store.limit_refusals += 1;
                store.limit_retry = Some(retry);
                store.limit_refusals
            });
            // Force the page to show the wait even if the link already said so.
            store(|store| store.link = Link::Limited);
            api::notify(INBOX_EVENT);
            if tries <= 3 {
                schedule(retry as f64 * 1_000.0 + 1_000.0 * js_sys::Math::random());
            } else {
                // Still full after a few tries: once a minute is enough.
                schedule((retry as f64 * 1_000.0).max(SLOW_RETRY_MS) + 5_000.0 * js_sys::Math::random());
            }
        }
        Ending::RenewToken => {
            set_link(Link::Waiting);
            if sign_in_closes >= 3 {
                // Renewed tokens keep being closed: do not spin.
                slow();
            } else {
                refresh_then_connect();
            }
        }
        Ending::Reauthenticate => {
            let again = store(|store| {
                store.auth_retries += 1;
                store.auth_retries
            });
            if again >= 2 {
                // A token renewed a moment ago was refused as well.
                api::session_expired();
            } else {
                set_link(Link::Waiting);
                refresh_then_connect();
            }
        }
        Ending::SessionOver => api::session_revoked(),
        Ending::SlowRetry => {
            set_link(Link::Waiting);
            slow();
        }
        Ending::Backoff => {
            set_link(Link::Waiting);
            schedule_backoff();
        }
        Ending::Probe => handshake_refused(),
    }
}

/// The socket did not open, or closed before a snapshot without the error
/// frame `browser=1` normally delivers (a browser can lose it). The cause
/// (network, a session that is over, the connection limit) is worked out
/// with one ordinary request, which also renews the token and fills the
/// inbox. Only refusals while that request works count towards the slow
/// retry: with the network down the usual backoff continues.
fn handshake_refused() {
    if store(|store| store.link == Link::Limited) {
        schedule(SLOW_RETRY_MS + 5_000.0 * js_sys::Math::random());
        return;
    }
    set_link(Link::Waiting);
    let epoch = store(|store| store.epoch);
    wasm_bindgen_futures::spawn_local(async move {
        let page = fetch_page(None).await;
        if !store(|store| store.epoch == epoch && store.account.is_some()) {
            return;
        }
        match page {
            Ok(snapshot) => {
                apply(snapshot);
                let refused = store(|store| {
                    store.refused_handshakes += 1;
                    store.refused_handshakes
                });
                if refused >= 2 {
                    set_link(Link::Limited);
                    schedule(SLOW_RETRY_MS + 5_000.0 * js_sys::Math::random());
                } else {
                    schedule_backoff();
                }
            }
            // The REST layer has ended an invalid session by now.
            Err(PokerError::AuthenticationError(_)) => {}
            Err(_) => {
                store(|store| store.refused_handshakes = 0);
                schedule_backoff();
            }
        }
    });
}

/// The browser went offline: the socket is dead even if it has not noticed.
fn went_offline() {
    let had = store(|store| {
        let had = store.connection.take().is_some();
        store.established = false;
        store.refusal = None;
        store.generation = store.generation.wrapping_add(1);
        had && store.account.is_some()
    });
    if had {
        set_link(Link::Waiting);
        schedule_backoff();
    }
}

/// The tab is visible again or the network is back: ask for a fresh snapshot
/// on a live socket, or reconnect now instead of waiting for the timer.
fn resume() {
    let hidden = web_sys::window().and_then(|window| window.document()).is_some_and(|document| document.hidden());
    if hidden {
        return;
    }
    let now = js_sys::Date::now();
    let reconnect = store(|store| {
        let waiting = store.account.is_some()
            && store.connection.is_none()
            && matches!(store.link, Link::Waiting | Link::Limited)
            && !store.refreshing
            && now - store.last_connect > 1_000.0;
        if waiting {
            store.retry = None;
        }
        waiting
    });
    if reconnect {
        connect(true);
    } else {
        request_sync();
    }
}

fn on_inbox_page() -> bool {
    web_sys::window()
        .and_then(|window| window.location().pathname().ok())
        .is_some_and(|path| path.trim_end_matches('/') == "/notifications")
}

/// Whether a fresh item of this kind pops up as a toast on the page at
/// `path`. At a game table (`/game/...`) the table itself announces a new
/// level or badge, so the toast for a `progression` item would repeat it;
/// the item still reaches the list, the count and the progress event.
///
/// That strip lives in the hand-history panel, which sits beside the table
/// only from `GAME_SIDE_PANEL_MIN_WIDTH` up (`styles/game.css` moves the
/// panels under the table at `max-width: 1279px`). On a narrower screen
/// the panel is below the fold, so there the toast is the only thing the
/// player sees and it is kept. `viewport_width` is the window's inner
/// width in CSS pixels.
pub fn toast_wanted(kind: &str, path: &str, viewport_width: f64) -> bool {
    let at_table = path.starts_with("/game/") && path.len() > "/game/".len();
    !(kind == "progression" && at_table && viewport_width >= GAME_SIDE_PANEL_MIN_WIDTH)
}

/// The narrowest window in which the table shows its panels beside it.
pub const GAME_SIDE_PANEL_MIN_WIDTH: f64 = 1280.0;

fn viewport_width() -> f64 {
    web_sys::window().and_then(|window| window.inner_width().ok()).and_then(|width| width.as_f64()).unwrap_or(0.0)
}

fn current_path() -> String {
    web_sys::window().and_then(|window| window.location().pathname().ok()).unwrap_or_default()
}

/// Take a snapshot into the store, raise toasts for what is new, and tell
/// the rest of the app.
fn apply(snapshot: Snapshot) {
    let now = js_sys::Date::now();
    let showing_list = on_inbox_page();
    let path = current_path();
    let width = viewport_width();
    let (keys, social, clubs, progress) = store(|store| {
        let change = store.inbox.apply_snapshot(snapshot);
        let quiet = store.preferences.is_some_and(|preferences| preferences.is_quiet(now));
        let preferences = store.preferences;
        let wanted: Vec<&Notification> = if quiet || showing_list {
            Vec::new()
        } else {
            change
                .fresh
                .iter()
                .filter(|item| preferences.map_or(true, |preferences| preferences.allows(&item.kind)))
                .filter(|item| toast_wanted(&item.kind, &path, width))
                .collect()
        };
        let mut keys = Vec::new();
        let mut push = |store: &mut Store, text: String, target: Target, id: Option<i64>| {
            store.next_toast = store.next_toast.wrapping_add(1);
            keys.push(store.next_toast);
            store.toasts.push(Toast { key: store.next_toast, text, target, id });
        };
        if wanted.len() > MAX_TOASTS {
            push(store, format!("{} new notifications.", wanted.len()), Target::None, None);
        } else {
            // Oldest first, so the newest ends up last (closest to the eye).
            for item in wanted.into_iter().rev() {
                push(store, describe(item), target(item), Some(item.id));
            }
        }
        let overflow = store.toasts.len().saturating_sub(MAX_TOASTS);
        store.toasts.drain(..overflow);
        (keys, change.social, change.clubs, change.progress)
    });
    for key in keys {
        Timeout::new(TOAST_MS, move || dismiss_toast(key)).forget();
    }
    api::notify(INBOX_EVENT);
    if social {
        api::notify(SOCIAL_EVENT);
    }
    for club in clubs {
        dispatch_detail(CLUB_EVENT, &[("clubId", club.as_str().into()), ("action", "inbox".into())]);
    }
    // A level or badge notice: whoever shows progress reads it again.
    if progress {
        crate::services::progression_service::announce();
    }
}

/// Show a short message of this module's own (what a second look at a
/// table found). It is dismissed like any other toast.
pub fn show_toast(text: &str, target: Target) {
    let key = store(|store| {
        store.next_toast = store.next_toast.wrapping_add(1);
        store.toasts.push(Toast { key: store.next_toast, text: text.to_string(), target, id: None });
        let overflow = store.toasts.len().saturating_sub(MAX_TOASTS);
        store.toasts.drain(..overflow);
        store.next_toast
    });
    Timeout::new(TOAST_MS, move || dismiss_toast(key)).forget();
    api::notify(INBOX_EVENT);
}

/// Remember the settings. When quiet time is running, a timer tells the UI
/// the moment it ends; the server sends the held items itself then
/// (`notification_sync`), so nothing is asked for here.
fn set_preferences(preferences: Preferences) {
    let wait = preferences.quiet_until as f64 - js_sys::Date::now();
    let timer = (wait > 0.0 && wait < 2_000_000_000.0).then(|| {
        Timeout::new(wait as u32 + 1_000, || {
            store(|store| store.quiet_end = None);
            api::notify(INBOX_EVENT);
        })
    });
    store(|store| {
        store.preferences = Some(preferences);
        store.quiet_end = timer;
        store.preferences_read = js_sys::Date::now();
    });
    api::notify(INBOX_EVENT);
}

/// Send the literal `sync` on a live socket, inside the client's own budget.
fn request_sync() {
    let now = js_sys::Date::now();
    let socket = store(|store| match (&store.connection, store.link) {
        (Some(connection), Link::Live) if sync_allowed(&store.syncs, now) => {
            store.syncs.retain(|at| now - *at < 60_000.0);
            store.syncs.push(now);
            Some(connection.socket.clone())
        }
        _ => None,
    });
    if let Some(socket) = socket {
        let _ = socket.send_with_str("sync");
    }
}

pub fn dismiss_toast(key: u32) {
    let removed = store(|store| {
        let before = store.toasts.len();
        store.toasts.retain(|toast| toast.key != key);
        store.toasts.len() != before
    });
    if removed {
        api::notify(INBOX_EVENT);
    }
}

/// Read the first page over HTTP: used by the inbox page while the socket is
/// not live. A live socket already holds the latest page.
pub async fn refresh_over_http() -> Result<(), PokerError> {
    let epoch = store(|store| store.epoch);
    let snapshot = fetch_page(None).await?;
    if store(|store| store.epoch == epoch && store.account.is_some()) {
        apply(snapshot);
    }
    Ok(())
}

/// Read the next older page (`before` = the list's `nextBefore`).
pub async fn load_older() -> Result<(), PokerError> {
    let (epoch, before) = store(|store| (store.epoch, store.inbox.next_before));
    let Some(before) = before else { return Ok(()) };
    let page = fetch_page(Some(before)).await?;
    if store(|store| store.epoch == epoch && store.account.is_some()) {
        store(|store| store.inbox.append_older(page));
        api::notify(INBOX_EVENT);
    }
    Ok(())
}

/// Acknowledge items (`{"ids":[..]}`, at most 50 a call). The list is marked
/// at once; other tabs and devices get a new snapshot from the server.
pub async fn mark_read(ids: Vec<i64>) -> Result<(), PokerError> {
    let ids: Vec<i64> = ids.into_iter().filter(|id| *id > 0).take(READ_BATCH).collect();
    if ids.is_empty() {
        return Ok(());
    }
    let now = js_sys::Date::now();
    store(|store| {
        store.inbox.mark_read(&ids, now);
        store.toasts.retain(|toast| toast.id.map_or(true, |id| !ids.contains(&id)));
    });
    api::notify(INBOX_EVENT);
    post_read(json!({ "ids": ids })).await
}

/// Acknowledge everything up to the newest item this tab has seen
/// (`{"through": id}`), so an item that arrives meanwhile stays unread.
pub async fn mark_all_read() -> Result<(), PokerError> {
    let Some(through) = store(|store| store.inbox.newest_id()) else { return Ok(()) };
    let now = js_sys::Date::now();
    store(|store| {
        store.inbox.mark_through(through, now);
        store.toasts.clear();
    });
    api::notify(INBOX_EVENT);
    post_read(json!({ "through": through })).await
}

#[cfg(test)]
mod recap_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn community_items_point_at_the_community_page_and_promise_nothing() {
        let make = |kind: &str| Notification::from_value(&json!({"id": 6, "kind": kind, "actorId": "p1", "username": "pt_host", "ref": "5b0c9c1e-1111-4222-8333-444455556666", "detail": null, "createdAt": 1, "readAt": null})).expect("item");
        let mut seen = std::collections::HashSet::new();
        for kind in ["group_invite", "poker_night", "poker_night_changed", "club_challenge", "club_competition"] {
            let item = make(kind);
            assert_eq!(target(&item), Target::Community, "{}", kind);
            assert!(!is_club(kind), "{} is not about a club page", kind);
            let text = describe(&item);
            assert!(text.starts_with("pt_host "), "{}", text);
            assert!(!text.contains('$') && !text.contains("5b0c9c1e"), "{}", text);
            assert!(seen.insert(text));
        }
        assert_eq!(action_label(&Target::Community), "Open Community");
        // A moved or cancelled night is not told apart by the item.
        assert!(describe(&make("poker_night_changed")).contains("moved or cancelled"));
        assert!(is_club("club_invite"));
        let all = Preferences::default();
        let mut off = all.clone();
        off.in_app.social = false;
        assert!(!off.allows("group_invite") && off.allows("poker_night") && off.allows("club_challenge"));
        let mut off = all.clone();
        off.in_app.tables = false;
        assert!(!off.allows("poker_night") && !off.allows("poker_night_changed") && off.allows("group_invite"));
        let mut off = all.clone();
        off.in_app.tournaments = false;
        assert!(!off.allows("club_challenge") && !off.allows("club_competition") && off.allows("poker_night"));
    }

    #[test]
    fn an_activity_recap_is_described_from_its_detail() {
        let monday = 1_798_416_000_000_i64;
        let detail = |automatic: bool| json!({"startsAt": monday, "endsAt": monday + 7 * 86_400_000, "activeDays": 2, "hands": 31, "automatic": automatic});
        let make = |detail: Value| Notification::from_value(&json!({"id": 5, "kind": "activity_recap", "actorId": null, "username": null, "ref": null, "detail": detail, "createdAt": 1, "readAt": null})).expect("item");
        let weekly = make(detail(true));
        assert_eq!(describe(&weekly), "Your weekly recap. 28 Dec to 3 Jan (UTC): you played 31 hands on 2 of 7 days.");
        assert_eq!(describe(&make(detail(false))), "The recap you saved. 28 Dec to 3 Jan (UTC): you played 31 hands on 2 of 7 days.");
        assert_eq!(describe(&make(json!({}))), "A recap of your recent activity.");
        assert_eq!(target(&weekly), Target::Activity);
        assert_eq!(action_label(&Target::Activity), "See your activity");
        // Recaps follow the progression category.
        let mut preferences = Preferences::default();
        preferences.in_app.progression = Some(false);
        assert!(!preferences.allows("activity_recap"));
        preferences.in_app.progression = Some(true);
        assert!(preferences.allows("activity_recap"));
    }
}

#[cfg(test)]
mod matchmaking_tests {
    use super::*;

    fn item(kind: &str, reference: Option<&str>, detail: Value) -> Notification {
        let mut value = json!({"id": 9, "kind": kind, "createdAt": "2026-12-30T10:00:00.000Z", "readAt": null, "detail": detail});
        if let Some(reference) = reference {
            value["ref"] = json!(reference);
        }
        Notification::from_value(&value).expect("an item")
    }

    #[test]
    fn matchmaking_items_say_what_happened_and_lead_to_the_right_place() {
        let table = "0b0e7a52-1c7e-4a0e-9a53-1f0d7c1b2a11";
        // An offer: accepted in the lobby, never by opening the table.
        let offered = item("seat_offered", Some(table), json!({"ticketId": "t1", "expiresAt": 1_798_641_439_000u64}));
        assert_eq!(target(&offered), Target::Seating);
        assert_eq!(action_label(&Target::Seating), "Review in the lobby");
        let text = describe(&offered);
        assert!(text.contains("until 14:37:19 UTC") && text.contains("nothing is taken before that"), "{}", text);
        assert!(!text.contains('$') && !text.contains(table));
        assert!(describe(&item("seat_offered", Some(table), json!({}))).contains("for a short time"));
        // Lapsed.
        let expired = item("offer_expired", Some(table), json!({"ticketId": "t1"}));
        assert_eq!(target(&expired), Target::Seating);
        assert!(describe(&expired).contains("No chips were taken"));
        // Moved: the destination table, already funded.
        let moved = item("table_move", Some(table), json!({"sourceTableId": "old", "state": "seated", "seatIndex": 2, "buyIn": 180}));
        assert_eq!(target(&moved), Target::Table(table.to_string()));
        assert!(describe(&moved).contains("already paid for"));
        // A move rejected after settlement: chips in the wallet, not seated.
        let failed = item("table_move", Some(table), json!({"sourceTableId": "old", "state": "failed", "status": 409, "code": "SEAT_TAKEN"}));
        assert_eq!(target(&failed), Target::Seating);
        assert!(describe(&failed).contains("in your wallet") && describe(&failed).contains("not seated"));
        // Anything uncertain never suggests buying in again.
        let unsure = item("table_move", Some(table), json!({"state": "pending"}));
        assert_eq!(target(&unsure), Target::Seating);
        assert!(describe(&unsure).contains("Do not buy in again"));
        // All three follow the tables category.
        let mut preferences = Preferences::default();
        for kind in ["seat_offered", "offer_expired", "table_move"] {
            assert!(preferences.allows(kind));
        }
        preferences.in_app.tables = false;
        for kind in ["seat_offered", "offer_expired", "table_move"] {
            assert!(!preferences.allows(kind), "{}", kind);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: i64, kind: &str, read: bool) -> Notification {
        Notification {
            id,
            kind: kind.to_string(),
            actor_id: Some("p1".into()),
            username: Some("pt_friend".into()),
            reference: Some("270".into()),
            detail: Value::Null,
            created_at: 1_798_494_079_000.0,
            read_at: read.then_some(1_798_494_085_799.0),
        }
    }

    #[test]
    fn a_club_tournament_item_leads_to_the_tournament_and_a_club_table_to_the_club() {
        let mut game = item(7, "club_game", false);
        game.reference = Some("club-1".into());
        // A scheduled tournament (a league game is one).
        game.detail = json!({"tableId": "tour-9", "name": "pt friday", "startsAt": 1_798_560_000_000u64});
        assert_eq!(target(&game), Target::Tournament("tour-9".into()));
        game.detail = json!({"tableId": "room-1", "tournamentId": "tour-10", "name": "pt friday"});
        assert_eq!(target(&game), Target::Tournament("tour-10".into()));
        // A cash table: no start time, so the club.
        game.detail = json!({"tableId": "room-1", "name": "pt cash"});
        assert_eq!(target(&game), Target::Club("club-1".into()));
        game.detail = json!({"tableId": "room-1", "name": "pt cash", "startsAt": null});
        assert_eq!(target(&game), Target::Club("club-1".into()));
        game.detail = Value::Null;
        assert_eq!(target(&game), Target::Club("club-1".into()));
        // A league item without a tournament yet opens its season.
        game.detail = json!({"seasonId": "season-3", "name": "pt friday"});
        assert_eq!(target(&game), Target::ClubSeason("club-1".into(), "season-3".into()));
        assert_eq!(action_label(&target(&game)), "Open the season");
        // With a tournament, the tournament wins (its page links back).
        game.detail = json!({"seasonId": "season-3", "tableId": "tour-9", "startsAt": 5});
        assert_eq!(target(&game), Target::Tournament("tour-9".into()));
        // A seat at a club table stays with the club.
        let mut seat = item(8, "club_seat", false);
        seat.reference = Some("club-1".into());
        seat.detail = json!({"tableId": "room-1", "name": "pt cash", "startsAt": 5});
        assert_eq!(target(&seat), Target::Club("club-1".into()));
    }

    #[test]
    fn a_progression_toast_is_left_out_only_at_a_wide_game_table() {
        let table = "/game/a29fc2d9-256b-4b0c-ba7a-a3e6b933a598";
        // Wide enough for the table's own strip to be beside the table.
        for width in [1280.0, 1400.0, 1920.0] {
            assert!(!toast_wanted("progression", table, width), "{}", width);
        }
        // Narrower: the strip is under the table, so the toast is kept.
        for width in [320.0, 390.0, 768.0, 1024.0, 1279.0, 1279.5, 0.0] {
            assert!(toast_wanted("progression", table, width), "{}", width);
        }
        // Every other page still shows it, at any width.
        for path in ["/lobby", "/progress", "/profile", "/tournaments/abc", "/clubs/abc", "/hands", "/", "", "/game", "/game/", "/games/abc"] {
            assert!(toast_wanted("progression", path, 1400.0), "{}", path);
            assert!(toast_wanted("progression", path, 390.0), "{}", path);
        }
        // Every other kind still pops up at the table.
        for kind in ["table_invite", "seat_available", "tournament_result", "friend_request", "security", "club_game", "support"] {
            assert!(toast_wanted(kind, "/game/abc", 1400.0), "{}", kind);
            assert!(toast_wanted(kind, "/game/abc", 390.0), "{}", kind);
        }
    }

    #[test]
    fn progression_items_read_plainly_lead_to_progress_and_count_once() {
        // The detail the guide shows; the catalog is not known in a test,
        // so badges are counted, not named.
        let mut notice = item(50, "progression", false);
        notice.actor_id = None;
        notice.username = None;
        notice.reference = None;
        notice.detail = json!({"xp": 100, "level": 2, "levelUp": true, "badges": ["first-tournament", "first-prize", "tournament-winner"]});
        assert_eq!(describe(&notice), "You reached level 2. You earned 3 new badges.");
        assert_eq!(target(&notice), Target::Progress);
        assert_eq!(action_label(&Target::Progress), "See your progress");
        // Challenges and rewards ride on the same item; with a level or a
        // badge it still leads to progress, alone it leads to challenges.
        notice.detail = json!({"xp": 100, "level": 2, "levelUp": true, "badges": ["first-hand"],
            "challengeCompletions": [{"id": "daily-deal", "startsAt": 1798588800000u64}], "cosmeticIds": ["regular"]});
        assert_eq!(describe(&notice), "You reached level 2. You earned a new badge. You completed a challenge. You unlocked a new reward.");
        assert_eq!(target(&notice), Target::Progress);
        notice.detail = json!({"xp": 20, "level": 1, "levelUp": false, "badges": [],
            "challengeCompletions": [{"id": "daily-pots", "startsAt": 1798588800000u64}], "cosmeticIds": ["ember"]});
        assert_eq!(describe(&notice), "You completed a challenge. You unlocked a new reward.");
        assert_eq!(target(&notice), Target::Challenges);
        assert_eq!(action_label(&Target::Challenges), "See your challenges");
        // A season title has badges and levelUp only.
        notice.detail = json!({"badges": ["season-champion"], "levelUp": false});
        assert_eq!(describe(&notice), "You earned a new badge.");

        // The first page of an account announces nothing; a later page
        // with a new id does, once.
        let mut inbox = Inbox::default();
        assert!(!inbox.apply_snapshot(snapshot(vec![item(50, "progression", false)], None)).progress);
        let second = snapshot(vec![item(51, "progression", false), item(50, "progression", false)], None);
        let change = inbox.apply_snapshot(second.clone());
        assert!(change.progress);
        assert_eq!(change.fresh.len(), 1);
        // The same page again (a `sync` answer, a reconnect): nothing new.
        let again = inbox.apply_snapshot(second);
        assert!(!again.progress && again.fresh.is_empty());
        // Other kinds do not ask for a progress re-read.
        assert!(!inbox.apply_snapshot(snapshot(vec![item(52, "support", false), item(51, "progression", true)], None)).progress);
        // An item already read elsewhere still means progress changed.
        assert!(inbox.apply_snapshot(snapshot(vec![item(53, "progression", true)], None)).progress);
    }

    #[test]
    fn the_progression_category_decides_its_toasts_only_when_the_server_has_it() {
        let mut preferences = Preferences::default();
        // A server that never sent the member: nothing to switch off.
        assert_eq!(preferences.in_app.progression, None);
        assert!(preferences.allows("progression"));
        preferences.in_app.progression = Some(false);
        assert!(!preferences.allows("progression"));
        assert!(preferences.allows("tournament_result"));
        preferences.in_app.progression = Some(true);
        assert!(preferences.allows("progression"));
        assert_eq!(serde_json::to_value(preferences).unwrap()["inApp"].as_object().unwrap().len(), 7);
    }

    fn snapshot(items: Vec<Notification>, next_before: Option<i64>) -> Snapshot {
        let unread = items.iter().filter(|item| item.is_unread()).count() as u32;
        Snapshot { items, unread, next_before }
    }

    #[test]
    fn parses_the_frames_staging_sends() {
        let frame = parse_frame(r#"{"type":"notification_sync","items":[{"id":181,"kind":"friend_request","actorId":"ea8985cc-fff5-4964-9fba-ecf65f7281c2","username":"pt_n5_8wk0hka","ref":"270","detail":null,"createdAt":1798494079000,"readAt":null}],"unread":1,"nextBefore":null}"#);
        let Frame::Sync(page) = frame else { panic!("not a snapshot") };
        assert_eq!((page.unread, page.next_before, page.items.len()), (1, None, 1));
        let first = &page.items[0];
        assert_eq!((first.id, first.kind.as_str(), first.reference.as_deref()), (181, "friend_request", Some("270")));
        assert!(first.is_unread() && first.detail.is_null());
        assert_eq!(first.username.as_deref(), Some("pt_n5_8wk0hka"));

        assert_eq!(
            parse_frame(r#"{"type":"friend_presence","playerId":"91d8c285","online":false}"#),
            Frame::Presence { player_id: "91d8c285".into(), online: false }
        );
        assert_eq!(parse_frame(r#"{"type":"notification_sync","items":[],"unread":0,"nextBefore":null}"#), Frame::Sync(Snapshot::default()));
        // Unknown types, broken JSON and incomplete presence frames are ignored.
        assert_eq!(parse_frame(r#"{"type":"something_new","x":1}"#), Frame::Unknown);
        assert_eq!(parse_frame("pong"), Frame::Unknown);
        assert_eq!(parse_frame(r#"{"type":"friend_presence","playerId":"x"}"#), Frame::Unknown);
    }

    #[test]
    fn a_malformed_item_is_skipped_and_numbers_are_accepted_as_references() {
        let value = json!({"items": [
            {"id": 5, "kind": "support", "actorId": null, "username": null, "ref": 12, "detail": null, "createdAt": 1, "readAt": 2},
            {"kind": "support"},
            {"id": "x", "kind": "support"}
        ], "unread": 0, "nextBefore": 4});
        let page = Snapshot::from_value(&value).unwrap();
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].reference.as_deref(), Some("12"));
        assert_eq!(page.items[0].read_at, Some(2.0));
        assert_eq!(page.next_before, Some(4));
        assert!(Snapshot::from_value(&json!({"unread": 0})).is_none());
    }

    #[test]
    fn the_first_snapshot_is_never_announced_and_a_repeat_never_twice() {
        let mut inbox = Inbox::default();
        let change = inbox.apply_snapshot(snapshot(vec![item(3, "friend_request", false), item(2, "support", true)], None));
        assert_eq!(change, Change::default());
        assert!(inbox.loaded);
        assert_eq!((inbox.unread, inbox.newest_id()), (1, Some(3)));

        // The same snapshot again: nothing new.
        let again = inbox.apply_snapshot(snapshot(vec![item(3, "friend_request", false), item(2, "support", true)], None));
        assert_eq!(again, Change::default());

        // A new unread item is announced once.
        let page = vec![item(4, "table_invite", false), item(3, "friend_request", false), item(2, "support", true)];
        let change = inbox.apply_snapshot(snapshot(page.clone(), None));
        assert_eq!(change.fresh.iter().map(|item| item.id).collect::<Vec<_>>(), vec![4]);
        assert!(!change.social);
        assert_eq!(inbox.apply_snapshot(snapshot(page, None)), Change::default());

        // New but already read elsewhere: no toast. A new friend item is social.
        let change = inbox.apply_snapshot(snapshot(
            vec![item(6, "friend_accepted", false), item(5, "support", true), item(4, "table_invite", true)],
            None,
        ));
        assert_eq!(change.fresh.iter().map(|item| item.id).collect::<Vec<_>>(), vec![6]);
        assert!(change.social);
    }

    #[test]
    fn an_item_that_was_withdrawn_and_an_older_id_do_not_come_back_as_new() {
        let mut inbox = Inbox::default();
        inbox.apply_snapshot(snapshot(vec![], None));
        let change = inbox.apply_snapshot(snapshot(vec![item(9, "friend_request", false)], None));
        assert_eq!(change.fresh.len(), 1);
        assert!(change.social);
        // The request is withdrawn: it leaves the list, which the lobby hears.
        let change = inbox.apply_snapshot(snapshot(vec![], None));
        assert!(change.fresh.is_empty() && change.social);
        assert!(inbox.items.is_empty());
        // A snapshot that still carried the old id (out of order) is not new.
        let change = inbox.apply_snapshot(snapshot(vec![item(9, "friend_request", false)], None));
        assert!(change.fresh.is_empty());
        // Nothing left the list this time.
        assert!(!inbox.apply_snapshot(snapshot(vec![item(9, "friend_request", false)], None)).social);
    }

    #[test]
    fn older_pages_stay_below_a_new_snapshot_and_read_state_follows() {
        let mut inbox = Inbox::default();
        inbox.apply_snapshot(snapshot(vec![item(40, "support", false), item(39, "friend_request", false)], Some(39)));
        assert_eq!(inbox.next_before, Some(39));
        inbox.append_older(Snapshot { items: vec![item(38, "friend_request", false), item(37, "support", true)], unread: 3, next_before: None });
        assert_eq!(inbox.items.iter().map(|item| item.id).collect::<Vec<_>>(), vec![40, 39, 38, 37]);
        assert_eq!(inbox.next_before, None);

        // A newer snapshot pushes 39 off the latest page: it and the older rows stay,
        // the friend item on the older page is not reported as gone, and the
        // paging cursor of the older pages is kept.
        let change = inbox.apply_snapshot(snapshot(vec![item(41, "tournament", false), item(40, "support", false)], Some(40)));
        assert_eq!(change.fresh.len(), 1);
        assert!(!change.social);
        assert_eq!(inbox.items.iter().map(|item| item.id).collect::<Vec<_>>(), vec![41, 40, 39, 38, 37]);
        assert_eq!(inbox.next_before, None);

        // Everything acknowledged elsewhere: unread 0 marks the older rows too.
        let mut all_read = snapshot(vec![item(41, "tournament", true), item(40, "support", true)], Some(40));
        all_read.unread = 0;
        inbox.apply_snapshot(all_read);
        assert!(inbox.items.iter().all(|item| !item.is_unread()));

        // A snapshot without more pages replaces everything.
        inbox.apply_snapshot(snapshot(vec![item(41, "tournament", true)], None));
        assert_eq!(inbox.items.len(), 1);
    }

    #[test]
    fn club_items_say_what_happened_and_lead_to_the_club() {
        let club = |id: i64, kind: &str, detail: Value| {
            let mut entry = item(id, kind, false);
            entry.reference = Some("club-1".into());
            entry.detail = detail;
            entry
        };
        let invite = club(1, "club_invite", json!({"name": "pt Friday"}));
        assert_eq!(describe(&invite), "pt_friend invited you to the club pt Friday.");
        assert_eq!(target(&invite), Target::Club("club-1".into()));
        assert_eq!(action_label(&target(&invite)), "Open the club");
        assert_eq!(describe(&club(2, "club_request", json!({"name": "pt Friday"}))), "pt_friend asked to join the club pt Friday.");
        assert_eq!(describe(&club(3, "club_joined", json!({"name": "pt Friday"}))), "You are now a member of the club pt Friday.");
        assert_eq!(
            describe(&club(4, "club_announcement", json!({"name": "pt Friday", "message": "<b>Game at 8</b>"}))),
            "pt_friend announced in the club pt Friday: <b>Game at 8</b>"
        );
        assert_eq!(
            describe(&club(5, "club_game", json!({"tableId": "t", "name": "pt knockout", "startsAt": "2027-03-05T14:30:00.000Z"}))),
            "A tournament was scheduled in one of your clubs: pt knockout, starting 5 Mar 2027, 14:30 UTC."
        );
        assert_eq!(describe(&club(6, "club_game", json!({"tableId": "t", "name": "pt cash"}))), "A game opened in one of your clubs: pt cash.");
        assert_eq!(
            describe(&club(7, "club_seat", json!({"tableId": "t", "name": "pt cash"}))),
            "A seat opened at the club table pt cash. It may be taken before you get there."
        );
        assert_eq!(describe(&club(8, "club_invite", Value::Null)), "pt_friend invited you to a club.");
        let mut bare = club(9, "club_seat", Value::Null);
        bare.reference = None;
        assert_eq!(target(&bare), Target::None);
        // Preferences: membership items are social, announcements announcements, games tables.
        let mut preferences = Preferences::default();
        preferences.in_app.social = false;
        assert!(!preferences.allows("club_invite") && !preferences.allows("club_joined") && preferences.allows("club_announcement"));
        preferences.in_app.tables = false;
        assert!(!preferences.allows("club_seat") && preferences.allows("club_game"));
    }

    #[test]
    fn club_items_arriving_or_leaving_name_their_club() {
        let club = |id: i64, kind: &str, reference: &str| {
            let mut entry = item(id, kind, false);
            entry.reference = Some(reference.into());
            entry
        };
        let mut inbox = Inbox::default();
        // The first load announces nothing.
        assert!(inbox.apply_snapshot(snapshot(vec![club(2, "club_invite", "c1"), item(1, "support", false)], None)).clubs.is_empty());
        // A new item for c2; the invitation to c1 was withdrawn.
        let change = inbox.apply_snapshot(snapshot(vec![club(3, "club_announcement", "c2"), item(1, "support", false)], None));
        assert_eq!(change.clubs, vec!["c2".to_string(), "c1".to_string()]);
        // Nothing club-related changed.
        assert!(inbox.apply_snapshot(snapshot(vec![club(3, "club_announcement", "c2"), item(1, "support", false)], None)).clubs.is_empty());
        // Two new items for one club: named once.
        let change = inbox.apply_snapshot(snapshot(
            vec![club(5, "club_game", "c2"), club(4, "club_seat", "c2"), club(3, "club_announcement", "c2"), item(1, "support", false)],
            None,
        ));
        assert_eq!(change.clubs, vec!["c2".to_string()]);
    }

    #[test]
    fn marking_read_locally_adjusts_the_count() {
        let mut inbox = Inbox::default();
        inbox.apply_snapshot(snapshot(vec![item(3, "support", false), item(2, "support", false), item(1, "support", true)], None));
        inbox.mark_read(&[2, 1, 99], 5.0);
        assert_eq!(inbox.unread, 1);
        assert_eq!(inbox.items[1].read_at, Some(5.0));
        inbox.mark_read(&[2], 6.0);
        assert_eq!(inbox.unread, 1);
        inbox.mark_through(3, 7.0);
        assert_eq!(inbox.unread, 0);
        assert!(inbox.items.iter().all(|item| !item.is_unread()));
    }

    #[test]
    fn preferences_always_serialise_the_complete_object() {
        let mut preferences = Preferences::default();
        assert_eq!(
            serde_json::to_value(preferences).unwrap(),
            json!({"inApp": {"social": true, "presence": true, "tables": true, "tournaments": true, "support": true, "announcements": true}, "quietUntil": 0})
        );
        preferences.in_app.presence = false;
        preferences.quiet_until = 1_798_497_695_858;
        let text = serde_json::to_string(&preferences).unwrap();
        assert_eq!(text, r#"{"inApp":{"social":true,"presence":false,"tables":true,"tournaments":true,"support":true,"announcements":true},"quietUntil":1798497695858}"#);
        let back: Preferences = serde_json::from_str(&text).unwrap();
        assert_eq!(back, preferences);
        assert!(back.is_quiet(1_798_497_695_857.0) && !back.is_quiet(1_798_497_695_858.0));
        assert_eq!(back.normalized(1_798_497_695_858.0).quiet_until, 0);
        // A short category list is read (missing ones count as on), not refused.
        assert!(serde_json::from_str::<Preferences>(r#"{"inApp":{"social":false},"quietUntil":0}"#).is_ok());
    }

    #[test]
    fn disabled_kinds_and_quiet_presets() {
        let mut preferences = Preferences::default();
        preferences.in_app.social = false;
        preferences.in_app.tables = false;
        assert!(!preferences.allows("friend_request") && !preferences.allows("seat_available"));
        assert!(preferences.allows("tournament_result") && preferences.allows("support"));
        // Security alerts cannot be turned off.
        preferences.in_app = InApp { progression: None, social: false, presence: false, tables: false, tournaments: false, support: false, announcements: false };
        assert!(preferences.allows("security"));
        assert!(!preferences.allows("service") && !preferences.allows("announcement"));

        let now = 1_000_000_000_000;
        assert_eq!(Quiet::Off.until(now, now + 5, now + 9), 0);
        assert_eq!(Quiet::OneHour.until(now, 0, 0), now + 3_600_000);
        assert_eq!(Quiet::EightHours.until(now, 0, 0), now + 28_800_000);
        assert_eq!(Quiet::Tomorrow.until(now, now + 50_000_000, 0), now + 50_000_000);
        assert_eq!(Quiet::Keep.until(now, 0, now + 77), now + 77);
        // A stored time that has passed becomes "off"; nothing exceeds 30 days.
        assert_eq!(Quiet::Keep.until(now, 0, now - 1), 0);
        assert_eq!(Quiet::Keep.until(now, 0, now + 40 * 86_400_000), now + QUIET_MAX_MS - 60_000);
        for quiet in [Quiet::Off, Quiet::OneHour, Quiet::EightHours, Quiet::Tomorrow, Quiet::Keep] {
            assert_eq!(Quiet::from_key(quiet.key()), quiet);
        }
    }

    #[test]
    fn items_read_as_plain_sentences_and_lead_somewhere() {
        let mut invite = item(1, "table_invite", false);
        invite.reference = Some("a29fc2d9-256b-4b0c-ba7a-a3e6b933a598".into());
        assert_eq!(describe(&invite), "pt_friend invited you to a table. No seat is held for you.");
        assert_eq!(target(&invite), Target::Table("a29fc2d9-256b-4b0c-ba7a-a3e6b933a598".into()));
        assert_eq!(target(&item(2, "friend_rejected", false)), Target::Friends);
        assert_eq!(describe(&item(2, "friend_rejected", false)), "pt_friend declined your friend request.");

        let mut result = item(3, "tournament_result", false);
        result.username = None;
        result.reference = Some("evt".into());
        result.detail = json!({"place": 2, "prize": 12500});
        assert_eq!(describe(&result), "You finished 2nd in a tournament and won 12,500 chips.");
        result.detail = json!({"place": 11, "prize": 0});
        assert_eq!(describe(&result), "You finished 11th in a tournament.");
        assert_eq!(target(&result), Target::Tournament("evt".into()));

        let mut security = item(4, "security", false);
        security.reference = None;
        assert_eq!(target(&security), Target::Security);
        let mut support = item(5, "support", false);
        support.reference = Some("case-1".into());
        assert_eq!(target(&support), Target::Case("case-1".into()));
        support.reference = None;
        assert_eq!(target(&support), Target::None);

        let mut notice = item(6, "announcement", false);
        notice.detail = json!({"message": "<b>Maintenance</b> at 10:00 UTC"});
        assert_eq!(describe(&notice), "Announcement: <b>Maintenance</b> at 10:00 UTC");
        assert_eq!(target(&notice), Target::None);
        let mut anonymous = item(7, "friend_request", false);
        anonymous.username = None;
        assert_eq!(describe(&anonymous), "A player sent you a friend request.");
        assert_eq!(describe(&item(8, "brand_new_kind", false)), "You have a new notification.");
    }

    #[test]
    fn backoff_starts_at_half_a_second_and_is_capped() {
        assert_eq!(backoff_ms(0, 1.0), 500.0);
        assert_eq!(backoff_ms(0, 0.0), 250.0);
        assert_eq!(backoff_ms(1, 1.0), 1_000.0);
        assert_eq!(backoff_ms(4, 1.0), 8_000.0);
        assert_eq!(backoff_ms(30, 1.0), 8_000.0);
        assert_eq!(backoff_ms(30, 0.0), 4_000.0);
        assert!(backoff_ms(3, 0.5) > 2_000.0 && backoff_ms(3, 0.5) < 4_000.0);
    }

    #[test]
    fn explicit_syncs_stay_inside_the_servers_limit() {
        assert!(sync_allowed(&[], 100_000.0));
        assert!(!sync_allowed(&[98_000.0], 100_000.0));
        assert!(sync_allowed(&[94_000.0], 100_000.0));
        let busy: Vec<f64> = (0..6).map(|n| 50_000.0 + n as f64 * 6_000.0).collect();
        assert!(!sync_allowed(&busy, 100_000.0));
        assert!(sync_allowed(&busy, 111_000.0));
    }

    #[test]
    fn error_and_silent_frames_are_read() {
        assert_eq!(
            parse_frame(r#"{"type":"error","payload":{"code":"CONNECTION_LIMIT","error":"Too many notification connections","retryAfter":10}}"#),
            Frame::Error { code: "CONNECTION_LIMIT".into(), retry_after: Some(10) }
        );
        assert_eq!(
            parse_frame(r#"{"type":"error","payload":{"code":"SESSION_REVOKED","error":"Sign in again"}}"#),
            Frame::Error { code: "SESSION_REVOKED".into(), retry_after: None }
        );
        assert_eq!(parse_frame(r#"{"type":"error","payload":{"error":"no code"}}"#), Frame::Unknown);
        assert_eq!(
            parse_frame(r#"{"type":"club_changed","clubId":"c1","action":"role","unread":1,"silent":true}"#),
            Frame::ClubChanged { club_id: "c1".into(), action: "role".into(), unread: 1 }
        );
        assert_eq!(parse_frame(r#"{"type":"club_changed","action":"role","unread":1}"#), Frame::Unknown);
        // Matchmaking: silent, with or without an inbox item behind it.
        assert_eq!(
            parse_frame(r#"{"type":"matchmaking_changed","kind":"seat_offered","unread":2,"silent":true}"#),
            Frame::MatchmakingChanged { kind: "seat_offered".into(), unread: Some(2) }
        );
        assert_eq!(
            parse_frame(r#"{"type":"matchmaking_changed","kind":"refresh","unread":0,"silent":true}"#),
            Frame::MatchmakingChanged { kind: "refresh".into(), unread: Some(0) }
        );
        assert_eq!(parse_frame(r#"{"type":"matchmaking_changed"}"#), Frame::MatchmakingChanged { kind: "refresh".into(), unread: None });
        // The launch status is passed on whole.
        let status = r#"{"type":"service_status","payload":{"revision":34,"serverTime":5,"registration":"open","financialFreeze":true,"maintenance":null,"features":{}}}"#;
        assert!(matches!(parse_frame(status), Frame::ServiceStatus(frame) if frame["payload"]["revision"] == 34));
        assert_eq!(parse_frame(r#"{"type":"service_status"}"#), Frame::Unknown);
        assert_eq!(
            parse_frame(r#"{"type":"friendship_changed","ref":"50","unread":0,"silent":true}"#),
            Frame::FriendshipChanged { reference: "50".into(), unread: 0 }
        );
        assert_eq!(
            parse_frame(r#"{"type":"friendship_changed","ref":51,"unread":2,"silent":true}"#),
            Frame::FriendshipChanged { reference: "51".into(), unread: 2 }
        );
        assert_eq!(
            parse_frame(r#"{"type":"preferences_changed","unread":3,"silent":true}"#),
            Frame::PreferencesChanged { unread: 3 }
        );
    }

    #[test]
    fn a_socket_ending_is_read_from_the_frame_first() {
        assert_eq!(ending(Some("CONNECTION_LIMIT"), 4008, false), Ending::Limit);
        assert_eq!(ending(None, 4008, false), Ending::Limit);
        assert_eq!(ending(Some("AUTH_REQUIRED"), 4001, false), Ending::Reauthenticate);
        assert_eq!(ending(None, 4001, false), Ending::Reauthenticate);
        assert_eq!(ending(Some("INVALID_PROTOCOL"), 4001, false), Ending::SlowRetry);
        assert_eq!(ending(Some("TOKEN_EXPIRED"), 4003, true), Ending::RenewToken);
        assert_eq!(ending(Some("SESSION_REVOKED"), 4003, true), Ending::SessionOver);
        // The frame was lost: neither a ban nor a reset is assumed.
        assert_eq!(ending(None, 4003, true), Ending::RenewToken);
        assert_eq!(ending(None, 1006, true), Ending::Backoff);
        assert_eq!(ending(None, 1008, true), Ending::SlowRetry);
        assert_eq!(ending(None, 1006, false), Ending::Probe);
        assert_eq!(ending(None, 4003, false), Ending::Probe);
    }

    #[test]
    fn a_snapshot_holds_each_id_once_and_silent_frames_only_move_the_badge() {
        let item = |id: i64, kind: &str, reference: &str| {
            json!({"id": id, "kind": kind, "actorId": "p", "username": "ann", "ref": reference, "detail": null, "createdAt": 1.0, "readAt": null})
        };
        let snapshot = Snapshot::from_value(&json!({
            "items": [item(9, "friend_request", "50"), item(9, "friend_request", "50"), item(8, "club_invite", "c1")],
            "unread": 2, "nextBefore": null
        }))
        .unwrap();
        assert_eq!(snapshot.items.iter().map(|item| item.id).collect::<Vec<_>>(), vec![9, 8]);

        let mut inbox = Inbox::default();
        inbox.apply_snapshot(snapshot.clone());
        // The same page again (quiet time ended on two paths): nothing new.
        let again = inbox.apply_snapshot(snapshot);
        assert!(again.fresh.is_empty() && inbox.items.len() == 2);

        inbox.set_unread(5);
        assert_eq!((inbox.unread, inbox.items.len()), (5, 2));
        assert!(inbox.drop_friendship("50"));
        assert_eq!(inbox.items.iter().map(|item| item.id).collect::<Vec<_>>(), vec![8]);
        // Another friendship, an empty ref, or a club with the same ref: kept.
        assert!(!inbox.drop_friendship("c1") && !inbox.drop_friendship(""));
    }

    #[test]
    fn the_settings_form_retries_a_failed_read_past_the_refused_window() {
        let waits: Vec<u32> = (0..5).map_while(preferences_retry_ms).collect();
        assert_eq!(waits.len(), 3);
        assert!(waits.windows(2).all(|pair| pair[0] < pair[1]));
        // The REST layer does not try an endpoint again for 30 s after the
        // browser failed to reach it: the retries must reach beyond that.
        assert!(waits.iter().sum::<u32>() > 30_000);
        assert_eq!(preferences_retry_ms(3), None);
    }

    #[test]
    fn a_category_this_client_does_not_know_never_breaks_the_settings() {
        // Staging, version 6abc2c07bc1e: a seventh category.
        let newer: Preferences = serde_json::from_value(json!({
            "inApp": {"progression": false, "social": true, "presence": false, "tables": true,
                      "tournaments": true, "support": true, "announcements": true, "somethingLater": true},
            "quietUntil": 0
        }))
        .unwrap();
        assert!(!newer.in_app.presence && newer.in_app.social);
        // Saving keeps what the server said about it...
        assert_eq!(serde_json::to_value(newer).unwrap()["inApp"]["progression"], json!(false));
        // ...and a server that never sent it still gets exactly six.
        let older: Preferences = serde_json::from_value(json!({
            "inApp": {"social": true, "presence": true, "tables": true, "tournaments": true, "support": true, "announcements": true},
            "quietUntil": 0
        }))
        .unwrap();
        assert_eq!(serde_json::to_value(older).unwrap()["inApp"].as_object().unwrap().len(), 6);
        // A member that is missing counts as on instead of failing the read.
        let sparse: Preferences = serde_json::from_value(json!({"inApp": {"social": false}, "quietUntil": 0})).unwrap();
        assert!(!sparse.in_app.social && sparse.in_app.tables);
    }
}
