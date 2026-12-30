// Private clubs (`/api/clubs`). Every call needs the bearer token.
//
// Shapes read from the backend source and recorded from staging (release
// fae5a5a6f4ad):
//
// * `GET /clubs` answers `{clubs: [{id, name, description, created, status,
//   state, role}]}`: the caller's memberships that are `active`, `invited`
//   or `pending` (never banned ones), in clubs that are not archived.
//   `status` is `active` or `suspended`.
// * `POST /clubs {name, description}` answers `{id, name, description,
//   role: "owner", joinCode}`; 409 "Club ownership limit reached" at ten
//   owned clubs; 400 `INVALID_CLUB_INPUT`.
// * `POST /clubs/join {code}` asks to join (state `pending`).
// * `GET /clubs/{id}` and `/clubs/{id}/lobby` (the same answer), for active
//   members of an active club only, answer `{id, name, description, status,
//   revision, created, role, state, joinCode?, members: [{playerId,
//   username, role, state, updated, isOnline}], requests?: [{playerId,
//   username, role, state: "invited" | "pending" | "banned", updated}],
//   history?: [{actor, action, target, created}], tables: [...],
//   tournaments: [...], leaderboard: [{playerId, username, handsPlayed,
//   handsWon, cashNet, tournamentsPlayed, tournamentsWon, tournamentPrizes,
//   tournamentNet, netChips}]}`. `joinCode` is sent to managers and the
//   owner, `requests` and `history` to moderators and above. Everyone else,
//   and everyone when the club is suspended or archived, gets 404
//   `CLUB_NOT_FOUND` "Club unavailable".
// * `POST /clubs/{id}/{action}` answers `{id, action, playerId, joinCode?,
//   synchronized}`. `synchronized: false` means the change is committed but
//   an open game did not confirm that it re-read the roster. 400
//   `INVALID_CLUB_INPUT`, 403 `CLUB_FORBIDDEN`, 404 `CLUB_NOT_FOUND` (also
//   "Player unavailable"), 409 `CLUB_CONFLICT` (also "Club roster full" and
//   "Close open games first", which carry no code), 429 `CLUB_RATE_LIMIT`
//   with a retry time (30 changes a minute) and `CLUB_REPORT_LIMIT` (ten
//   reports a rolling day). `report` answers `{id}` only.
use serde::{Deserialize, Deserializer};
use serde_json::{json, Value};

use crate::services::api::{self, Auth};
use crate::types::PokerError;

pub const NAME_MIN: usize = 3;
pub const NAME_MAX: usize = 50;
pub const DESCRIPTION_MAX: usize = 500;
pub const MESSAGE_MIN: usize = 3;
pub const MESSAGE_MAX: usize = 1000;
/// Clubs one player may own at a time.
pub const OWNED_MAX: usize = 10;

/// A member's rank. Each role includes the rights of those below it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub enum ClubRole {
    #[default]
    Member,
    Moderator,
    Manager,
    Owner,
}

impl ClubRole {
    pub fn from_wire(text: &str) -> Self {
        match text.trim().to_ascii_lowercase().as_str() {
            "owner" => ClubRole::Owner,
            "manager" => ClubRole::Manager,
            "moderator" => ClubRole::Moderator,
            _ => ClubRole::Member,
        }
    }

    pub fn wire(self) -> &'static str {
        match self {
            ClubRole::Owner => "owner",
            ClubRole::Manager => "manager",
            ClubRole::Moderator => "moderator",
            ClubRole::Member => "member",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ClubRole::Owner => "Owner",
            ClubRole::Manager => "Manager",
            ClubRole::Moderator => "Moderator",
            ClubRole::Member => "Member",
        }
    }

    /// Managers and the owner create and close the club's games, change its
    /// name, see and rotate the join code and announce.
    pub fn can_host(self) -> bool {
        self >= ClubRole::Manager
    }

    /// Moderators and above invite, approve, reject, remove, ban and unban,
    /// and see requests and history.
    pub fn can_moderate(self) -> bool {
        self >= ClubRole::Moderator
    }

    pub fn is_owner(self) -> bool {
        self == ClubRole::Owner
    }

    /// Whether someone of this role may remove, ban or otherwise change the
    /// membership of someone of role `other`: moderators and managers only
    /// plain members, the owner anyone but themselves.
    pub fn can_change(self, other: ClubRole) -> bool {
        match self {
            ClubRole::Owner => other != ClubRole::Owner,
            ClubRole::Manager | ClubRole::Moderator => other == ClubRole::Member,
            ClubRole::Member => false,
        }
    }
}

