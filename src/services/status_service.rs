// Launch status (Phase 7A): who may register, which features are switched
// on, whether wallet writes are suspended and whether a maintenance window
// is scheduled or running.
//
//   GET /api/status               public, read before registration
//   GET /api/players/me/status    bearer; the signed-in player's EFFECTIVE
//                                 feature flags (an invitation group can have
//                                 a feature that is off for everyone else)
//   {"type":"service_status","payload":{…public snapshot…}}
//                                 on the notification and the table socket
//
// Both reads and the frame carry the same shape:
//   { revision, serverTime, registration: "open"|"invite"|"closed",
//     financialFreeze, features: { tournaments, transfers, deposits, chat,
//     newTables }, maintenance: null | { message, start, end,
//     secondsUntilStart, secondsUntilEnd, active } }
// Times are Unix milliseconds.
//
// Rules kept here so that every page behaves the same:
//   * an older snapshot never replaces a newer one: `revision` decides, then
//     `serverTime`;
//   * the clock is the server's: `serverTime` plus the time that has passed
//     here since the answer arrived. The same revision goes from scheduled to
//     active to over without another message, so `maintenance()` works that
//     out from the clock and a re-read is made at each boundary;
//   * a frame carries the PUBLIC flags. Signed in, its features are not
//     taken as the player's own: the personal status is read again first;
//   * while nothing is known, every feature counts as on. The server
//     enforces all of this; the client only avoids offering what will be
//     refused, and says why;
//   * the status is re-read when the notification socket connects, after an
//     operation was refused with one of the launch codes (`rejected`), at
//     each boundary and on every frame.

use std::cell::RefCell;

use gloo_events::EventListener;
use gloo_timers::callback::Timeout;
use serde_json::Value;
use wasm_bindgen_futures::spawn_local;

use crate::services::api::{self, Auth};

/// Fired on `window` whenever the known status changed, including when a
/// maintenance window starts or ends by the clock.
pub const STATUS_EVENT: &str = "primo-status";

/// How long after a boundary the status is read again, so that the server
/// has passed it too.
const BOUNDARY_SLACK_MS: f64 = 1_500.0;
/// No two reads closer together than this, however many reasons arrive.
const MIN_GAP_MS: f64 = 1_000.0;
/// A read this recent makes the one for a socket (re)connection unnecessary.
const RECONNECT_FRESH_MS: f64 = 10_000.0;
/// The longest a browser timer is trusted with.
const LONGEST_TIMER_MS: f64 = 6.0 * 3_600_000.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Registration {
    /// Anyone may register; an invitation code is optional.
    Open,
    /// An invitation code is required.
    Invite,
    /// No new accounts. Sign-in and recovery still work.
    Closed,
}

impl Registration {
    fn parse(text: &str) -> Option<Self> {
        match text {
            "open" => Some(Self::Open),
            "invite" => Some(Self::Invite),
            "closed" => Some(Self::Closed),
            _ => None,
        }
    }
}

/// The independently switched features.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Feature {
    /// New tournaments and entry to them, waitlists included.
    Tournaments,
    /// Chip transfers between players.
    Transfers,
    Deposits,
    /// Table chat.
    Chat,
    /// Creating a new cash table.
    NewTables,
}

impl Feature {
    pub const ALL: [Feature; 5] = [Feature::Tournaments, Feature::Transfers, Feature::Deposits, Feature::Chat, Feature::NewTables];

