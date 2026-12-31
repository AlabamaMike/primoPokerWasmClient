// Reward points, the rewards store and tournament tickets (`/api/economy`).
// Everything here is play money: points are personal, cannot be transferred
// or cashed out and are never the same thing as chips. The service takes no
// payment of any kind and this client shows no payment control, whatever a
// response says (`checkout` is always false).
//
// Shapes recorded from the staging server (release a7df43d41f70):
//
// * `GET /economy` answers `{enabled, checkout: false, points, earned:
//   [rewardId], rewards: [{rewardId, points}], offers: [{sku, name, kind:
//   frame|title|premium|ticket, points, colors?, days?, entry?}], items:
//   [{id, sku, cost, created, expires|null, held, refundableUntil}],
//   styles: [cosmetic id], premiumStyle: [{id, slot, name, colors?}],
//   premiumUntil|null, refundHours, history: [{id, time, kind, amount,
//   balance, sku?, orderId?}] (newest first, 40 at most)}`.
// * `POST /economy/earn {rewardId}` answers the history entry plus
//   `rewardId`; the reward id is its own idempotency key.
// * `POST /economy/redeem {sku, expectedPoints, idempotencyKey}` and
//   `POST /economy/refund {orderId, idempotencyKey}` answer the history
//   entry (`orderId` is the item). The same key with the same body answers
//   the first receipt again; with another body 409 `ECONOMY_KEY_USED`.
// * 400 `INVALID_ECONOMY_INPUT`; 409 `STORE_PAUSED`, `OFFER_CHANGED`,
//   `ECONOMY_KEY_USED`, `ALREADY_OWNED`, `INVENTORY_FULL`,
//   `INSUFFICIENT_POINTS`, `REWARD_LOCKED`, `REWARD_INVALID`,
//   `REFUND_UNAVAILABLE`, `TICKET_INELIGIBLE`, `TICKET_UNAVAILABLE`; 429 with `Retry-After`
//   (60 reads and 10 changes a minute).
//
// One account is kept for the signed-in player and dropped the moment the
// session changes. A write is sent once per call: nothing here repeats a
// point-moving request by itself. The caller keeps the idempotency key of
// an unanswered request and sends the SAME call again only when the player
// asks.
use std::cell::RefCell;

use gloo_events::EventListener;
use serde_json::{json, Value};
use wasm_bindgen_futures::spawn_local;

use crate::services::api::{self, Auth};
use crate::services::challenge_service::{is_hex_colour, Cosmetic, Slot};
use crate::types::PokerError;

/// Window event: the kept economy account (or the failure to read it)
/// changed, or was dropped because the session changed.
pub const ECONOMY_EVENT: &str = "primo-economy";

/// The product id of a tournament ticket.
pub const TICKET_SKU: &str = "entry-100";
/// The product id of the timed membership.
pub const PREMIUM_SKU: &str = "premium-30";
/// A kept account younger than this is answered without a request.
pub const FRESH_MS: f64 = 5_000.0;

/// The sentence for 409 `STORE_PAUSED`, for every screen that shows it.
pub const STORE_PAUSED_TEXT: &str =
    "Redeeming points and entering with a ticket are paused for now. Your points and the items you hold are kept, and refunds still work.";
/// The sentence for 409 `TICKET_INELIGIBLE` (or a rejected ticket hold).
pub const TICKET_INELIGIBLE_TEXT: &str =
    "This ticket cannot be used for this tournament. A ticket covers one public tournament with a 100-chip buy-in and must not be expired or already in use. Nothing was charged: no chips and no ticket.";

/// The sentence for 409 `TICKET_UNAVAILABLE` (one answer for a ticket that
/// is missing, expired, already held or someone else's).
pub const TICKET_UNAVAILABLE_TEXT: &str =
    "This ticket could not be used: it is expired, already in use or no longer among your items. You are not registered and nothing was charged: no chips and no ticket. Check your tickets and choose again; the app never pays with chips in a ticket's place.";

fn whole(value: Option<&Value>) -> Option<i64> {
    let value = value?;
    value.as_i64().or_else(|| value.as_f64().filter(|n| n.is_finite() && n.fract() == 0.0).map(|n| n as i64))
}

fn text(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::trim).filter(|text| !text.is_empty()).map(str::to_string)
}

fn colours(value: &Value) -> Option<(String, String)> {
    match value.get("colors").and_then(Value::as_array)?.as_slice() {
        [Value::String(first), Value::String(second)] if is_hex_colour(first) && is_hex_colour(second) => Some((first.clone(), second.clone())),
        _ => None,
    }
}

/// What an offer gives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OfferKind {
    Frame,
    Title,
    /// Timed membership: its own frame and title while it lasts.
    Premium,
    /// One tournament entry.
    Ticket,
    /// A kind this client does not know: shown, never redeemable here.
    Other,
}

/// Something the server offers for points.
#[derive(Debug, Clone, PartialEq)]
pub struct Offer {
    pub sku: String,
    pub name: String,
    pub kind: OfferKind,
    /// The price, in points, as the server states it now.
    pub points: u64,
    pub colors: Option<(String, String)>,
    /// How long the item lasts; `None` for a permanent one.
    pub days: Option<u64>,
    /// For a ticket: the buy-in it covers, in play chips.
    pub entry: Option<u64>,
}

