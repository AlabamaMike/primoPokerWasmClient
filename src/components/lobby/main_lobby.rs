use yew::prelude::*;
use yew_router::prelude::*;
use web_sys::HtmlInputElement;
use chrono::Utc;
use uuid::Uuid;

use crate::services::{auth_service, table_service};
use crate::types::{User, GameRoom, RoomConfig, RoomFilter, GameType, AppRoute, PlayerStats, PlayerStatus, PokerError};
use super::{RoomFilters, RoomCard, PlayerSidebar, PlayerProfileModal};

#[derive(Clone, Default)]
pub struct CreateRoomForm {
    pub name: String,
    pub game_type: GameType,
    pub max_players: u8,
    pub small_blind: i64,
    pub big_blind: i64,
    pub min_buy_in: i64,
    pub max_buy_in: i64,
    pub is_private: bool,
    pub password: String,
}

pub struct LobbyPage {
    user: Option<User>,
    available_rooms: Vec<GameRoom>,
    filtered_rooms: Vec<GameRoom>,
    loading: bool,
    websocket_connected: bool,
    filter_criteria: RoomFilter,
    show_create_room_modal: bool,
    error_message: Option<String>,
    create_room_form: CreateRoomForm,
    sidebar_collapsed: bool,
    // Player Profile Modal state
    show_player_profile: bool,
    selected_player: Option<User>,
    selected_player_stats: Option<PlayerStats>,
    is_selected_player_friend: bool,
    // Backend state
    rooms_loading: bool,
    creating_room: bool,
    join_table_id: String,
}

pub enum LobbyMsg {
    LoadUserData,
    UserDataLoaded(User),
    RoomsUpdated(Vec<GameRoom>),
    RoomsLoadFailed(String),
    RoomCreated(GameRoom),
    RoomCreateFailed(String),
    UserRefreshed(User),
    SessionExpired,
    UpdateJoinTableId(String),
    JoinById,
    WebSocketConnected,
    WebSocketDisconnected,
    UpdateFilter(RoomFilter),
    ResetFilters,
    UpdateFilterGameType(GameType),
    UpdateFilterStakes(Option<i64>, Option<i64>),
    UpdateFilterPlayers(Option<u8>),
    ToggleEmptyRooms,
    ToggleFullRooms,
    JoinRoom(String),
    ShowCreateRoomModal,
    HideCreateRoomModal,
    UpdateCreateRoomForm(String, String), // field_name, value
    CreateRoom,
    RefreshRooms,
    QuickJoin,
    Error(String),
    ClearError,
    ToggleSidebar,
    SelectPlayer(String),
    // Player Profile Modal messages
    ShowPlayerProfile(String), // player_id
    HidePlayerProfile,
    AddFriend(String),
    RemoveFriend(String),
    SendMessage(String),
    InviteToGame(String),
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