fn role_from<'de, D: Deserializer<'de>>(deserializer: D) -> Result<ClubRole, D::Error> {
    Ok(Option::<String>::deserialize(deserializer)?.map(|text| ClubRole::from_wire(&text)).unwrap_or_default())
}

fn text_or_empty<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    Ok(Option::<String>::deserialize(deserializer)?.unwrap_or_default())
}

fn number_or_zero<'de, D: Deserializer<'de>>(deserializer: D) -> Result<f64, D::Error> {
    Ok(Option::<Value>::deserialize(deserializer)?.and_then(|value| value.as_f64()).unwrap_or(0.0))
}

/// One of the caller's memberships, from `GET /api/clubs`.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
pub struct ClubSummary {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default, deserialize_with = "text_or_empty")]
    pub description: String,
    /// Unix milliseconds.
    #[serde(default, deserialize_with = "number_or_zero")]
    pub created: f64,
    /// The club: `active` or `suspended`.
    #[serde(default, deserialize_with = "text_or_empty")]
    pub status: String,
    /// The membership: `active`, `invited` or `pending`.
    #[serde(default, deserialize_with = "text_or_empty")]
    pub state: String,
    #[serde(default, deserialize_with = "role_from")]
    pub role: ClubRole,
}

impl ClubSummary {
    pub fn is_active(&self) -> bool {
        self.state == "active"
    }
    pub fn is_invited(&self) -> bool {
        self.state == "invited"
    }
    pub fn is_pending(&self) -> bool {
        self.state == "pending"
    }
    /// Staff suspended the club: nobody can open it until it is restored.
    pub fn is_suspended(&self) -> bool {
        self.status == "suspended"
    }
}

/// A row of the roster: an active member, or (in `requests`) someone
/// invited, asking to join or banned.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClubMember {
    #[serde(default)]
    pub player_id: String,
    #[serde(default, deserialize_with = "text_or_empty")]
    pub username: String,
    #[serde(default, deserialize_with = "role_from")]
    pub role: ClubRole,
    #[serde(default, deserialize_with = "text_or_empty")]
    pub state: String,
    #[serde(default, deserialize_with = "number_or_zero")]
    pub updated: f64,
    #[serde(default)]
    pub is_online: bool,
}

/// One entry of the club's history, newest first.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
pub struct HistoryEntry {
    /// Player id of whoever acted.
    #[serde(default, deserialize_with = "text_or_empty")]
    pub actor: String,
    #[serde(default, deserialize_with = "text_or_empty")]
    pub action: String,
    /// The player (or, for `open_game`, the table) acted on.
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default, deserialize_with = "number_or_zero")]
    pub created: f64,
}

impl HistoryEntry {
    /// What happened, in words; `who` names the target when there is one.
    pub fn describe(&self, who: Option<&str>) -> String {
        let who = who.unwrap_or("a player");
        match self.action.as_str() {
            "create" => "created the club".to_string(),
            "update" => "changed the name or description".to_string(),
            "rotate-code" => "replaced the join code".to_string(),
            "archive" => "archived the club".to_string(),
            "announce" => "sent an announcement".to_string(),
            "request" => "asked to join".to_string(),
            "accept" => "accepted an invitation".to_string(),
            "decline" => "declined an invitation or withdrew a request".to_string(),
            "leave" => "left the club".to_string(),
            "invite" => format!("invited {}", who),
            "approve" => format!("approved {}", who),
            "reject" => format!("rejected the request of, or withdrew the invitation to, {}", who),
            "remove" => format!("removed {}", who),
            "role" => format!("changed the role of {}", who),
            "ban" => format!("banned {}", who),
            "unban" => format!("lifted the ban on {}", who),
            "transfer" => format!("transferred ownership to {}", who),
            "open_game" => "opened a game".to_string(),
            other => crate::utils::format::field_label(other).to_lowercase(),
        }
    }