impl Offer {
    fn parse(value: &Value) -> Option<Self> {
        let sku = text(value, "sku")?;
        let points = whole(value.get("points")).filter(|points| *points > 0)? as u64;
        let kind = match value.get("kind").and_then(Value::as_str) {
            Some("frame") => OfferKind::Frame,
            Some("title") => OfferKind::Title,
            Some("premium") => OfferKind::Premium,
            Some("ticket") => OfferKind::Ticket,
            _ => OfferKind::Other,
        };
        Some(Offer {
            name: text(value, "name").unwrap_or_else(|| sku.clone()),
            sku,
            kind,
            points,
            colors: colours(value),
            days: whole(value.get("days")).filter(|days| *days > 0).map(|days| days as u64),
            entry: whole(value.get("entry")).filter(|entry| *entry > 0).map(|entry| entry as u64),
        })
    }

    /// "Permanent avatar frame" / "One public tournament entry worth 100
    /// play chips, valid for 30 days".
    pub fn gives(&self) -> String {
        let lasts = |days: Option<u64>| match days {
            Some(1) => "for 1 day".to_string(),
            Some(days) => format!("for {} days", days),
            None => "with no end date".to_string(),
        };
        match self.kind {
            OfferKind::Frame => match self.days {
                None => "Permanent avatar frame".to_string(),
                days => format!("Avatar frame {}", lasts(days)),
            },
            OfferKind::Title => match self.days {
                None => "Permanent title".to_string(),
                days => format!("Title {}", lasts(days)),
            },
            OfferKind::Premium => format!("Membership designs (a frame and a title) {}. They change how you look and nothing else.", lasts(self.days)),
            OfferKind::Ticket => match self.entry {
                Some(entry) => format!("One public tournament entry worth {} play chips, valid {}", entry, lasts(self.days)),
                None => format!("One public tournament entry, valid {}", lasts(self.days)),
            },
            OfferKind::Other => "An item this version of the app cannot show".to_string(),
        }
    }
}

/// Something the player holds.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    /// The order id; also what a refund and a ticket entry name.
    pub id: String,
    pub sku: String,
    /// What it cost, in points; a refund returns exactly this.
    pub cost: u64,
    pub created: f64,
    /// `None` for a permanent item.
    pub expires: Option<f64>,
    /// A ticket that a tournament registration is using.
    pub held: bool,
    pub refundable_until: f64,
}

impl Item {
    fn parse(value: &Value) -> Option<Self> {
        Some(Item {
            id: text(value, "id")?,
            sku: text(value, "sku")?,
            cost: whole(value.get("cost")).unwrap_or(0).max(0) as u64,
            created: value.get("created").and_then(Value::as_f64).unwrap_or(0.0),
            expires: value.get("expires").and_then(Value::as_f64),
            held: value.get("held").and_then(Value::as_bool).unwrap_or(false),
            refundable_until: value.get("refundableUntil").and_then(Value::as_f64).unwrap_or(0.0),
        })
    }

    pub fn expired(&self, now: f64) -> bool {
        self.expires.is_some_and(|expires| expires <= now)
    }

    /// True while the server would accept a refund, as far as this client
    /// can tell (the server decides).
    pub fn refundable(&self, now: f64) -> bool {
        !self.held && !self.expired(now) && now < self.refundable_until
    }

    pub fn is_ticket(&self) -> bool {
        self.sku == TICKET_SKU
    }
}

/// One line of the points history. Also the receipt of a write.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub id: String,
    pub time: f64,
    /// grant | earn | redeem | refund | expire | hold | release | use | …
    pub kind: String,
    /// Signed points; 0 for holds, releases, use and expiry.
    pub amount: i64,
    /// The balance right after this entry.
    pub balance: i64,
    pub sku: Option<String>,
    pub order_id: Option<String>,
    /// Only on the receipt of `earn`.
    pub reward_id: Option<String>,
}

impl Entry {
    pub fn parse(value: &Value) -> Option<Self> {
        Some(Entry {
            id: text(value, "id")?,
            time: value.get("time").and_then(Value::as_f64).unwrap_or(0.0),
            kind: text(value, "kind")?,
            amount: whole(value.get("amount"))?,
            balance: whole(value.get("balance"))?,
            sku: text(value, "sku"),
            order_id: text(value, "orderId"),
            reward_id: text(value, "rewardId"),
        })
    }

    /// The kind in words.
    pub fn kind_label(&self) -> &'static str {
        match self.kind.as_str() {
            "grant" => "Points granted by staff",
            "earn" => "Earned for a challenge reward",
            "redeem" => "Redeemed",
            "refund" => "Refunded",
            "expire" => "Item expired",
            "hold" => "Ticket in use for a registration",
            "release" => "Ticket returned",
            "use" => "Ticket used",
            _ => "Other change",
        }
    }
}