        Self {
            user: None,
            available_rooms: Vec::new(),
            filtered_rooms: Vec::new(),
            loading: true,
            websocket_connected: false,
            filter_criteria: RoomFilter {
                min_stakes: None,
                max_stakes: None,
                max_players_filter: None,
                game_types: vec![GameType::TexasHoldem], // Default filter
                show_full_rooms: true,
                show_empty_rooms: true,
            },
            show_create_room_modal: false,
            error_message: None,
            create_room_form: CreateRoomForm {
                name: String::new(),
                game_type: GameType::TexasHoldem,
                max_players: 6,
                small_blind: 10,
                big_blind: 20,
                min_buy_in: 1000,
                max_buy_in: 10000,
                is_private: false,
                password: String::new(),
            },
            sidebar_collapsed: false,
            // Player Profile Modal state
            show_player_profile: false,
            selected_player: None,
            selected_player_stats: None,
            is_selected_player_friend: false,
            rooms_loading: false,
            creating_room: false,
            join_table_id: String::new(),
        }
    }

    fn update(&mut self, ctx: &Context<Self>, msg: Self::Message) -> bool {
        match msg {
            LobbyMsg::LoadUserData => {
                if let Some(user) = auth_service::stored_user() {
                    ctx.link().send_message(LobbyMsg::UserDataLoaded(user));
                }
                false
            }
            LobbyMsg::UserDataLoaded(user) => {
                self.user = Some(user);
                self.loading = false;
                
                self.fetch_rooms(ctx);

                // Confirm the session with the backend and pick up the
                // current bankroll; an expired session returns to login.
                let link = ctx.link().clone();
                wasm_bindgen_futures::spawn_local(async move {
                    match auth_service::refresh_stored_user().await {
                        Ok(user) => link.send_message(LobbyMsg::UserRefreshed(user)),
                        Err(PokerError::AuthenticationError(_)) => {
                            link.send_message(LobbyMsg::SessionExpired)
                        }
                        Err(_) => {}
                    }
                });

                // The backend has no lobby socket; the indicator reflects
                // whether the API answers its health check.
                let link = ctx.link().clone();
                wasm_bindgen_futures::spawn_local(async move {
                    if table_service::server_reachable().await {
                        link.send_message(LobbyMsg::WebSocketConnected);
                    } else {
                        link.send_message(LobbyMsg::WebSocketDisconnected);
                    }
                });
                true
            }
            LobbyMsg::RoomsUpdated(rooms) => {
                self.rooms_loading = false;
                self.available_rooms = rooms;
                self.apply_filters();
                true
            }
            LobbyMsg::RoomsLoadFailed(error) => {
                self.rooms_loading = false;
                self.error_message = Some(format!("Could not load tables: {}", error));
                true
            }
            LobbyMsg::RoomCreated(room) => {
                self.creating_room = false;
                self.show_create_room_modal = false;
                self.reset_create_room_form();
                let navigator = ctx.link().navigator().unwrap();
                navigator.push(&AppRoute::Game { room_id: room.id });
                true
            }
            LobbyMsg::RoomCreateFailed(error) => {
                self.creating_room = false;
                self.error_message = Some(format!("Could not create room: {}", error));
                true
            }
            LobbyMsg::UserRefreshed(user) => {
                self.user = Some(user);
                true
            }
            LobbyMsg::SessionExpired => {
                crate::services::api::clear_session();
                if let Some(navigator) = ctx.link().navigator() {
                    navigator.push(&AppRoute::Login);
                }
                false
            }
            LobbyMsg::UpdateJoinTableId(value) => {
                self.join_table_id = value;
                true
            }
            LobbyMsg::JoinById => {
                // Accept a bare table id or a pasted /game/<id> link.
                let table_id = self
                    .join_table_id
                    .trim()
                    .trim_end_matches('/')
                    .rsplit('/')
                    .next()
                    .unwrap_or_default()
                    .to_string();
                if table_id.is_empty() {
                    self.error_message = Some("Enter a table ID to join".to_string());
                    return true;
                }
                ctx.link().send_message(LobbyMsg::JoinRoom(table_id));
                false
            }
            LobbyMsg::WebSocketConnected => {
                self.websocket_connected = true;
                self.error_message = None;
                true
            }
            LobbyMsg::WebSocketDisconnected => {
                self.websocket_connected = false;
                self.error_message = Some("Connection lost. Attempting to reconnect...".to_string());
                true
            }
            LobbyMsg::UpdateFilter(new_filter) => {
                self.filter_criteria = new_filter;
                self.apply_filters();
                true
            }
            LobbyMsg::ResetFilters => {
                self.filter_criteria = RoomFilter {
                    min_stakes: None,
                    max_stakes: None,
                    max_players_filter: None,
                    game_types: vec![GameType::TexasHoldem],
                    show_full_rooms: true,
                    show_empty_rooms: true,
                };
                self.apply_filters();
                true
            }
            LobbyMsg::UpdateFilterGameType(game_type) => {
                self.filter_criteria.game_types = vec![game_type];
                self.apply_filters();
                true
            }
            LobbyMsg::UpdateFilterStakes(min_stakes, max_stakes) => {
                self.filter_criteria.min_stakes = min_stakes;
                self.filter_criteria.max_stakes = max_stakes;
                self.apply_filters();
                true
            }
            LobbyMsg::UpdateFilterPlayers(max_players) => {
                self.filter_criteria.max_players_filter = max_players;
                self.apply_filters();
                true
            }
            LobbyMsg::ToggleEmptyRooms => {
                self.filter_criteria.show_empty_rooms = !self.filter_criteria.show_empty_rooms;
                self.apply_filters();
                true
            }
            LobbyMsg::ToggleFullRooms => {
                self.filter_criteria.show_full_rooms = !self.filter_criteria.show_full_rooms;
                self.apply_filters();
                true
            }
            LobbyMsg::JoinRoom(room_id) => {
                // The game page handles buy-in and seating.
                table_service::remember_table(&room_id);
                let navigator = ctx.link().navigator().unwrap();
                navigator.push(&AppRoute::Game { room_id });
                false
            }
            LobbyMsg::ShowCreateRoomModal => {
                self.show_create_room_modal = true;
                true
            }
            LobbyMsg::HideCreateRoomModal => {
                self.show_create_room_modal = false;
                // Reset form when closing
                self.create_room_form = CreateRoomForm::default();
                self.create_room_form.game_type = GameType::TexasHoldem;
                self.create_room_form.max_players = 6;
                self.create_room_form.small_blind = 10;
                self.create_room_form.big_blind = 20;
                self.create_room_form.min_buy_in = 1000;
                self.create_room_form.max_buy_in = 10000;
                true
            }
            LobbyMsg::UpdateCreateRoomForm(field, value) => {
                match field.as_str() {
                    "name" => self.create_room_form.name = value,
                    "game_type" => {
                        self.create_room_form.game_type = match value.as_str() {
                            "texas_holdem" => GameType::TexasHoldem,
                            "omaha" => GameType::Omaha,
                            "seven_card_stud" => GameType::SevenCardStud,
                            _ => GameType::TexasHoldem,
                        };
                    }
                    "max_players" => {
                        if let Ok(players) = value.parse::<u8>() {
                            self.create_room_form.max_players = players;
                        }
                    }
                    "small_blind" => {
                        if let Ok(blind) = value.parse::<i64>() {
                            self.create_room_form.small_blind = blind;
                        }
                    }
                    "big_blind" => {
                        if let Ok(blind) = value.parse::<i64>() {
                            self.create_room_form.big_blind = blind;
                        }
                    }
                    "min_buy_in" => {
                        if let Ok(buy_in) = value.parse::<i64>() {
                            self.create_room_form.min_buy_in = buy_in;
                        }
                    }
                    "max_buy_in" => {
                        if let Ok(buy_in) = value.parse::<i64>() {
                            self.create_room_form.max_buy_in = buy_in;
                        }
                    }
                    "is_private" => {
                        self.create_room_form.is_private = value == "true";
                    }
                    "password" => self.create_room_form.password = value,
                    _ => {}
                }
                true
            }
            LobbyMsg::CreateRoom => {
                // Validate form
                if self.create_room_form.name.trim().is_empty() {
                    self.error_message = Some("Room name is required".to_string());
                    return true;
                }
                if self.create_room_form.small_blind >= self.create_room_form.big_blind {
                    self.error_message = Some("Big blind must be larger than small blind".to_string());
                    return true;
                }
                if self.create_room_form.min_buy_in >= self.create_room_form.max_buy_in {
                    self.error_message = Some("Max buy-in must be larger than min buy-in".to_string());
                    return true;
                }

                if self.creating_room {
                    return false;
                }
                self.creating_room = true;
                self.error_message = None;

                let form = &self.create_room_form;
                let config = RoomConfig {
                    name: form.name.clone(),
                    game_type: form.game_type.clone(),
                    max_players: form.max_players,
                    small_blind: form.small_blind,
                    big_blind: form.big_blind,
                    min_buy_in: form.min_buy_in,
                    max_buy_in: form.max_buy_in,
                    is_private: form.is_private,
                    password: Some(form.password.clone()),
                };
                let link = ctx.link().clone();
                wasm_bindgen_futures::spawn_local(async move {
                    match table_service::create_room(&config).await {
                        Ok(room) => link.send_message(LobbyMsg::RoomCreated(room)),
                        Err(error) => link.send_message(LobbyMsg::RoomCreateFailed(error_text(error))),
                    }
                });
                true
            }
            LobbyMsg::RefreshRooms => {
                self.fetch_rooms(ctx);
                true
            }
            LobbyMsg::QuickJoin => {
                // Find first available room
                if let Some(room) = self.filtered_rooms.iter().find(|r| r.current_players < r.max_players) {
                    ctx.link().send_message(LobbyMsg::JoinRoom(room.id.clone()));
                } else {
                    self.error_message = Some("No available rooms for quick join".to_string());
                }
                true
            }
            LobbyMsg::Error(error) => {
                self.error_message = Some(error);
                true
            }
            LobbyMsg::ClearError => {
                self.error_message = None;
                true
            }
            LobbyMsg::ToggleSidebar => {
                self.sidebar_collapsed = !self.sidebar_collapsed;
                true
            }
            LobbyMsg::SelectPlayer(player_id) => {
                // Show player profile instead of just logging
                ctx.link().send_message(LobbyMsg::ShowPlayerProfile(player_id));
                false
            }
            LobbyMsg::ShowPlayerProfile(player_id) => {
                // Create mock player data - in real app this would be an API call
                let mock_player = User {
                    id: Uuid::new_v4(), // Generate a proper UUID
                    username: format!("player_{}", &player_id[..6]),
                    display_name: format!("Player {}", &player_id[..6].to_uppercase()),
                    email: format!("{}@example.com", &player_id[..6]),
                    chips: 10000,
                    balance: 15000,
                    level: 5,
                    experience: 2500,
                    avatar_url: None,
                    created_at: Utc::now() - chrono::Duration::days(180),
                    last_active: Utc::now() - chrono::Duration::hours(2),
                    status: Some(PlayerStatus::Online),
                };

                let mock_stats = PlayerStats {
                    games_played: 243,
                    games_won: 145,
                    games_lost: 98,
                    total_winnings: 12500,
                    biggest_win: 2500,
                    win_rate: 59.7,
                    avg_session_length: 120,
                    average_pot_size: 450.0,
                    bluff_frequency: 23.5,
                    fold_percentage: 45.2,
                    all_in_frequency: 8.7,
                };

                self.selected_player = Some(mock_player);
                self.selected_player_stats = Some(mock_stats);
                self.is_selected_player_friend = false; // TODO: Check actual friend status
                self.show_player_profile = true;
                true
            }
            LobbyMsg::HidePlayerProfile => {
                self.show_player_profile = false;
                self.selected_player = None;
                self.selected_player_stats = None;
                true
            }
            LobbyMsg::AddFriend(player_id) => {
                // TODO: API call to add friend
                web_sys::console::log_1(&format!("Adding friend: {}", player_id).into());
                self.is_selected_player_friend = true;
                true
            }
            LobbyMsg::RemoveFriend(player_id) => {
                // TODO: API call to remove friend
                web_sys::console::log_1(&format!("Removing friend: {}", player_id).into());
                self.is_selected_player_friend = false;
                true
            }
            LobbyMsg::SendMessage(player_id) => {
                // TODO: Open chat/message interface
                web_sys::console::log_1(&format!("Sending message to: {}", player_id).into());
                false
            }
            LobbyMsg::InviteToGame(player_id) => {
                // TODO: Send game invitation
                web_sys::console::log_1(&format!("Inviting player to game: {}", player_id).into());
                false
            }
        }
    }

    fn view(&self, ctx: &Context<Self>) -> Html {
        let link = ctx.link();

        if self.loading {
            return html! {
                <div class="lobby-loading">
                    <div class="loading-spinner"></div>
                    <p>{"Loading lobby..."}</p>
                </div>
            };
        }

        let user = match &self.user {
            Some(user) => user,
            None => return html! { <div>{"Error: User not found"}</div> }
        };

        let on_join_room = link.callback(|room_id: String| LobbyMsg::JoinRoom(room_id));
        let on_show_create_modal = link.callback(|_| LobbyMsg::ShowCreateRoomModal);
        let on_hide_create_modal = link.callback(|_| LobbyMsg::HideCreateRoomModal);
        let on_clear_error = link.callback(|_| LobbyMsg::ClearError);
        let on_refresh_rooms = link.callback(|_| LobbyMsg::RefreshRooms);
        let on_quick_join = link.callback(|_| LobbyMsg::QuickJoin);
        let on_join_by_id = link.callback(|e: SubmitEvent| {
            e.prevent_default();
            LobbyMsg::JoinById
        });
        let on_join_id_input = link.callback(|e: InputEvent| {
            let input: HtmlInputElement = e.target_unchecked_into();
            LobbyMsg::UpdateJoinTableId(input.value())
        });
        let on_create_room = link.callback(|_| LobbyMsg::CreateRoom);
        
        // Filter callbacks
        let on_game_type_change = link.callback(|e: Event| {
            let select: HtmlInputElement = e.target_unchecked_into();
            let game_type = match select.value().as_str() {
                "texas_holdem" => GameType::TexasHoldem,
                "omaha" => GameType::Omaha,
                "seven_card_stud" => GameType::SevenCardStud,
                _ => GameType::TexasHoldem,
            };
            LobbyMsg::UpdateFilterGameType(game_type)
        });
        
        let on_toggle_empty = link.callback(|_: MouseEvent| LobbyMsg::ToggleEmptyRooms);
        let on_toggle_full = link.callback(|_: MouseEvent| LobbyMsg::ToggleFullRooms);
        
        // Create room form callbacks
        let on_form_input = link.callback(|(field, value): (String, String)| {
            LobbyMsg::UpdateCreateRoomForm(field, value)
        });

        html! {
            <div class="lobby-container">
                // Header Section
                <div class="lobby-header">
                    <div class="user-info">
                        <div class="user-avatar">
                            if let Some(ref avatar_url) = user.avatar_url {
                                <img src={avatar_url.clone()} alt="Avatar" />
                            } else {
                                <div class="default-avatar">{user.display_name.chars().next().unwrap_or('?')}</div>
                            }
                        </div>
                        <div class="user-details">
                            <h2 class="welcome-message">{format!("Welcome back, {}!", user.display_name)}</h2>
                            <div class="user-stats">
                                <span class="chip-count">{"💰 "}{user.chips}{" chips"}</span>
                                <span class="level">{"⭐ Level "}{user.level}</span>
                            </div>
                        </div>
                    </div>
                    
                    <div class="header-actions">
                        <div class="connection-status">
                            if self.websocket_connected {
                                <span class="status-indicator connected">{"🟢 Connected"}</span>
                            } else {
                                <span class="status-indicator disconnected">{"🔴 Disconnected"}</span>
                            }
                        </div>
                        <Link<AppRoute> to={AppRoute::Profile} classes="profile-button">
                            {"Profile"}
                        </Link<AppRoute>>
                    </div>
                </div>

                // Error notification
                if let Some(ref error) = self.error_message {
                    <div class="error-notification">
                        <span class="error-text">{error}</span>
                        <button onclick={on_clear_error} class="close-btn">{"×"}</button>
                    </div>
                }

                // Main Content
                <div class="lobby-main-container">
                    <div class="lobby-content">
                        // Enhanced Filters Section
                        <RoomFilters 
                            current_filter={self.filter_criteria.clone()}
                            on_filter_change={link.callback(LobbyMsg::UpdateFilter)}
                            on_reset_filters={link.callback(|_| LobbyMsg::ResetFilters)}
                        />

                        // Action Buttons
                        <div class="action-buttons">
                            <button 
                                class="create-room-btn primary"
                                onclick={on_show_create_modal.clone()}
                            >
                                {"🏠 Create Room"}
                            </button>
                            <button class="quick-join-btn secondary" onclick={on_quick_join}>
                                {"⚡ Quick Join"}
                            </button>
                            <form class="join-by-id" onsubmit={on_join_by_id}
                                style="display: flex; gap: 0.5rem; flex: 1; min-width: 260px;">
                                <input
                                    type="text"
                                    class="join-by-id-input"
                                    placeholder="Table ID or invite link"
                                    aria-label="Table ID or invite link"
                                    value={self.join_table_id.clone()}
                                    oninput={on_join_id_input}
                                    style="flex: 1; padding: 0.6rem 0.8rem; border-radius: 8px; border: 1px solid #475569; background: #0f172a; color: #f1f5f9;"
                                />
                                <button type="submit" class="quick-join-btn secondary">{"Join by ID"}</button>
                            </form>
                        </div>

                        // Room List
                        <div class="rooms-section">
                            <div class="rooms-header">
                                <h3>{format!("Available Games ({})", self.filtered_rooms.len())}</h3>
                                <button class="refresh-btn" onclick={on_refresh_rooms}>{"🔄 Refresh"}</button>
                            </div>
                            
                            if self.rooms_loading && self.filtered_rooms.is_empty() {
                                <div class="no-rooms">
                                    <div class="empty-state">
                                        <h4>{"Loading tables..."}</h4>
                                    </div>
                                </div>
                            } else if self.filtered_rooms.is_empty() {
                                <div class="no-rooms">
                                    <div class="empty-state">
                                        if self.available_rooms.is_empty() {
                                            <h4>{"No tables yet"}</h4>
                                            <p>{"Create a room, or join a friend's table with its ID or invite link"}</p>
                                        } else {
                                            <h4>{"No games match your filters"}</h4>
                                            <p>{"Try adjusting your filter criteria or create a new room"}</p>
                                        }
                                        <button 
                                            class="create-room-btn primary"
                                            onclick={on_show_create_modal}
                                        >
                                            {"Create New Room"}
                                        </button>
                                    </div>
                                </div>
                            } else {
                                <div class="rooms-grid">
                                    { for self.filtered_rooms.iter().map(|room| {
                                        html! {
                                            <RoomCard 
                                                room={room.clone()}
                                                on_join={on_join_room.clone()}
                                            />
                                        }
                                    }) }
                                </div>
                            }
                        </div>
                    </div>

                    // Player Sidebar
                    <PlayerSidebar 
                        current_user={user.clone()}
                        is_collapsed={self.sidebar_collapsed}
                        on_toggle_collapse={link.callback(|_| LobbyMsg::ToggleSidebar)}
                        on_player_select={link.callback(LobbyMsg::SelectPlayer)}
                    />
                </div>

                // Create Room Modal
                if self.show_create_room_modal {
                    <div class="modal-overlay" onclick={on_hide_create_modal.clone()}>
                        <div class="modal-content" onclick={|e: MouseEvent| e.stop_propagation()}>
                            <div class="modal-header">
                                <h3>{"Create New Room"}</h3>
                                <button class="close-btn" onclick={on_hide_create_modal.clone()}>{"×"}</button>
                            </div>
                            <div class="modal-body">
                                <div class="form-group">
                                    <label>{"Room Name"}</label>
                                    <input 
                                        type="text" 
                                        placeholder="Enter room name"
                                        value={self.create_room_form.name.clone()}
                                        onchange={
                                            let on_form_input = on_form_input.clone();
                                            Callback::from(move |e: Event| {
                                                let input: HtmlInputElement = e.target_unchecked_into();
                                                on_form_input.emit(("name".to_string(), input.value()))
                                            })
                                        }
                                    />
                                </div>
                                <div class="form-group">
                                    <label>{"Game Type"}</label>
                                    <select 
                                        onchange={
                                            let on_form_input = on_form_input.clone();
                                            Callback::from(move |e: Event| {
                                                let select: HtmlInputElement = e.target_unchecked_into();
                                                on_form_input.emit(("game_type".to_string(), select.value()))
                                            })
                                        }
                                    >
                                        <option value="texas_holdem" selected={matches!(self.create_room_form.game_type, GameType::TexasHoldem)}>
                                            {"Texas Hold'em"}
                                        </option>
                                        <option value="omaha" selected={matches!(self.create_room_form.game_type, GameType::Omaha)}>
                                            {"Omaha"}
                                        </option>
                                    </select>
                                </div>
                                <div class="form-group">
                                    <label>{"Max Players"}</label>
                                    <select 
                                        onchange={
                                            let on_form_input = on_form_input.clone();
                                            Callback::from(move |e: Event| {
                                                let select: HtmlInputElement = e.target_unchecked_into();
                                                on_form_input.emit(("max_players".to_string(), select.value()))
                                            })
                                        }
                                    >
                                        <option value="2" selected={self.create_room_form.max_players == 2}>{"2 Players"}</option>
                                        <option value="6" selected={self.create_room_form.max_players == 6}>{"6 Players"}</option>
                                        <option value="9" selected={self.create_room_form.max_players == 9}>{"9 Players"}</option>
                                    </select>
                                </div>
                                <div class="form-row">
                                    <div class="form-group">
                                        <label>{"Small Blind"}</label>
                                        <input 
                                            type="number" 
                                            value={self.create_room_form.small_blind.to_string()}
                                            onchange={
                                                let on_form_input = on_form_input.clone();
                                                Callback::from(move |e: Event| {
                                                    let input: HtmlInputElement = e.target_unchecked_into();
                                                    on_form_input.emit(("small_blind".to_string(), input.value()))
                                                })
                                            }
                                        />
                                    </div>
                                    <div class="form-group">
                                        <label>{"Big Blind"}</label>
                                        <input 
                                            type="number" 
                                            value={self.create_room_form.big_blind.to_string()}
                                            onchange={
                                                let on_form_input = on_form_input.clone();
                                                Callback::from(move |e: Event| {
                                                    let input: HtmlInputElement = e.target_unchecked_into();
                                                    on_form_input.emit(("big_blind".to_string(), input.value()))
                                                })
                                            }
                                        />
                                    </div>
                                </div>
                                <div class="form-row">
                                    <div class="form-group">
                                        <label>{"Min Buy-in"}</label>
                                        <input 
                                            type="number" 
                                            value={self.create_room_form.min_buy_in.to_string()}
                                            onchange={
                                                let on_form_input = on_form_input.clone();
                                                Callback::from(move |e: Event| {
                                                    let input: HtmlInputElement = e.target_unchecked_into();
                                                    on_form_input.emit(("min_buy_in".to_string(), input.value()))
                                                })
                                            }
                                        />
                                    </div>
                                    <div class="form-group">
                                        <label>{"Max Buy-in"}</label>
                                        <input 
                                            type="number" 
                                            value={self.create_room_form.max_buy_in.to_string()}
                                            onchange={
                                                let on_form_input = on_form_input.clone();
                                                Callback::from(move |e: Event| {
                                                    let input: HtmlInputElement = e.target_unchecked_into();
                                                    on_form_input.emit(("max_buy_in".to_string(), input.value()))
                                                })
                                            }
                                        />
                                    </div>
                                </div>
                                <div class="form-group">
                                    <label class="checkbox-label">
                                        <input 
                                            type="checkbox" 
                                            checked={self.create_room_form.is_private}
                                            onchange={
                                                let on_form_input = on_form_input.clone();
                                                Callback::from(move |e: Event| {
                                                    let input: HtmlInputElement = e.target_unchecked_into();
                                                    on_form_input.emit(("is_private".to_string(), input.checked().to_string()))
                                                })
                                            }
                                        />
                                        <span>{"Private Room (requires password)"}</span>
                                    </label>
                                </div>
                            </div>
                            <div class="modal-footer">
                                <button class="cancel-btn" onclick={on_hide_create_modal}>{"Cancel"}</button>
                                <button class="create-btn primary" onclick={on_create_room}>{"Create Room"}</button>
                            </div>
                        </div>
                    </div>
                }

                // Player Profile Modal
                if let (Some(player), Some(stats)) = (&self.selected_player, &self.selected_player_stats) {
                    <PlayerProfileModal 
                        player={player.clone()}
                        stats={stats.clone()}
                        is_friend={self.is_selected_player_friend}
                        show={self.show_player_profile}
                        on_close={link.callback(|_| LobbyMsg::HidePlayerProfile)}
                        on_add_friend={link.callback(LobbyMsg::AddFriend)}
                        on_remove_friend={link.callback(LobbyMsg::RemoveFriend)}
                        on_send_message={link.callback(LobbyMsg::SendMessage)}
                        on_invite_to_game={link.callback(LobbyMsg::InviteToGame)}
                    />
                }
            </div>
        }
    }
}