    /// Whether `target` is a player (as opposed to a table or nothing).
    pub fn targets_player(&self) -> bool {
        self.target.is_some() && self.action != "open_game" && self.action != "create"
    }
}

/// One row of the club's standings.
#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Standing {
    #[serde(default)]
    pub player_id: String,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default, deserialize_with = "number_or_zero")]
    pub hands_played: f64,
    #[serde(default, deserialize_with = "number_or_zero")]
    pub hands_won: f64,
    #[serde(default, deserialize_with = "number_or_zero")]
    pub cash_net: f64,
    #[serde(default, deserialize_with = "number_or_zero")]
    pub tournaments_played: f64,
    #[serde(default, deserialize_with = "number_or_zero")]
    pub tournaments_won: f64,
    #[serde(default, deserialize_with = "number_or_zero")]
    pub tournament_prizes: f64,
    #[serde(default, deserialize_with = "number_or_zero")]
    pub tournament_net: f64,
    #[serde(default, deserialize_with = "number_or_zero")]
    pub net_chips: f64,
}

impl Standing {
    /// Nothing played in this club yet.
    pub fn is_blank(&self) -> bool {
        self.hands_played == 0.0 && self.tournaments_played == 0.0
    }
}

/// The club as an active member sees it. `tables` and `tournaments` are the
/// server's rows untouched, for the lobby's own types.
#[derive(Clone, PartialEq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClubLobby {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default, deserialize_with = "text_or_empty")]
    pub description: String,
    #[serde(default, deserialize_with = "text_or_empty")]
    pub status: String,
    #[serde(default, deserialize_with = "number_or_zero")]
    pub revision: f64,
    #[serde(default, deserialize_with = "number_or_zero")]
    pub created: f64,
    /// The caller's role.
    #[serde(default, deserialize_with = "role_from")]
    pub role: ClubRole,
    #[serde(default, deserialize_with = "text_or_empty")]
    pub state: String,
    /// A secret, sent to managers and the owner only. Never log it or put
    /// it in a URL.
    #[serde(default)]
    pub join_code: Option<String>,
    #[serde(default)]
    pub members: Vec<ClubMember>,
    /// Invited, pending and banned players (moderators and above).
    #[serde(default)]
    pub requests: Option<Vec<ClubMember>>,
    /// The latest 100 actions, newest first (moderators and above).
    #[serde(default)]
    pub history: Option<Vec<HistoryEntry>>,
    #[serde(default)]
    pub tables: Vec<Value>,
    #[serde(default)]
    pub tournaments: Vec<Value>,
    #[serde(default)]
    pub leaderboard: Vec<Standing>,
}

// Not derived: the join code must not end up in a debug print.
impl std::fmt::Debug for ClubLobby {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ClubLobby")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("role", &self.role)
            .field("members", &self.members.len())
            .finish_non_exhaustive()
    }
}

impl ClubLobby {
    /// A member's name, for history entries and standings.
    pub fn name_of(&self, player_id: &str) -> Option<&str> {
        self.members
            .iter()
            .chain(self.requests.iter().flatten())
            .find(|member| member.player_id == player_id)
            .map(|member| member.username.as_str())
            .filter(|name| !name.is_empty())
    }
}

/// The caller's clubs: active memberships, invitations and pending requests.
pub async fn my_clubs() -> Result<Vec<ClubSummary>, PokerError> {
    let value: Value = api::get("/api/clubs", Auth::Bearer).await?;
    let list = value.get("clubs").cloned().unwrap_or_else(|| Value::Array(Vec::new()));
    serde_json::from_value(list).map_err(PokerError::SerializationError)
}

/// The club with its members, games and standings. Only an active member of
/// an active club gets an answer; see `is_unavailable` for everyone else.
pub async fn club_lobby(id: &str) -> Result<ClubLobby, PokerError> {
    if uuid::Uuid::parse_str(id.trim()).is_err() {
        return Err(PokerError::GameError(UNAVAILABLE.to_string()));
    }
    api::get(&format!("/api/clubs/{}/lobby", id.trim()), Auth::Bearer).await
}

const UNAVAILABLE: &str = "Club unavailable";