/// "+50 points" / "−75 points" / "no points moved".
pub fn signed_points(amount: i64) -> String {
    match amount {
        0 => "no points moved".to_string(),
        1 => "+1 point".to_string(),
        -1 => "\u{2212}1 point".to_string(),
        amount if amount > 0 => format!("+{} points", amount),
        amount => format!("\u{2212}{} points", amount.unsigned_abs()),
    }
}

/// "1 point" / "50 points".
pub fn points_text(points: u64) -> String {
    if points == 1 {
        "1 point".to_string()
    } else {
        format!("{} points", points)
    }
}

/// A challenge cosmetic that earns points once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reward {
    pub reward_id: String,
    pub points: u64,
}

/// The player's economy account as the server last described it.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Account {
    /// False: redemption and ticket entry are paused (earning and refunds
    /// still work).
    pub enabled: bool,
    /// Always false in this release. Never shown as a control.
    pub checkout: bool,
    pub points: u64,
    /// Reward ids that have already earned their points.
    pub earned: Vec<String>,
    pub rewards: Vec<Reward>,
    pub offers: Vec<Offer>,
    pub items: Vec<Item>,
    /// Store cosmetic ids the player can wear now, by the server.
    pub styles: Vec<String>,
    /// The membership's designs (wearable only while it is active).
    pub premium_style: Vec<Cosmetic>,
    pub premium_until: Option<f64>,
    pub refund_hours: u64,
    pub history: Vec<Entry>,
}

impl Account {
    pub fn parse(value: &Value) -> Option<Self> {
        let list = |key: &str| value.get(key).and_then(Value::as_array).cloned().unwrap_or_default();
        let strings = |key: &str| list(key).iter().filter_map(|item| item.as_str().map(str::to_string)).collect::<Vec<_>>();
        Some(Account {
            enabled: value.get("enabled")?.as_bool()?,
            checkout: value.get("checkout").and_then(Value::as_bool).unwrap_or(false),
            points: whole(value.get("points"))?.max(0) as u64,
            earned: strings("earned"),
            rewards: list("rewards")
                .iter()
                .filter_map(|reward| {
                    Some(Reward { reward_id: text(reward, "rewardId")?, points: whole(reward.get("points")).filter(|points| *points > 0)? as u64 })
                })
                .collect(),
            offers: list("offers").iter().filter_map(Offer::parse).collect(),
            items: list("items").iter().filter_map(Item::parse).collect(),
            styles: strings("styles"),
            premium_style: list("premiumStyle").iter().filter_map(|style| serde_json::from_value::<Cosmetic>(style.clone()).ok()).collect(),
            premium_until: value.get("premiumUntil").and_then(Value::as_f64),
            refund_hours: whole(value.get("refundHours")).filter(|hours| *hours > 0).unwrap_or(24) as u64,
            history: list("history").iter().filter_map(Entry::parse).collect(),
        })
    }

    pub fn offer(&self, sku: &str) -> Option<&Offer> {
        self.offers.iter().find(|offer| offer.sku == sku)
    }

    pub fn item(&self, id: &str) -> Option<&Item> {
        self.items.iter().find(|item| item.id == id)
    }

    /// The name of a product, from the offers ("Velvet"); the sku when the
    /// server no longer offers it.
    pub fn product_name(&self, sku: &str) -> String {
        self.offer(sku).map(|offer| offer.name.clone()).unwrap_or_else(|| sku.to_string())
    }

    /// True while a membership is active at `now`.
    pub fn premium_active(&self, now: f64) -> bool {
        self.premium_until.is_some_and(|until| until > now)
    }

    /// The reward's points when it can still earn (the server checks the
    /// unlock itself).
    pub fn earnable(&self, reward_id: &str) -> Option<u64> {
        if self.earned.iter().any(|earned| earned == reward_id) {
            return None;
        }
        self.rewards.iter().find(|reward| reward.reward_id == reward_id).map(|reward| reward.points)
    }

    /// True when a product is held and not expired (the server refuses a
    /// second non-ticket one with `ALREADY_OWNED`).
    pub fn holds(&self, sku: &str, now: f64) -> bool {
        self.items.iter().any(|item| item.sku == sku && !item.expired(now))
    }

    /// Store designs the player can wear at `now`: what the server listed,
    /// minus anything whose item has expired on this clock since the read
    /// (expiry hides a design even while this page is offline).
    pub fn wearable(&self, now: f64) -> Vec<Cosmetic> {
        let live = |sku: &str| self.items.iter().any(|item| item.sku == sku && !item.expired(now));
        self.styles
            .iter()
            .filter_map(|id| {
                if let Some(style) = self.premium_style.iter().find(|style| &style.id == id) {
                    return (self.premium_active(now) && live(PREMIUM_SKU)).then(|| style.clone());
                }
                if !live(id) {
                    return None;
                }
                let offer = self.offer(id)?;
                let slot = match offer.kind {
                    OfferKind::Frame => Slot::Frame,
                    OfferKind::Title => Slot::Title,
                    _ => return None,
                };
                Some(Cosmetic { id: id.clone(), slot, name: offer.name.clone(), colors: offer.colors.clone().filter(|_| slot == Slot::Frame) })
            })
            .collect()
    }