impl LobbyPage {
    fn apply_filters(&mut self) {
        self.filtered_rooms = self.available_rooms
            .iter()
            .filter(|room| {
                // Game type filter
                if !self.filter_criteria.game_types.is_empty() 
                    && !self.filter_criteria.game_types.contains(&room.game_type) {
                    return false;
                }

                // Stakes filter
                if let Some(min_stakes) = self.filter_criteria.min_stakes {
                    if room.big_blind < min_stakes {
                        return false;
                    }
                }
                if let Some(max_stakes) = self.filter_criteria.max_stakes {
                    if room.big_blind > max_stakes {
                        return false;
                    }
                }

                // Player count filter
                if let Some(max_players) = self.filter_criteria.max_players_filter {
                    if room.max_players != max_players {
                        return false;
                    }
                }

                // Empty/Full room filters
                if room.current_players == 0 && !self.filter_criteria.show_empty_rooms {
                    return false;
                }
                if room.current_players == room.max_players && !self.filter_criteria.show_full_rooms {
                    return false;
                }

                true
            })
            .cloned()
            .collect();
    }
}

impl LobbyPage {
    /// Load the room list from the backend.
    fn fetch_rooms(&mut self, ctx: &Context<Self>) {
        self.rooms_loading = true;
        let link = ctx.link().clone();
        wasm_bindgen_futures::spawn_local(async move {
            match table_service::list_rooms().await {
                Ok(rooms) => link.send_message(LobbyMsg::RoomsUpdated(rooms)),
                Err(error) => link.send_message(LobbyMsg::RoomsLoadFailed(error_text(error))),
            }
        });
    }

    fn reset_create_room_form(&mut self) {
        self.create_room_form = CreateRoomForm {
            name: String::new(),
            game_type: GameType::TexasHoldem,
            max_players: 6,
            small_blind: 10,
            big_blind: 20,
            min_buy_in: 1000,
            max_buy_in: 10000,
            is_private: false,
            password: String::new(),
        };
    }
}

/// The message inside a backend error, without the error-kind prefix.
fn error_text(error: PokerError) -> String {
    match error {
        PokerError::GameError(message)
        | PokerError::AuthenticationError(message)
        | PokerError::NetworkError(message) => message,
        other => other.to_string(),
    }
}