    /// The key in `features`.
    pub fn key(self) -> &'static str {
        match self {
            Feature::Tournaments => "tournaments",
            Feature::Transfers => "transfers",
            Feature::Deposits => "deposits",
            Feature::Chat => "chat",
            Feature::NewTables => "newTables",
        }
    }

    /// One plain sentence for a control that is switched off.
    pub fn off_text(self) -> &'static str {
        match self {
            Feature::Tournaments => "Tournaments are switched off for now. Events that are already running can finish.",
            Feature::Transfers => "Chip transfers are switched off for now.",
            Feature::Deposits => "Deposits are switched off for now.",
            Feature::Chat => "Chat is switched off for now.",
            Feature::NewTables => "Creating new tables is switched off for now. You can still join an open table.",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Features {
    pub tournaments: bool,
    pub transfers: bool,
    pub deposits: bool,
    pub chat: bool,
    pub new_tables: bool,
}

impl Default for Features {
    /// Everything on: what revision zero means, and what is assumed until
    /// the server says otherwise.
    fn default() -> Self {
        Self { tournaments: true, transfers: true, deposits: true, chat: true, new_tables: true }
    }
}

impl Features {
    pub fn get(&self, feature: Feature) -> bool {
        match feature {
            Feature::Tournaments => self.tournaments,
            Feature::Transfers => self.transfers,
            Feature::Deposits => self.deposits,
            Feature::Chat => self.chat,
            Feature::NewTables => self.new_tables,
        }
    }

    /// A missing or odd flag counts as on.
    fn parse(value: Option<&Value>) -> Self {
        let on = |feature: Feature| value.and_then(|flags| flags.get(feature.key())).and_then(Value::as_bool).unwrap_or(true);
        Self {
            tournaments: on(Feature::Tournaments),
            transfers: on(Feature::Transfers),
            deposits: on(Feature::Deposits),
            chat: on(Feature::Chat),
            new_tables: on(Feature::NewTables),
        }
    }
}

/// The maintenance interval as the server stored it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Window {
    /// The staff's message for players: plain text, never markup.
    pub message: String,
    /// Unix milliseconds.
    pub start: i64,
    pub end: i64,
}

/// The maintenance interval as it stands at one moment of the server's clock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Maintenance {
    /// Plain text.
    pub message: String,
    /// Unix milliseconds.
    pub start: i64,
    pub end: i64,
    /// True from `start` until `end`: new seats, games, registrations,
    /// wallet writes and chat are refused; a hand in play is finished.
    pub active: bool,
    /// Whole seconds until it starts (0 once active), rounded up.
    pub seconds_until_start: i64,
    /// Whole seconds until it ends, rounded up.
    pub seconds_until_end: i64,
}

impl Maintenance {
    /// "2 h 5 min", "4 min 10 s", "25 s": until the start when scheduled,
    /// until the end when active.
    pub fn countdown(&self) -> String {
        countdown_text(if self.active { self.seconds_until_end } else { self.seconds_until_start })
    }

    /// The notice as one plain sentence followed by the staff's message.
    pub fn headline(&self) -> String {
        if self.active {
            format!("Maintenance is in progress. Play should resume in about {}.", self.countdown())
        } else {
            format!("Maintenance starts in {}.", self.countdown())
        }
    }
}

/// One snapshot of the launch status.
#[derive(Debug, Clone, PartialEq)]
pub struct Status {
    pub revision: i64,
    /// The server's clock when it answered, Unix milliseconds.
    pub server_time: i64,
    pub registration: Registration,
    /// Wallet writes and new buy-ins are suspended; balances still show.
    pub financial_freeze: bool,
    pub features: Features,
    /// True when `features` are the signed-in player's own (from
    /// `/api/players/me/status`), false when they are the public ones.
    pub personal: bool,
    /// The stored interval; use `maintenance_at` for how it stands now.
    pub window: Option<Window>,
    /// This browser's clock (`Date.now()`) when the snapshot arrived.
    pub received_at: f64,
}

impl Status {
    /// Out of the `data` of either read, or the `payload` of a frame.
    /// `None` when it is not a status at all. An unknown registration mode
    /// is read as open (the server decides on submit).
    pub fn parse(value: &Value, personal: bool, received_at: f64) -> Option<Self> {
        let revision = value.get("revision").and_then(Value::as_i64)?;
        let server_time = value.get("serverTime").and_then(Value::as_f64)? as i64;
        let window = value.get("maintenance").filter(|window| window.is_object()).and_then(|window| {
            let start = window.get("start").and_then(Value::as_f64)? as i64;
            let end = window.get("end").and_then(Value::as_f64)? as i64;
            let message = window.get("message").and_then(Value::as_str).unwrap_or_default().trim().to_string();
            (end > start).then_some(Window { message, start, end })
        });
        Some(Self {
            revision,
            server_time,
            registration: value.get("registration").and_then(Value::as_str).and_then(Registration::parse).unwrap_or(Registration::Open),
            financial_freeze: value.get("financialFreeze").and_then(Value::as_bool).unwrap_or(false),
            features: Features::parse(value.get("features")),
            personal,
            window,
            received_at,
        })
    }