    /// The tickets that could be offered for an entry at `now`.
    pub fn entry_tickets(&self, now: f64) -> EntryTickets {
        EntryTickets {
            enabled: self.enabled,
            tickets: self
                .items
                .iter()
                .filter(|item| item.is_ticket() && !item.expired(now))
                .map(|item| EntryTicket { id: item.id.clone(), expires: item.expires, held: item.held })
                .collect(),
        }
    }
}

/// One tournament ticket the player holds (product `entry-100`, not
/// expired). `held` means a registration is already using it.
#[derive(Debug, Clone, PartialEq)]
pub struct EntryTicket {
    pub id: String,
    /// UTC milliseconds; `None` only if the server ever issues a ticket
    /// without an end.
    pub expires: Option<f64>,
    pub held: bool,
}

/// What a tournament registration needs to know about tickets.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct EntryTickets {
    /// False: ticket entry is paused (`STORE_PAUSED_TEXT`); offer no
    /// ticket as usable.
    pub enabled: bool,
    pub tickets: Vec<EntryTicket>,
}

impl EntryTickets {
    /// Tickets that are free to use now.
    pub fn free(&self) -> impl Iterator<Item = &EntryTicket> {
        self.tickets.iter().filter(|ticket| !ticket.held)
    }
}

/// The store designs this client can always draw, for a player whose
/// account it cannot read (another player's seat or profile). The server's
/// own names and colours win when they are known.
const BUILT_IN: [(&str, Slot, &str, Option<(&str, &str)>); 5] = [
    ("velvet", Slot::Frame, "Velvet", Some(("#B13261", "#330E43"))),
    ("ocean-glass", Slot::Frame, "Ocean Glass", Some(("#37C9C3", "#005385"))),
    ("night-owl", Slot::Title, "Night Owl", None),
    ("premium-sunrise", Slot::Frame, "Sunrise", Some(("#FCDE93", "#A6592D"))),
    ("premium-host", Slot::Title, "After Hours", None),
];

fn built_in(id: &str) -> Option<Cosmetic> {
    BUILT_IN.iter().find(|(known, ..)| *known == id).map(|(id, slot, name, colors)| Cosmetic {
        id: (*id).to_string(),
        slot: *slot,
        name: (*name).to_string(),
        colors: colors.map(|(first, second)| (first.to_string(), second.to_string())),
    })
}

fn described(account: &Account, id: &str) -> Option<Cosmetic> {
    if let Some(style) = account.premium_style.iter().find(|style| style.id == id) {
        return Some(style.clone());
    }
    let offer = account.offer(id)?;
    let slot = match offer.kind {
        OfferKind::Frame => Slot::Frame,
        OfferKind::Title => Slot::Title,
        _ => return None,
    };
    Some(Cosmetic { id: id.to_string(), slot, name: offer.name.clone(), colors: offer.colors.clone().filter(|_| slot == Slot::Frame) })
}

/// How to draw a store design (a frame or title that is not a challenge
/// reward), by id. This says nothing about who may wear it: the server
/// only ever reports a design on a profile while it is valid.
pub fn store_cosmetic(id: &str) -> Option<Cosmetic> {
    store(|store| store.account.as_ref().and_then(|account| described(account, id))).or_else(|| built_in(id))
}

/// True for the membership's designs (drawn with a soft glow).
pub fn is_premium_style(id: &str) -> bool {
    id.starts_with("premium-")
}

/// Why an economy request was refused.
#[derive(Debug, Clone, PartialEq)]
pub enum Refusal {
    /// 409 `STORE_PAUSED`.
    StorePaused,
    /// 409 `OFFER_CHANGED`: the price or product is not what was confirmed.
    OfferChanged,
    /// 409 `ECONOMY_KEY_USED`: this key already carried another request.
    KeyUsed,
    AlreadyOwned,
    InventoryFull,
    InsufficientPoints,
    /// 409 `REWARD_LOCKED`: the challenge cosmetic is not unlocked.
    RewardLocked,
    /// 409 `REWARD_INVALID`: the server's catalog has no such reward.
    RewardInvalid,
    RefundUnavailable,
    TicketIneligible,
    /// 409 `TICKET_UNAVAILABLE`.
    TicketUnavailable,
    /// 400: the request was not acceptable as sent.
    Invalid,
    /// 429, with the seconds to wait when the server said.
    Busy(Option<u64>),
    /// 401 (the API layer has already handled the session).
    SignedOut,
    /// A launch-control refusal (maintenance, financial freeze), with its sentence.
    Paused(&'static str),
    /// No answer came back: the request may or may not have been carried out.
    Unreachable,
    Other(String),
}

impl Refusal {
    pub fn text(&self) -> String {
        match self {
            Refusal::StorePaused => STORE_PAUSED_TEXT.to_string(),
            Refusal::OfferChanged => "This offer changed since you confirmed it. Nothing was redeemed. The current offers are shown now: check the price and confirm again if you still want it.".to_string(),
            Refusal::KeyUsed => "The server has already seen this request with different details, so it was not carried out again. Check your points and items below before starting a new one.".to_string(),
            Refusal::AlreadyOwned => "You already hold this item. Nothing was redeemed and no points were spent.".to_string(),
            Refusal::InventoryFull => "You hold the most items an account can have (24). Use a ticket or let an item go before redeeming again. No points were spent.".to_string(),
            Refusal::InsufficientPoints => "You do not have enough points for this. Nothing was redeemed.".to_string(),
            Refusal::RewardLocked => "This challenge reward is not unlocked on your account yet, so it earned no points. Your challenge rewards are being read again.".to_string(),
            Refusal::RewardInvalid => "The server no longer lists this reward, so it cannot earn points and has been taken off this list. The rewards that earn points are being read again.".to_string(),
            Refusal::RefundUnavailable => "This item cannot be refunded: it is in use, already used, expired or past its refund deadline. No points moved.".to_string(),
            Refusal::TicketIneligible => TICKET_INELIGIBLE_TEXT.to_string(),
            Refusal::TicketUnavailable => TICKET_UNAVAILABLE_TEXT.to_string(),
            Refusal::Invalid => "The server did not accept this request as this app sent it. Nothing was changed. Reload the page and try again.".to_string(),
            Refusal::Busy(Some(seconds)) => format!("Too many store requests in a short time. Try again in {} seconds.", seconds.max(&1)),
            Refusal::Busy(None) => "Too many store requests in a short time. Try again in a minute.".to_string(),
            Refusal::SignedOut => "Your session has ended. Sign in again.".to_string(),
            Refusal::Paused(text) => (*text).to_string(),
            Refusal::Unreachable => "No answer came back from the server, so this app does not know whether the request was carried out.".to_string(),
            Refusal::Other(message) => message.clone(),
        }
    }

