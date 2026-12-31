// Core types and data structures for PrimoPoker client
use serde::{Deserialize, Serialize};
use yew_router::prelude::*;
use uuid::Uuid;
use chrono::{DateTime, Utc};

// Router configuration
#[derive(Clone, Routable, PartialEq)]
pub enum AppRoute {
    #[at("/")]
    Home,
    #[at("/login")]
    Login,
    #[at("/register")]
    Register,
    #[at("/lobby")]
    Lobby,
    #[at("/game/:room_id")]
    Game { room_id: String },
    #[at("/tournaments")]
    Tournaments,
    #[at("/tournaments/:id")]
    Tournament { id: String },
    #[at("/hands")]
    Hands,
    #[at("/hands/:game_id")]
    Hand { game_id: String },
    /// Private replay of a hand the signed-in player was dealt into. The
    /// address carries the game id and nothing else about the hand.
    #[at("/hands/:id/replay")]
    HandReplay { id: String },
    #[at("/profile")]
    Profile,
    #[at("/notifications")]
    Notifications,
    /// The signed-in player's clubs, invitations and requests.
    #[at("/clubs")]
    Clubs,
    /// One private club (members only).
    #[at("/clubs/:id")]
    Club { id: String },
    /// Friend groups, home games and club competitions.
    #[at("/community")]
    Community,
    /// The signed-in player's level, experience, badges and showcase.
    #[at("/progress")]
    Progress,
    /// Daily, weekly and seasonal challenges, stars and rewards.
    #[at("/challenges")]
    Challenges,
    /// The signed-in player's advanced statistics; the filters are in the
    /// query string.
    #[at("/statistics")]
    Statistics,
    /// The signed-in player's support cases.
    #[at("/support")]
    Support,
    /// New case form. Query: `kind=support|report|appeal`, `player=<uuid>`,
    /// `name=<username>`, `game=<uuid>` (all optional).
    #[at("/support/new")]
    SupportNew,
    #[at("/feedback")]
    Feedback,
    /// The private activity board: calendar, weekly goal, recaps.
    #[at("/activity")]
    Activity,
    /// Competitive rankings by season.
    #[at("/rankings")]
    Rankings,
    /// Invite friends: the player's referral code, links, offers and reward.
    #[at("/invite")]
    Invite,
    /// The rewards store: points, offers, items and refunds.
    #[at("/store")]
    Store,
    /// One case with its thread.
    #[at("/support/:id")]
    SupportCase { id: String },
    /// Appeal without signing in, for a suspended or banned player.
    #[at("/appeal")]
    Appeal,
    #[at("/forgot-password")]
    ForgotPassword,
    #[at("/reset-password")]
    ResetPassword,
    #[at("/rules")]
    Rules,
    #[at("/help")]
    Help,
    /// Component gallery for development; not linked from the navigation.
    #[at("/demo")]
    Demo,
    #[not_found]
    #[at("/404")]
    NotFound,
}

// User-related types
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct User {
    pub id: Uuid,
    pub username: String,
    pub email: String,
    pub display_name: String,
    pub avatar_url: Option<String>,
    pub chips: i64,
    pub balance: i64, // Additional balance field for modal
    /// Whether `chips`/`balance` came from the wallet service. Until the
    /// wallet has been read they hold the chip count of the player record,
    /// which is not the bankroll.
    #[serde(default)]
    pub wallet_known: bool,
    pub level: i32,
    pub experience: i64,
    pub created_at: DateTime<Utc>,
    pub last_active: DateTime<Utc>,
}

// Game-related types
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum GameType {
    TexasHoldem,
    Omaha,
    OmahaHiLo,
    SevenCardStud,
}

impl Default for GameType {
    fn default() -> Self {
        GameType::TexasHoldem
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoomConfig {
    pub name: String,
    pub game_type: GameType,
    pub max_players: u8,
    pub small_blind: i64,
    pub big_blind: i64,
    pub min_buy_in: i64,
    pub max_buy_in: i64,
    pub is_private: bool,
    pub password: Option<String>,
}

// Lobby and room types
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct GameRoom {
    pub id: String,
    pub name: String,
    pub game_type: GameType,
    pub current_players: u8,
    pub max_players: u8,
    pub small_blind: i64,
    pub big_blind: i64,
    pub min_buy_in: i64,
    pub max_buy_in: i64,
    pub is_private: bool,
    pub is_active: bool,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RoomFilter {
    pub min_stakes: Option<i64>,
    pub max_stakes: Option<i64>,
    pub max_players_filter: Option<u8>,
    pub game_types: Vec<GameType>,
    pub show_full_rooms: bool,
    pub show_empty_rooms: bool,
}

// Error types
#[derive(Debug, thiserror::Error)]
pub enum PokerError {
    #[error("Network error: {0}")]
    NetworkError(String),
    
    #[error("Authentication error: {0}")]
    AuthenticationError(String),
    
    #[error("Game error: {0}")]
    GameError(String),
    
    #[error("Serialization error: {0}")]
    SerializationError(#[from] serde_json::Error),
    
    #[error("WebSocket error: {0}")]
    WebSocketError(String),
    
    #[error("Unknown error: {0}")]
    Unknown(String),
}

impl From<PokerError> for String {
    fn from(error: PokerError) -> Self {
        error.to_string()
    }
}