/// 404: no such club, or it is not open to the caller (not an active
/// member, banned, or the club is suspended or archived). The server does
/// not say which.
pub fn is_unavailable(error: &PokerError) -> bool {
    api::error_code(error).as_deref() == Some("CLUB_NOT_FOUND")
        || matches!(error, PokerError::GameError(message) if message == UNAVAILABLE)
}

/// 403: the caller's role does not allow this.
pub fn is_forbidden(error: &PokerError) -> bool {
    api::error_code(error).as_deref() == Some("CLUB_FORBIDDEN")
        || matches!(error, PokerError::GameError(message) if message == "Club permission required")
}

/// 409: the club changed, or the action no longer applies. Reload first.
pub fn is_conflict(error: &PokerError) -> bool {
    api::error_code(error).as_deref() == Some("CLUB_CONFLICT")
        || matches!(error, PokerError::GameError(message) if message.starts_with("Club changed or action unavailable"))
}

/// The receipt of a membership or settings change.
#[derive(Clone, PartialEq, Default)]
pub struct Receipt {
    /// False: committed, but an open game has not confirmed the new roster.
    pub synchronized: bool,
    /// The new code after `rotate-code`.
    pub join_code: Option<String>,
}

fn receipt_from(value: &Value) -> Receipt {
    Receipt {
        synchronized: value.get("synchronized").and_then(Value::as_bool).unwrap_or(true),
        join_code: value.get("joinCode").and_then(Value::as_str).map(str::to_string),
    }
}

/// Everything that is a `POST /api/clubs/{id}/{action}`.
#[derive(Clone, PartialEq)]
pub enum ClubAction {
    Accept,
    Decline,
    Leave,
    Report(String),
    Invite(String),
    Approve(String),
    Reject(String),
    Remove(String),
    Ban(String),
    Unban(String),
    Update { name: String, description: String },
    RotateCode,
    Announce(String),
    Role(String, ClubRole),
    Transfer(String),
    Archive,
}

impl ClubAction {
    fn path(&self) -> &'static str {
        match self {
            ClubAction::Accept => "accept",
            ClubAction::Decline => "decline",
            ClubAction::Leave => "leave",
            ClubAction::Report(_) => "report",
            ClubAction::Invite(_) => "invite",
            ClubAction::Approve(_) => "approve",
            ClubAction::Reject(_) => "reject",
            ClubAction::Remove(_) => "remove",
            ClubAction::Ban(_) => "ban",
            ClubAction::Unban(_) => "unban",
            ClubAction::Update { .. } => "update",
            ClubAction::RotateCode => "rotate-code",
            ClubAction::Announce(_) => "announce",
            ClubAction::Role(..) => "role",
            ClubAction::Transfer(_) => "transfer",
            ClubAction::Archive => "archive",
        }
    }

    fn body(&self) -> Value {
        match self {
            ClubAction::Accept | ClubAction::Decline | ClubAction::Leave | ClubAction::RotateCode | ClubAction::Archive => json!({}),
            ClubAction::Report(message) | ClubAction::Announce(message) => json!({ "message": message.trim() }),
            ClubAction::Invite(player)
            | ClubAction::Approve(player)
            | ClubAction::Reject(player)
            | ClubAction::Remove(player)
            | ClubAction::Ban(player)
            | ClubAction::Unban(player)
            | ClubAction::Transfer(player) => json!({ "playerId": player }),
            ClubAction::Update { name, description } => json!({ "name": name.trim(), "description": description.trim() }),
            ClubAction::Role(player, role) => json!({ "playerId": player, "role": role.wire() }),
        }
    }
}

pub async fn act(club_id: &str, action: &ClubAction) -> Result<Receipt, PokerError> {
    let value: Value = api::post(&format!("/api/clubs/{}/{}", club_id, action.path()), &action.body(), Auth::Bearer).await?;
    Ok(receipt_from(&value))
}

/// A new club; the creator becomes its owner. Answers the club's id.
pub async fn create_club(name: &str, description: &str) -> Result<String, PokerError> {
    let body = json!({ "name": name.trim(), "description": description.trim() });
    let value: Value = api::post("/api/clubs", &body, Auth::Bearer).await?;
    value
        .get("id")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| PokerError::GameError("The server did not return the new club".to_string()))
}