    /// True when `self` may replace `known`: a higher revision, or the same
    /// revision at the same or a later server time. Older snapshots (a slow
    /// answer overtaken by a frame) are ignored.
    pub fn supersedes(&self, known: &Status) -> bool {
        (self.revision, self.server_time) >= (known.revision, known.server_time)
    }

    /// The server's clock now: its time when it answered plus the time that
    /// has passed here since. Never runs backwards if this clock was set back.
    pub fn server_now(&self, local_now: f64) -> i64 {
        self.server_time + (local_now - self.received_at).max(0.0) as i64
    }

    /// The maintenance interval at `server_now`: scheduled before `start`,
    /// active until `end`, gone after.
    pub fn maintenance_at(&self, server_now: i64) -> Option<Maintenance> {
        let window = self.window.as_ref()?;
        if server_now >= window.end {
            return None;
        }
        let seconds = |until: i64| ((until - server_now).max(0) + 999) / 1000;
        Some(Maintenance {
            message: window.message.clone(),
            start: window.start,
            end: window.end,
            active: server_now >= window.start,
            seconds_until_start: seconds(window.start),
            seconds_until_end: seconds(window.end),
        })
    }

    /// The next moment (server clock) at which the status changes by itself.
    pub fn next_boundary(&self, server_now: i64) -> Option<i64> {
        let window = self.window.as_ref()?;
        [window.start, window.end].into_iter().find(|edge| *edge > server_now)
    }
}

/// "2 d 3 h", "2 h 5 min", "4 min 10 s", "25 s"; "a moment" at zero.
pub fn countdown_text(seconds: i64) -> String {
    let seconds = seconds.max(0);
    let (days, hours, minutes, rest) = (seconds / 86_400, seconds % 86_400 / 3_600, seconds % 3_600 / 60, seconds % 60);
    match (days, hours, minutes, rest) {
        (0, 0, 0, 0) => "a moment".to_string(),
        (0, 0, 0, rest) => format!("{} s", rest),
        (0, 0, minutes, 0) => format!("{} min", minutes),
        (0, 0, minutes, rest) => format!("{} min {} s", minutes, rest),
        (0, hours, 0, _) => format!("{} h", hours),
        (0, hours, minutes, _) => format!("{} h {} min", hours, minutes),
        (days, 0, _, _) => format!("{} d", days),
        (days, hours, _, _) => format!("{} d {} h", days, hours),
    }
}

/// The codes the launch controls added to refusals (HTTP `error.code` and
/// socket `payload.code`).
pub const CODES: [&str; 9] = [
    "INVITE_REQUIRED",
    "INVITE_INVALID",
    "REGISTRATION_CLOSED",
    "REGISTRATION_LIMIT",
    "STATUS_CHANGED",
    "PLAYER_CAPACITY",
    "FEATURE_DISABLED",
    "FINANCIAL_FREEZE",
    "MAINTENANCE",
];

/// The one plain sentence for each launch code, the same on every page.
/// `None` for any other code.
pub fn explain(code: &str) -> Option<&'static str> {
    Some(match code {
        "INVITE_REQUIRED" => "Registration is by invitation for now. Enter the invitation code you were given.",
        "INVITE_INVALID" => {
            "That invitation code cannot be used. It may be mistyped, expired, withdrawn or used up. Ask whoever invited you for a new one."
        }
        "REGISTRATION_CLOSED" => "Registration is closed for now. If you already have an account you can still sign in.",
        "REGISTRATION_LIMIT" => "Today's limit for new accounts has been reached. It resets at midnight UTC.",
        "STATUS_CHANGED" => "The registration rules changed while you were filling in the form. Check the form and submit again.",
        "PLAYER_CAPACITY" => {
            "Every player place is taken right now. A place opens when a seated player leaves. No chips were taken; try again shortly."
        }
        "FEATURE_DISABLED" => "This is switched off for now.",
        "FINANCIAL_FREEZE" => {
            "Chip movements are suspended for now: no deposits, transfers, cash-outs or new buy-ins. Your balance is safe and still shown."
        }
        "MAINTENANCE" => {
            "Maintenance is in progress: new seats, games, registrations, chip movements and chat are paused. A hand in play is finished first."
        }
        _ => return None,
    })
}