    /// True when the account on screen is probably out of date.
    pub fn wants_refresh(&self) -> bool {
        !matches!(self, Refusal::Invalid | Refusal::Busy(_) | Refusal::SignedOut | Refusal::Unreachable)
    }
}

/// The sentence for an economy error code wherever it turns up (a
/// tournament registration with a ticket, for instance). `None` for a code
/// that is not an economy code.
pub fn explain(code: &str) -> Option<String> {
    let refusal = match code {
        "STORE_PAUSED" => Refusal::StorePaused,
        "OFFER_CHANGED" => Refusal::OfferChanged,
        "ECONOMY_KEY_USED" => Refusal::KeyUsed,
        "ALREADY_OWNED" => Refusal::AlreadyOwned,
        "INVENTORY_FULL" => Refusal::InventoryFull,
        "INSUFFICIENT_POINTS" => Refusal::InsufficientPoints,
        "REWARD_LOCKED" => Refusal::RewardLocked,
        "REWARD_INVALID" => Refusal::RewardInvalid,
        "REFUND_UNAVAILABLE" => Refusal::RefundUnavailable,
        "TICKET_INELIGIBLE" => Refusal::TicketIneligible,
        "TICKET_UNAVAILABLE" => Refusal::TicketUnavailable,
        "INVALID_ECONOMY_INPUT" => Refusal::Invalid,
        _ => return None,
    };
    Some(refusal.text())
}

/// Sort a failed request (pure: what the error carried goes in).
pub fn refusal_from(code: Option<&str>, status: Option<u16>, retry_after: Option<u64>, message: &str) -> Refusal {
    match (code, status) {
        (Some("STORE_PAUSED"), _) => Refusal::StorePaused,
        (Some("OFFER_CHANGED"), _) => Refusal::OfferChanged,
        (Some("ECONOMY_KEY_USED"), _) => Refusal::KeyUsed,
        (Some("ALREADY_OWNED"), _) => Refusal::AlreadyOwned,
        (Some("INVENTORY_FULL"), _) => Refusal::InventoryFull,
        (Some("INSUFFICIENT_POINTS"), _) => Refusal::InsufficientPoints,
        (Some("REWARD_LOCKED"), _) => Refusal::RewardLocked,
        (Some("REWARD_INVALID"), _) => Refusal::RewardInvalid,
        (Some("REFUND_UNAVAILABLE"), _) => Refusal::RefundUnavailable,
        (Some("TICKET_INELIGIBLE"), _) => Refusal::TicketIneligible,
        (Some("TICKET_UNAVAILABLE"), _) => Refusal::TicketUnavailable,
        (Some("INVALID_ECONOMY_INPUT"), _) => Refusal::Invalid,
        (Some("RATE_LIMIT_EXCEEDED"), _) | (_, Some(429)) => Refusal::Busy(retry_after),
        (_, Some(401)) => Refusal::SignedOut,
        (Some(code), _) if crate::services::status_service::explain(code).is_some() => {
            Refusal::Paused(crate::services::status_service::explain(code).unwrap_or_default())
        }
        (None, None) => Refusal::Unreachable,
        (_, Some(400)) => Refusal::Invalid,
        _ => Refusal::Other(message.to_string()),
    }
}

fn refusal(error: &PokerError) -> Refusal {
    let message = match error {
        PokerError::GameError(message)
        | PokerError::AuthenticationError(message)
        | PokerError::NetworkError(message)
        | PokerError::WebSocketError(message)
        | PokerError::Unknown(message) => message.clone(),
        PokerError::SerializationError(_) => "The server sent an answer this app could not read.".to_string(),
    };
    let code = api::error_code(error);
    let sorted = refusal_from(code.as_deref(), api::error_status(error), api::retry_after_seconds(error), &message);
    if matches!(sorted, Refusal::Paused(_)) {
        if let Some(code) = &code {
            crate::services::status_service::rejected(code);
        }
    }
    sorted
}

/// The bodies of the three writes (pure, so tests can pin them).
pub fn earn_body(reward_id: &str) -> Value {
    json!({ "rewardId": reward_id })
}

pub fn redeem_body(sku: &str, expected_points: u64, key: &str) -> Value {
    json!({ "sku": sku, "expectedPoints": expected_points, "idempotencyKey": key })
}

pub fn refund_body(order_id: &str, key: &str) -> Value {
    json!({ "orderId": order_id, "idempotencyKey": key })
}

/// A new idempotency key: make one per player action and keep it until
/// that action has an answer.
pub fn new_key() -> String {
    uuid::Uuid::new_v4().to_string()
}

// ---------------------------------------------------------------------------
// The shared store
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Store {
    account: Option<Account>,
    failed: Option<Refusal>,
    owner: Option<String>,
    /// Reads in flight.
    loading: u32,
    last_read: f64,
    watching: bool,
}

impl Store {
    /// Drop everything when the signed-in account changes. True when it did.
    fn claim(&mut self, owner: Option<String>) -> bool {
        if self.owner == owner {
            return false;
        }
        self.owner = owner;
        self.account = None;
        self.failed = None;
        self.last_read = 0.0;
        true
    }
}

thread_local! {
    static STORE: RefCell<Store> = RefCell::new(Store::default());
}

fn store<R>(work: impl FnOnce(&mut Store) -> R) -> R {
    STORE.with(|store| work(&mut store.borrow_mut()))
}

fn signed_in() -> Option<String> {
    use crate::services::auth_service;
    auth_service::stored_user().filter(|_| auth_service::is_signed_in()).map(|user| user.id.to_string())
}

fn now() -> f64 {
    js_sys::Date::now()
}

fn watch() {
    if store(|store| std::mem::replace(&mut store.watching, true)) {
        return;
    }
    let Some(window) = web_sys::window() else { return };
    // Private inventory never outlives the session it was read in.
    EventListener::new(&window, api::SESSION_EVENT, |_| {
        if store(|store| store.claim(signed_in())) {
            api::notify(ECONOMY_EVENT);
        }
    })
    .forget();
}

/// The kept account of the signed-in player, if one has been read.
pub fn account() -> Option<Account> {
    watch();
    let owner = signed_in();
    store(|store| {
        store.claim(owner);
        store.account.clone()
    })
}

/// Why the account could not be read, when the last read failed.
pub fn failure() -> Option<Refusal> {
    store(|store| store.failed.clone())
}

/// True while a read is in flight.
pub fn loading() -> bool {
    store(|store| store.loading > 0)
}

/// Read the account now, in the background. `ECONOMY_EVENT` fires when
/// the read starts and when it ends.
pub fn refresh() {
    spawn_local(async {
        let _ = load(true).await;
    });
}

/// Read the account unless one was read within `FRESH_MS`.
pub fn ensure() {
    spawn_local(async {
        let _ = load(false).await;
    });
}

/// The account, from memory when `force` is false and it was read within
/// `FRESH_MS`, otherwise from the server. Signed out: `Refusal::SignedOut`
/// without a request.
pub async fn load(force: bool) -> Result<Account, Refusal> {
    watch();
    let Some(owner) = signed_in() else {
        if store(|store| store.claim(None)) {
            api::notify(ECONOMY_EVENT);
        }
        return Err(Refusal::SignedOut);
    };
    let kept = store(|store| {
        store.claim(Some(owner.clone()));
        if !force && now() - store.last_read < FRESH_MS {
            return store.account.clone();
        }
        None
    });
    if let Some(account) = kept {
        return Ok(account);
    }
    store(|store| store.loading += 1);
    api::notify(ECONOMY_EVENT);
    let answer = api::get::<Value>("/api/economy", Auth::Bearer).await;
    let result = match &answer {
        Ok(value) => Account::parse(value).ok_or_else(|| Refusal::Other("The server sent a rewards account this app could not read.".to_string())),
        Err(error) => Err(refusal(error)),
    };
    store(|store| {
        store.loading = store.loading.saturating_sub(1);
        if store.owner.as_deref() == Some(owner.as_str()) {
            match &result {
                Ok(account) => {
                    store.account = Some(account.clone());
                    store.failed = None;
                    store.last_read = now();
                }
                Err(refusal) => store.failed = Some(refusal.clone()),
            }
        }
    });
    api::notify(ECONOMY_EVENT);
    // An answer for an account that has since signed out is not handed on.
    if signed_in().as_deref() != Some(owner.as_str()) {
        return Err(Refusal::SignedOut);
    }
    result
}

/// The player's tournament tickets (product `entry-100`, not expired) and
/// whether ticket entry is enabled. `force` reads from the server even
/// when an account was read a moment ago: use it after a registration, a
/// withdrawal or an unclear answer. The error is a sentence to show.
pub async fn entry_tickets(force: bool) -> Result<EntryTickets, String> {
    load(force).await.map(|account| account.entry_tickets(now())).map_err(|refusal| refusal.text())
}

/// Tickets from the kept account, at once and without a request (`None`
/// when no account has been read yet).
pub fn known_entry_tickets() -> Option<EntryTickets> {
    account().map(|account| account.entry_tickets(now()))
}

async fn write(path: &str, body: Value) -> Result<Entry, Refusal> {
    watch();
    if signed_in().is_none() {
        return Err(Refusal::SignedOut);
    }
    let answer = api::post::<Value, Value>(path, &body, Auth::Bearer).await;
    match answer {
        Ok(value) => {
            let receipt = Entry::parse(&value);
            // The receipt of a replay carries its historical balance: the
            // account is read again for what is true now.
            refresh();
            receipt.ok_or_else(|| {
                Refusal::Other("The server accepted the request but sent a receipt this app could not read. Your points and items below are being read again.".to_string())
            })
        }
        Err(error) => {
            let refusal = refusal(&error);
            if refusal.wants_refresh() {
                refresh();
            }
            Err(refusal)
        }
    }
}

/// Collect the points of one unlocked challenge cosmetic. Sent once; safe
/// to send again for the same reward (the reward id is the key).
pub async fn earn(reward_id: &str) -> Result<Entry, Refusal> {
    let result = write("/api/economy/earn", earn_body(reward_id)).await;
    if matches!(result, Err(Refusal::RewardLocked)) {
        // What this page believed was unlocked is wrong: read it again.
        crate::services::challenge_service::announce();
    }
    result
}

/// Redeem an offer at the price the player confirmed. `key` is the
/// idempotency key of this one player action (`new_key()`): pass the SAME
/// key, sku and price to repeat a request whose answer was lost.
pub async fn redeem(sku: &str, expected_points: u64, key: &str) -> Result<Entry, Refusal> {
    write("/api/economy/redeem", redeem_body(sku, expected_points, key)).await
}

/// Return an item for the points it cost. Same key rule as `redeem`.
pub async fn refund(order_id: &str, key: &str) -> Result<Entry, Refusal> {
    let result = write("/api/economy/refund", refund_body(order_id, key)).await;
    if result.is_ok() {
        // A refunded design is no longer worn: what the server shows for
        // this player changed.
        crate::services::challenge_service::own_profile_changed(None);
        api::notify(crate::services::challenge_service::COSMETICS_EVENT);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Value {
        json!({
            "enabled": true, "points": 125, "earned": ["regular"], "premiumUntil": 2_000_000.0, "refundHours": 24, "checkout": false,
            "history": [
                {"id": "h2", "time": 900.0, "kind": "redeem", "amount": -50, "balance": 125, "sku": "velvet", "orderId": "o1"},
                {"id": "h1", "time": 800.0, "kind": "earn", "amount": 50, "balance": 175}
            ],
            "items": [
                {"id": "o1", "sku": "velvet", "cost": 50, "created": 900.0, "expires": null, "held": false, "refundableUntil": 86_400_900.0},
                {"id": "o2", "sku": "premium-30", "cost": 150, "created": 100.0, "expires": 2_000_000.0, "held": false, "refundableUntil": 86_400_100.0},
                {"id": "t1", "sku": "entry-100", "cost": 100, "created": 100.0, "expires": 5_000.0, "held": true, "refundableUntil": 86_400_100.0},
                {"id": "t2", "sku": "entry-100", "cost": 100, "created": 100.0, "expires": 1_000.0, "held": false, "refundableUntil": 86_400_100.0},
                {"id": "t3", "sku": "entry-100", "cost": 100, "created": 100.0, "expires": 9_000.0, "held": false, "refundableUntil": 86_400_100.0}
            ],
            "styles": ["velvet", "premium-sunrise", "premium-host"],
            "offers": [
                {"sku": "velvet", "name": "Velvet", "kind": "frame", "points": 50, "colors": ["#B13261", "#330E43"]},
                {"sku": "night-owl", "name": "Night Owl", "kind": "title", "points": 50},
                {"sku": "premium-30", "name": "Premium · 30 days", "kind": "premium", "points": 150, "days": 30},
                {"sku": "entry-100", "name": "Tournament ticket · 100 play chips", "kind": "ticket", "points": 100, "days": 30, "entry": 100},
                {"sku": "mystery", "name": "Mystery", "kind": "crate", "points": 5},
                {"sku": "free", "name": "Free", "kind": "frame", "points": 0}
            ],
            "premiumStyle": [
                {"id": "premium-sunrise", "slot": "frame", "name": "Sunrise", "colors": ["#FCDE93", "#A6592D"]},
                {"id": "premium-host", "slot": "title", "name": "After Hours"}
            ],
            "rewards": [{"rewardId": "regular", "points": 50}, {"rewardId": "ember", "points": 50}]
        })
    }

    #[test]
    fn reads_the_recorded_account() {
        let account = Account::parse(&sample()).expect("account");
        assert!(account.enabled && !account.checkout);
        assert_eq!(account.points, 125);
        // An offer without a price is not an offer; an unknown kind is kept but marked.
        assert_eq!(account.offers.len(), 5);
        assert_eq!(account.offer("mystery").map(|offer| offer.kind), Some(OfferKind::Other));
        assert_eq!(account.offer("entry-100").and_then(|offer| offer.entry), Some(100));
        assert_eq!(account.items.len(), 5);
        assert_eq!(account.history[0].order_id.as_deref(), Some("o1"));
        assert_eq!(account.history[1].amount, 50);
        assert_eq!(account.earnable("regular"), None);
        assert_eq!(account.earnable("ember"), Some(50));
        assert_eq!(account.earnable("unknown"), None);
    }

    #[test]
    fn an_account_without_its_switch_is_not_read() {
        let mut value = sample();
        value.as_object_mut().unwrap().remove("enabled");
        assert_eq!(Account::parse(&value), None);
    }

    #[test]
    fn tickets_are_unexpired_entry_items_only() {
        let account = Account::parse(&sample()).expect("account");
        let tickets = account.entry_tickets(2_000.0);
        assert!(tickets.enabled);
        assert_eq!(tickets.tickets.iter().map(|ticket| (ticket.id.as_str(), ticket.held)).collect::<Vec<_>>(), vec![("t1", true), ("t3", false)]);
        assert_eq!(tickets.free().map(|ticket| ticket.id.as_str()).collect::<Vec<_>>(), vec!["t3"]);
        assert!(account.entry_tickets(10_000.0).tickets.is_empty());
    }

    #[test]
    fn expiry_hides_a_design_without_a_new_read() {
        let account = Account::parse(&sample()).expect("account");
        let ids = |now: f64| account.wearable(now).into_iter().map(|style| style.id).collect::<Vec<_>>();
        assert_eq!(ids(1_000.0), vec!["velvet", "premium-sunrise", "premium-host"]);
        // The membership ended on this clock: its designs go, the permanent frame stays.
        assert_eq!(ids(2_000_000.0), vec!["velvet"]);
        let frame = account.wearable(1_000.0).remove(0);
        assert_eq!((frame.slot, frame.frame_style().is_some()), (Slot::Frame, true));
    }

    #[test]
    fn refunds_follow_hold_expiry_and_deadline() {
        let account = Account::parse(&sample()).expect("account");
        assert!(account.item("o1").unwrap().refundable(1_000.0));
        assert!(!account.item("o1").unwrap().refundable(86_400_900.0));
        assert!(!account.item("t1").unwrap().refundable(1_000.0));
        assert!(!account.item("t2").unwrap().refundable(1_500.0));
    }

    #[test]
    fn every_documented_code_has_its_own_sentence() {
        let codes = [
            "STORE_PAUSED", "OFFER_CHANGED", "ECONOMY_KEY_USED", "ALREADY_OWNED", "INVENTORY_FULL", "INSUFFICIENT_POINTS", "REWARD_LOCKED",
            "REWARD_INVALID", "REFUND_UNAVAILABLE", "TICKET_INELIGIBLE", "TICKET_UNAVAILABLE", "INVALID_ECONOMY_INPUT",
        ];
        let mut seen = std::collections::HashSet::new();
        for code in codes {
            let text = explain(code).expect(code);
            assert!(!text.contains('$'), "{}", code);
            assert!(seen.insert(text), "{} repeats a sentence", code);
            assert_eq!(refusal_from(Some(code), Some(409), None, "x").text(), explain(code).unwrap());
        }
        assert_eq!(explain("SOMETHING_ELSE"), None);
        assert_eq!(refusal_from(None, Some(429), Some(7), "x"), Refusal::Busy(Some(7)));
        assert_eq!(refusal_from(None, None, None, "x"), Refusal::Unreachable);
        assert!(!Refusal::Unreachable.wants_refresh());
        assert!(Refusal::OfferChanged.wants_refresh());
    }

    #[test]
    fn bodies_are_exactly_what_the_guide_names() {
        assert_eq!(earn_body("regular"), json!({"rewardId": "regular"}));
        assert_eq!(redeem_body("velvet", 50, "k"), json!({"sku": "velvet", "expectedPoints": 50, "idempotencyKey": "k"}));
        assert_eq!(refund_body("o1", "k"), json!({"orderId": "o1", "idempotencyKey": "k"}));
    }

    #[test]
    fn store_designs_can_be_drawn_without_an_account() {
        for (id, slot, ..) in BUILT_IN {
            let design = built_in(id).expect(id);
            assert_eq!(design.slot, slot);
            assert_eq!(design.frame_style().is_some(), slot == Slot::Frame);
        }
        assert_eq!(built_in("ember"), None);
        assert!(is_premium_style("premium-host") && !is_premium_style("velvet"));
    }

    #[test]
    fn point_amounts_read_as_points() {
        assert_eq!(signed_points(50), "+50 points");
        assert_eq!(signed_points(-75), "\u{2212}75 points");
        assert_eq!(signed_points(0), "no points moved");
        assert_eq!(points_text(1), "1 point");
        let offer = Account::parse(&sample()).unwrap().offer("entry-100").cloned().unwrap();
        assert_eq!(offer.gives(), "One public tournament entry worth 100 play chips, valid for 30 days");
    }
}