/// Ask to join the club a code belongs to. The request stays pending until
/// a moderator approves it. Answers the club's id.
pub async fn join_by_code(code: &str) -> Result<String, PokerError> {
    let value: Value = api::post("/api/clubs/join", &json!({ "code": code }), Auth::Bearer).await?;
    Ok(value.get("id").and_then(Value::as_str).unwrap_or_default().to_string())
}

/// A join code as typed or pasted: a UUID, returned lower-cased.
pub fn parse_code(text: &str) -> Result<String, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("Paste the join code".to_string());
    }
    uuid::Uuid::parse_str(text)
        .map(|code| code.hyphenated().to_string())
        .map_err(|_| "A join code looks like 123e4567-e89b-12d3-a456-426614174000. Paste it exactly as you received it".to_string())
}

pub fn validate_name(name: &str) -> Result<(), String> {
    match name.trim().chars().count() {
        0 => Err("Enter a name for the club".to_string()),
        length if length < NAME_MIN => Err(format!("The name needs at least {} characters", NAME_MIN)),
        length if length > NAME_MAX => Err(format!("The name can be at most {} characters", NAME_MAX)),
        _ => Ok(()),
    }
}

pub fn validate_description(description: &str) -> Result<(), String> {
    if description.trim().chars().count() > DESCRIPTION_MAX {
        Err(format!("The description can be at most {} characters", DESCRIPTION_MAX))
    } else {
        Ok(())
    }
}

/// An announcement or a report: 3 to 1,000 characters.
pub fn validate_message(message: &str) -> Result<(), String> {
    match message.trim().chars().count() {
        0 => Err("Write a message".to_string()),
        length if length < MESSAGE_MIN => Err(format!("The message needs at least {} characters", MESSAGE_MIN)),
        length if length > MESSAGE_MAX => Err("The message can be at most 1,000 characters".to_string()),
        _ => Ok(()),
    }
}

/// What to tell the player when a club call fails.
pub fn failure_text(error: &PokerError) -> String {
    let code = api::error_code(error);
    let message = match error {
        PokerError::NetworkError(_) => return crate::components::auth::NETWORK_DOWN_MESSAGE.to_string(),
        PokerError::GameError(message) | PokerError::AuthenticationError(message) => message.as_str(),
        _ => return "The server sent a reply this page did not understand. Please try again.".to_string(),
    };
    if let Some(text) = crate::components::lobby::lobby_data::coded_refusal(error) {
        return text;
    }
    match code.as_deref() {
        Some("CLUB_REPORT_LIMIT") => {
            return "You have sent 10 club reports in the last 24 hours, which is the limit. Try again tomorrow.".to_string()
        }
        Some("CLUB_RATE_LIMIT") => {
            return match api::retry_after_seconds(error) {
                Some(seconds) => format!(
                    "Too many club changes in a minute (the limit is 30). Try again in {} second{}.",
                    seconds,
                    if seconds == 1 { "" } else { "s" }
                ),
                None => "Too many club changes in a minute (the limit is 30). Wait a moment and try again.".to_string(),
            }
        }
        Some("CLUB_FORBIDDEN") => return "Your role in this club does not allow that.".to_string(),
        Some("CLUB_NOT_FOUND") => {
            return "This club is not available to you. It may have been archived or suspended, or you are no longer a member.".to_string()
        }
        Some("CLUB_CONFLICT") => {
            return "That no longer applies: the club changed in the meantime. It has been reloaded; check and try again.".to_string()
        }
        Some("CLUB_OWNERSHIP_LIMIT") => {
            return format!("You already own {} clubs, which is the limit. Archive or transfer one first.", OWNED_MAX)
        }
        Some("CLUB_GAMES_OPEN") => {
            return "Close every game of the club first. A club with an open table or tournament cannot be archived.".to_string()
        }
        Some("CLUB_ROSTER_FULL") => {
            return "This club's roster is full (100 people, counting invitations, requests and bans).".to_string()
        }
        Some("INVALID_CLUB_INPUT") => return "The server did not accept that. Check what you entered.".to_string(),
        _ => {}
    }
    // Answers without a code (an older server): the same wording by message.
    match message {
        "Club ownership limit reached" => format!("You already own {} clubs, which is the limit. Archive or transfer one first.", OWNED_MAX),
        "Club roster full" => "This club's roster is full (100 people, counting invitations, requests and bans).".to_string(),
        "Close open games first" => "Close every game of the club first. A club with an open table or tournament cannot be archived.".to_string(),
        "Player unavailable" => "That player cannot be invited (no such player, or one of you has blocked the other).".to_string(),
        "Club permission required" => "Your role in this club does not allow that.".to_string(),
        other => other.to_string(),
    }
}