/// A refusal arrived with `code`. When it is a launch code, the status is
/// read again (the page's idea of it was out of date) and the sentence to
/// show is answered; otherwise `None` and nothing happens. Never repeats the
/// refused operation: that is the player's decision.
pub fn rejected(code: &str) -> Option<&'static str> {
    let text = explain(code)?;
    refresh();
    Some(text)
}

// ---------------------------------------------------------------------------
// The shared store
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Store {
    status: Option<Status>,
    /// The account `status.personal` belongs to.
    account: Option<String>,
    loading: bool,
    /// Another read was asked for while one was in flight.
    again: bool,
    last_read: f64,
    /// Bumped whenever the boundary timer is replaced, so an old one does nothing.
    timer: u32,
    watching: bool,
}

/// What taking in a snapshot did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Taken {
    /// Older than what is known: ignored.
    Ignored,
    /// Stored as it is.
    Stored,
    /// Stored, but its public features were not taken as the player's own:
    /// the personal status must be read.
    NeedsPersonal,
}

impl Store {
    /// Forget whose flags these are when the account changes.
    fn claim(&mut self, account: Option<String>) -> bool {
        if self.account == account {
            return false;
        }
        self.account = account;
        if let Some(status) = &mut self.status {
            status.personal = false;
        }
        true
    }

    fn take(&mut self, mut fresh: Status, signed_in: bool) -> Taken {
        let Some(known) = &self.status else {
            let needs = signed_in && !fresh.personal;
            self.status = Some(fresh);
            return if needs { Taken::NeedsPersonal } else { Taken::Stored };
        };
        if !fresh.supersedes(known) {
            return Taken::Ignored;
        }
        if signed_in && !fresh.personal && known.personal {
            // A frame, or a public read: everything but the flags is the
            // same for everyone. Keep the player's own flags until theirs
            // have been read again.
            let stale = fresh.revision != known.revision;
            fresh.features = known.features;
            fresh.personal = true;
            self.status = Some(fresh);
            return if stale { Taken::NeedsPersonal } else { Taken::Stored };
        }
        let needs = signed_in && !fresh.personal;
        self.status = Some(fresh);
        if needs {
            Taken::NeedsPersonal
        } else {
            Taken::Stored
        }
    }

    fn feature(&self, feature: Feature, signed_in: bool) -> bool {
        match &self.status {
            // Signed in with only the public flags: the player's group may
            // have it switched on, so it is not hidden yet.
            Some(status) if signed_in && !status.personal => true,
            Some(status) => status.features.get(feature),
            None => true,
        }
    }
}

thread_local! {
    static STORE: RefCell<Store> = RefCell::new(Store::default());
}

fn store<R>(work: impl FnOnce(&mut Store) -> R) -> R {
    STORE.with(|store| work(&mut store.borrow_mut()))
}

fn account() -> Option<String> {
    use crate::services::auth_service;
    auth_service::stored_user().filter(|_| auth_service::is_signed_in()).map(|user| user.id.to_string())
}

fn now() -> f64 {
    js_sys::Date::now()
}

/// The latest snapshot, if any has arrived. Does not start a read; call
/// `refresh()` (or mount the notice bar, which the app always does) for that.
pub fn status() -> Option<Status> {
    watch();
    store(|store| store.status.clone())
}

/// Whether `feature` is on for this player. True while unknown.
pub fn feature(feature: Feature) -> bool {
    watch();
    let signed_in = account().is_some();
    store(|store| store.feature(feature, signed_in))
}

/// Whether wallet writes and new buy-ins are suspended. False while unknown.
pub fn financial_freeze() -> bool {
    watch();
    store(|store| store.status.as_ref().is_some_and(|status| status.financial_freeze))
}

/// The maintenance window as it stands now by the server's clock: `None`
/// outside one, `active: false` while scheduled, `active: true` while running.
pub fn maintenance() -> Option<Maintenance> {
    watch();
    let now = now();
    store(|store| store.status.as_ref().and_then(|status| status.maintenance_at(status.server_now(now))))
}

/// Registration mode, when known.
pub fn registration() -> Option<Registration> {
    status().map(|status| status.registration)
}

/// Why chips cannot be moved right now (deposit, transfer, cash-out, buy-in),
/// or `None` when they can: active maintenance first, then the freeze.
pub fn funding_blocked() -> Option<&'static str> {
    if maintenance().is_some_and(|window| window.active) {
        return explain("MAINTENANCE");
    }
    financial_freeze().then(|| explain("FINANCIAL_FREEZE")).flatten()
}

/// Why `feature` cannot be used right now, or `None` when it can: active
/// maintenance, then the feature's own switch. Transfers and deposits are
/// also stopped by the freeze.
pub fn feature_blocked(wanted: Feature) -> Option<&'static str> {
    if maintenance().is_some_and(|window| window.active) {
        return explain("MAINTENANCE");
    }
    if matches!(wanted, Feature::Transfers | Feature::Deposits) && financial_freeze() {
        return explain("FINANCIAL_FREEZE");
    }
    (!feature(wanted)).then(|| wanted.off_text())
}

/// Take in a `service_status` frame from either socket: the whole frame
/// (`{"type":"service_status","payload":{…}}`) or just its payload. The
/// payload is the public snapshot, so a signed-in player's own flags are
/// read again rather than replaced.
pub fn note_frame(frame: &Value) {
    watch();
    let payload = frame.get("payload").filter(|payload| payload.is_object()).unwrap_or(frame);
    let Some(fresh) = Status::parse(payload, false, now()) else { return };
    let owner = account();
    let taken = store(|store| {
        store.claim(owner.clone());
        store.take(fresh, owner.is_some())
    });
    match taken {
        Taken::Ignored => {}
        Taken::Stored => changed(),
        Taken::NeedsPersonal => {
            changed();
            refresh();
        }
    }
}

/// Read the status again: the personal one when signed in, the public one
/// otherwise. Reads are shared and spaced; callers need not hold back.
pub fn refresh() {
    watch();
    let start = store(|store| {
        if store.loading {
            store.again = true;
            return false;
        }
        store.loading = true;
        true
    });
    if !start {
        return;
    }
    spawn_local(async move {
        // Space reads out, however many reasons arrive together.
        let wait = store(|store| MIN_GAP_MS - (now() - store.last_read));
        if wait > 0.0 {
            gloo_timers::future::TimeoutFuture::new(wait as u32).await;
        }
        let owner = account();
        let answer = match &owner {
            Some(_) => api::get::<Value>("/api/players/me/status", Auth::Bearer).await,
            None => api::get::<Value>("/api/status", Auth::None).await,
        };
        let same_account = account() == owner;
        let (taken, again) = store(|store| {
            store.loading = false;
            store.last_read = now();
            let again = std::mem::take(&mut store.again) || !same_account;
            store.claim(account());
            let taken = match answer.ok().and_then(|value| Status::parse(&value, owner.is_some(), now())) {
                Some(fresh) if same_account => store.take(fresh, owner.is_some()),
                _ => Taken::Ignored,
            };
            (taken, again)
        });
        if taken != Taken::Ignored {
            changed();
        }
        if again {
            refresh();
        }
    });
}

/// Announce a change and set the timer for the next boundary.
fn changed() {
    arm();
    api::notify(STATUS_EVENT);
}

/// One timer for the next moment the status changes by itself: announce it
/// (so countdowns and gates switch) and read the status again a little later.
fn arm() {
    let local_now = now();
    let (ticket, wait) = store(|store| {
        store.timer = store.timer.wrapping_add(1);
        let wait = store.status.as_ref().and_then(|status| {
            let server_now = status.server_now(local_now);
            status.next_boundary(server_now).map(|edge| (edge - server_now) as f64)
        });
        (store.timer, wait)
    });
    let Some(wait) = wait else { return };
    let long = wait > LONGEST_TIMER_MS;
    Timeout::new(wait.min(LONGEST_TIMER_MS).max(0.0) as u32 + 50, move || {
        if store(|store| store.timer != ticket) {
            return;
        }
        if long {
            arm();
            return;
        }
        changed();
        Timeout::new(BOUNDARY_SLACK_MS as u32, refresh).forget();
    })
    .forget();
}