/// A player found by `/api/players/search`: `(id, username)`.
pub async fn search_players(query: &str) -> Result<Vec<(String, String)>, PokerError> {
    let encoded: String = js_sys::encode_uri_component(query.trim()).into();
    let data: Value = api::get(&format!("/api/players/search?q={}&limit=10", encoded), Auth::Bearer).await?;
    Ok(data
        .get("players")
        .and_then(Value::as_array)
        .map(|players| {
            players
                .iter()
                .filter_map(|player| {
                    Some((player.get("playerId")?.as_str()?.to_string(), player.get("username")?.as_str()?.to_string()))
                })
                .collect()
        })
        .unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roles_include_the_rights_below_them() {
        use ClubRole::*;
        assert_eq!([Owner, Manager, Moderator, Member].map(ClubRole::can_host), [true, true, false, false]);
        assert_eq!([Owner, Manager, Moderator, Member].map(ClubRole::can_moderate), [true, true, true, false]);
        assert!(Owner.is_owner() && !Manager.is_owner());
        for role in [Owner, Manager, Moderator, Member] {
            assert_eq!(ClubRole::from_wire(role.wire()), role);
        }
        assert_eq!(ClubRole::from_wire("MANAGER"), Manager);
        assert_eq!(ClubRole::from_wire("something new"), Member);
        // Only the owner changes a manager's or moderator's membership.
        assert!(Owner.can_change(Manager) && Owner.can_change(Moderator) && Owner.can_change(Member) && !Owner.can_change(Owner));
        assert!(Manager.can_change(Member) && !Manager.can_change(Moderator) && !Manager.can_change(Manager) && !Manager.can_change(Owner));
        assert!(Moderator.can_change(Member) && !Moderator.can_change(Moderator));
        assert!(!Member.can_change(Member));
    }

    #[test]
    fn reads_my_clubs() {
        let clubs: Vec<ClubSummary> = serde_json::from_value(json!([
            {"id":"c1","name":"pt Friday","description":"Weekly","created":1798488327288i64,"status":"active","state":"active","role":"owner"},
            {"id":"c2","name":"pt Other","description":"","created":1798488327288i64,"status":"suspended","state":"invited","role":"member"},
            {"id":"c3","name":"pt Third","description":null,"created":1798488327288i64,"status":"active","state":"pending","role":"member"}
        ])).unwrap();
        assert!(clubs[0].is_active() && clubs[0].role == ClubRole::Owner && !clubs[0].is_suspended());
        assert!(clubs[1].is_invited() && clubs[1].is_suspended());
        assert!(clubs[2].is_pending() && clubs[2].description.is_empty());
    }

    #[test]
    fn reads_the_club_as_an_owner_and_as_a_member() {
        let owner: ClubLobby = serde_json::from_value(json!({
            "id":"c1","name":"pt Friday","description":"Weekly","status":"active","revision":7,"created":1798488327288i64,
            "role":"owner","state":"active","joinCode":"123e4567-e89b-12d3-a456-426614174000",
            "members":[{"playerId":"p1","username":"pt_a","role":"owner","state":"active","updated":1,"isOnline":true},
                       {"playerId":"p2","username":"pt_b","role":"moderator","state":"active","updated":2,"isOnline":false}],
            "requests":[{"playerId":"p3","username":"pt_c","role":"member","state":"pending","updated":3},
                        {"playerId":"p4","username":"pt_d","role":"member","state":"banned","updated":4}],
            "history":[{"actor":"p1","action":"ban","target":"p4","created":5},{"actor":"p1","action":"create","target":null,"created":1}],
            "tables":[{"id":"t1","name":"pt table","players":0}],
            "tournaments":[{"id":"e1"}],
            "leaderboard":[{"playerId":"p1","handsPlayed":3,"handsWon":2,"cashNet":40,"tournamentsPlayed":0,"tournamentsWon":0,
                "tournamentPrizes":0,"tournamentNet":0,"netChips":40,"username":"pt_a"},
                {"playerId":"p2","handsPlayed":0,"handsWon":0,"cashNet":0,"tournamentsPlayed":0,"tournamentsWon":null,
                "tournamentPrizes":0,"tournamentNet":0,"netChips":0,"username":"pt_b"}]
        })).unwrap();
        assert!(owner.role.is_owner() && owner.join_code.is_some());
        assert!(owner.members[0].is_online && owner.members[1].role == ClubRole::Moderator);
        assert_eq!(owner.requests.as_ref().unwrap()[1].state, "banned");
        assert_eq!(owner.name_of("p4"), Some("pt_d"));
        assert_eq!(owner.name_of("nobody"), None);
        let history = owner.history.as_ref().unwrap();
        assert_eq!(history[0].describe(owner.name_of("p4")), "banned pt_d");
        assert!(history[0].targets_player() && !history[1].targets_player());
        assert_eq!(history[1].describe(None), "created the club");
        assert_eq!((owner.tables.len(), owner.tournaments.len()), (1, 1));
        assert_eq!(owner.leaderboard[0].net_chips, 40.0);
        assert!(owner.leaderboard[1].is_blank() && !owner.leaderboard[0].is_blank());
        // The code never appears in a debug print.
        assert!(!format!("{:?}", owner).contains("123e4567"));

        let member: ClubLobby = serde_json::from_value(json!({"id":"c1","name":"pt Friday","description":"","status":"active",
            "revision":7,"created":1,"role":"member","state":"active","members":[],"tables":[],"tournaments":[],"leaderboard":[]})).unwrap();
        assert!(member.join_code.is_none() && member.requests.is_none() && member.history.is_none());
        assert!(!member.role.can_moderate());
    }

    #[test]
    fn builds_action_requests() {
        assert_eq!(ClubAction::Leave.body(), json!({}));
        assert_eq!(ClubAction::RotateCode.path(), "rotate-code");
        assert_eq!(ClubAction::Report("  hello there ".into()).body(), json!({"message": "hello there"}));
        assert_eq!(ClubAction::Ban("p".into()).body(), json!({"playerId": "p"}));
        assert_eq!(ClubAction::Role("p".into(), ClubRole::Moderator).body(), json!({"playerId": "p", "role": "moderator"}));
        assert_eq!(
            ClubAction::Update { name: " pt Club ".into(), description: "".into() }.body(),
            json!({"name": "pt Club", "description": ""})
        );
        let receipt = receipt_from(&json!({"id":"c","action":"remove","playerId":"p","synchronized":false}));
        assert!(!receipt.synchronized && receipt.join_code.is_none());
        let receipt = receipt_from(&json!({"id":"c","action":"rotate-code","playerId":null,"joinCode":"n","synchronized":true}));
        assert!(receipt.synchronized && receipt.join_code.as_deref() == Some("n"));
        assert!(receipt_from(&json!({"id": "report"})).synchronized);
    }

    #[test]
    fn checks_what_is_typed() {
        assert!(validate_name("ab").is_err() && validate_name("abc").is_ok() && validate_name(&"x".repeat(51)).is_err());
        assert!(validate_description(&"x".repeat(500)).is_ok() && validate_description(&"x".repeat(501)).is_err());
        assert!(validate_message("hi").is_err() && validate_message("hey").is_ok() && validate_message(&"x".repeat(1001)).is_err());
        assert_eq!(parse_code(" 123E4567-e89b-12d3-a456-426614174000 ").unwrap(), "123e4567-e89b-12d3-a456-426614174000");
        assert!(parse_code("").is_err() && parse_code("friday-poker").is_err());
    }

    #[test]
    fn words_refusals() {
        let game = |text: &str| PokerError::GameError(text.to_string());
        assert!(is_unavailable(&game("Club unavailable")) && !is_unavailable(&game("Club roster full")));
        assert!(is_conflict(&game("Club changed or action unavailable. Refresh the club.")));
        assert!(is_forbidden(&game("Club permission required")));
        assert!(failure_text(&game("Club ownership limit reached")).contains("already own 10 clubs"));
        assert!(failure_text(&game("Close open games first")).contains("Close every game"));
        assert_eq!(failure_text(&game("Something new")), "Something new");
    }
}