/// Once per page: follow the session and the notification socket.
fn watch() {
    if store(|store| std::mem::replace(&mut store.watching, true)) {
        return;
    }
    let Some(window) = web_sys::window() else { return };
    EventListener::new(&window, api::SESSION_EVENT, |_| {
        // Another account, or none: the flags are no longer this player's.
        if store(|store| store.claim(account())) {
            api::notify(STATUS_EVENT);
            refresh();
        }
    })
    .forget();
    // The socket is back: frames may have been missed while it was away.
    // Right after sign-in or a page load the status has just been read, and
    // the connection adds nothing.
    EventListener::new(&window, crate::services::notification_service::RECONNECT_EVENT, |_| {
        if store(|store| store.status.is_none() || now() - store.last_read > RECONNECT_FRESH_MS) {
            refresh();
        }
    })
    .forget();
    store(|store| store.account = account());
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn snapshot(revision: i64, server_time: i64) -> Value {
        json!({"revision": revision, "serverTime": server_time, "registration": "open", "financialFreeze": false, "maintenance": null,
            "features": {"tournaments": true, "newTables": true, "transfers": true, "deposits": true, "chat": true}})
    }

    fn with_window(revision: i64, server_time: i64, start: i64, end: i64) -> Value {
        let mut value = snapshot(revision, server_time);
        value["maintenance"] = json!({"message": " Scheduled service update ", "start": start, "end": end,
            "secondsUntilStart": 60, "secondsUntilEnd": 660, "active": false});
        value
    }

    #[test]
    fn reads_the_documented_snapshot() {
        let value = json!({"revision": 12, "registration": "invite", "serverTime": 1_800_000_000_000i64, "financialFreeze": false,
            "features": {"tournaments": true, "transfers": false, "deposits": true, "chat": true, "newTables": true},
            "maintenance": {"message": "Scheduled service update", "start": 1_800_000_060_000i64, "end": 1_800_000_660_000i64,
                "secondsUntilStart": 60, "secondsUntilEnd": 660, "active": false}});
        let status = Status::parse(&value, false, 5_000.0).expect("a status");
        assert_eq!((status.revision, status.server_time), (12, 1_800_000_000_000));
        assert_eq!(status.registration, Registration::Invite);
        assert!(!status.financial_freeze && !status.personal);
        assert!(!status.features.get(Feature::Transfers));
        assert!(Feature::ALL.iter().filter(|feature| **feature != Feature::Transfers).all(|feature| status.features.get(*feature)));
        let window = status.maintenance_at(status.server_time).expect("scheduled");
        assert_eq!((window.active, window.seconds_until_start, window.seconds_until_end), (false, 60, 660));
        assert_eq!(window.message, "Scheduled service update");
        // What staging answers today.
        let open = Status::parse(&snapshot(33, 1_798_641_439_472), true, 0.0).expect("a status");
        assert_eq!(open.registration, Registration::Open);
        assert!(open.window.is_none() && open.personal && open.features == Features::default());
        // Not a status.
        assert!(Status::parse(&json!({"type": "service_status"}), false, 0.0).is_none());
        assert!(Status::parse(&json!({"revision": "12", "serverTime": 1}), false, 0.0).is_none());
        // A newer server: unknown mode reads as open, missing flags as on,
        // a window that makes no sense as none.
        let odd = Status::parse(
            &json!({"revision": 1, "serverTime": 10, "registration": "lottery", "features": {"chat": false, "tips": false},
            "maintenance": {"message": "x", "start": 50, "end": 50}}),
            false,
            0.0,
        )
        .expect("a status");
        assert_eq!(odd.registration, Registration::Open);
        assert!(!odd.features.chat && odd.features.tournaments && odd.window.is_none());
    }

    #[test]
    fn older_snapshots_are_ignored_by_revision_then_server_time() {
        let at = |revision, time| Status::parse(&snapshot(revision, time), false, 0.0).expect("a status");
        assert!(at(13, 5).supersedes(&at(12, 9_999)), "a higher revision wins whatever the time");
        assert!(!at(12, 9_999).supersedes(&at(13, 5)));
        assert!(at(12, 200).supersedes(&at(12, 100)), "the same revision: the later server time");
        assert!(!at(12, 100).supersedes(&at(12, 200)));
        assert!(at(12, 100).supersedes(&at(12, 100)), "the same snapshot again is harmless");

        let mut store = Store::default();
        assert_eq!(store.take(at(12, 100), false), Taken::Stored);
        assert_eq!(store.take(at(11, 900), false), Taken::Ignored);
        assert_eq!(store.take(at(12, 50), false), Taken::Ignored);
        assert_eq!(store.status.as_ref().map(|status| (status.revision, status.server_time)), Some((12, 100)));
        assert_eq!(store.take(at(12, 150), false), Taken::Stored);
        assert_eq!(store.take(at(14, 1), false), Taken::Stored);
        assert_eq!(store.status.as_ref().map(|status| status.revision), Some(14));
    }

    #[test]
    fn the_countdown_is_anchored_to_server_time_plus_elapsed() {
        // The browser's clock is an hour off; only elapsed time matters.
        let received = 1_000_000.0 + 3_600_000.0;
        let status = Status::parse(&with_window(7, 1_000_000, 1_060_000, 1_660_000), false, received).expect("a status");
        assert_eq!(status.server_now(received), 1_000_000);
        assert_eq!(status.server_now(received + 12_300.0), 1_012_300);
        assert_eq!(status.server_now(received - 5_000.0), 1_000_000, "a clock set back does not run the server's backwards");
        let later = status.maintenance_at(status.server_now(received + 12_300.0)).expect("scheduled");
        assert_eq!(later.seconds_until_start, 48, "47.7 s left, rounded up as the server does");
        assert_eq!(later.countdown(), "48 s");
        assert_eq!(later.headline(), "Maintenance starts in 48 s.");
        // The server's own secondsUntil* are not trusted after the fact.
        assert_eq!(status.maintenance_at(1_000_000).map(|window| (window.seconds_until_start, window.seconds_until_end)), Some((60, 660)));

        assert_eq!(countdown_text(0), "a moment");
        assert_eq!(countdown_text(-4), "a moment");
        assert_eq!(countdown_text(25), "25 s");
        assert_eq!(countdown_text(120), "2 min");
        assert_eq!(countdown_text(250), "4 min 10 s");
        assert_eq!(countdown_text(7_200), "2 h");
        assert_eq!(countdown_text(7_530), "2 h 5 min");
        assert_eq!(countdown_text(2 * 86_400 + 3 * 3_600 + 59), "2 d 3 h");
        assert_eq!(countdown_text(86_400), "1 d");
    }

    #[test]
    fn one_revision_goes_from_scheduled_to_active_to_nothing() {
        let status = Status::parse(&with_window(7, 1_000_000, 1_060_000, 1_660_000), false, 0.0).expect("a status");
        let scheduled = status.maintenance_at(1_059_999).expect("scheduled");
        assert!(!scheduled.active);
        assert_eq!(scheduled.seconds_until_start, 1);
        assert_eq!(status.next_boundary(1_059_999), Some(1_060_000));

        let active = status.maintenance_at(1_060_000).expect("active at the start");
        assert!(active.active);
        assert_eq!((active.seconds_until_start, active.seconds_until_end), (0, 600));
        assert_eq!(active.countdown(), "10 min");
        assert!(active.headline().starts_with("Maintenance is in progress."));
        assert_eq!(status.next_boundary(1_060_000), Some(1_660_000));

        assert!(status.maintenance_at(1_659_999).is_some_and(|window| window.active && window.seconds_until_end == 1));
        assert_eq!(status.maintenance_at(1_660_000), None, "over at the end, as the server reports null");
        assert_eq!(status.next_boundary(1_660_000), None);
        // The same revision arriving again as active, then as null.
        let mut store = Store::default();
        store.take(status.clone(), false);
        let mut active_frame = with_window(7, 1_060_500, 1_060_000, 1_660_000);
        active_frame["maintenance"]["active"] = json!(true);
        assert_eq!(store.take(Status::parse(&active_frame, false, 0.0).unwrap(), false), Taken::Stored);
        assert_eq!(store.take(Status::parse(&snapshot(7, 1_660_100), false, 0.0).unwrap(), false), Taken::Stored);
        assert!(store.status.as_ref().is_some_and(|status| status.window.is_none()));
        // A late copy of the scheduled snapshot does not bring it back.
        assert_eq!(store.take(status, false), Taken::Ignored);
    }

    #[test]
    fn a_frame_does_not_replace_the_players_own_flags() {
        let mut store = Store::default();
        assert!(store.feature(Feature::Chat, false), "nothing known: on");
        // Public: transfers off for everyone.
        let mut public = snapshot(20, 1_000);
        public["features"]["transfers"] = json!(false);
        store.claim(Some("me".to_string()));
        assert_eq!(store.take(Status::parse(&public, false, 0.0).unwrap(), true), Taken::NeedsPersonal);
        assert!(store.feature(Feature::Transfers, true), "signed in with public flags only: not hidden yet");
        assert!(!store.feature(Feature::Transfers, false), "signed out: the public flag is the answer");
        // The player's group has transfers on.
        assert_eq!(store.take(Status::parse(&snapshot(20, 1_100), true, 0.0).unwrap(), true), Taken::Stored);
        assert!(store.feature(Feature::Transfers, true));
        // A frame of a NEW revision (public, transfers off, freeze on):
        // the freeze applies at once, the flags wait for the personal read.
        let mut frame = snapshot(21, 2_000);
        frame["features"]["transfers"] = json!(false);
        frame["financialFreeze"] = json!(true);
        assert_eq!(store.take(Status::parse(&frame, false, 0.0).unwrap(), true), Taken::NeedsPersonal);
        let known = store.status.clone().unwrap();
        assert!(known.financial_freeze && known.revision == 21);
        assert!(store.feature(Feature::Transfers, true), "the player's own flag is kept until theirs is read again");
        // The personal read says the group lost it.
        let mut personal = snapshot(21, 2_100);
        personal["features"]["transfers"] = json!(false);
        personal["financialFreeze"] = json!(true);
        assert_eq!(store.take(Status::parse(&personal, true, 0.0).unwrap(), true), Taken::Stored);
        assert!(!store.feature(Feature::Transfers, true));
        // A frame of the SAME revision (the window turning active) needs no read.
        assert_eq!(store.take(Status::parse(&snapshot(21, 2_500), false, 0.0).unwrap(), true), Taken::Stored);
        // Another account: the flags are no longer theirs.
        assert!(store.claim(Some("other".to_string())));
        assert!(store.feature(Feature::Transfers, true), "unknown for the new account until read");
        assert!(!store.claim(Some("other".to_string())));
    }

    #[test]
    fn every_launch_code_has_its_sentence() {
        for code in CODES {
            let text = explain(code).unwrap_or_else(|| panic!("{} has no sentence", code));
            assert!(text.ends_with('.') && text.len() > 20, "{}: {}", code, text);
            assert!(!text.contains('$') && !text.contains(code), "{} is written for people", code);
        }
        let all: std::collections::HashSet<_> = CODES.iter().filter_map(|code| explain(code)).collect();
        assert_eq!(all.len(), CODES.len(), "no two codes share a sentence");
        assert!(explain("REGISTRATION_LIMIT").unwrap().contains("midnight UTC"));
        assert!(explain("REGISTRATION_CLOSED").unwrap().contains("sign in"));
        assert!(explain("FINANCIAL_FREEZE").unwrap().contains("balance"));
        assert!(explain("MAINTENANCE").unwrap().contains("hand in play"));
        assert_eq!(explain("INSUFFICIENT_FUNDS"), None);
        assert_eq!(explain("maintenance"), None, "codes are matched exactly");
        for feature in Feature::ALL {
            assert!(feature.off_text().contains("switched off"));
        }
        assert_eq!(Feature::NewTables.key(), "newTables");
    }
}
