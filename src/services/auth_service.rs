// Authentication service - login, registration and session handling against
// the serverless backend (`/api/auth/*`, `/api/players/me`, `/api/wallet`).
use chrono::{DateTime, Utc};
use gloo_storage::{LocalStorage, Storage};
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;
use yew::html::Scope;
use yew::Callback;

use crate::app::AppMsg;
use crate::services::api::{self, Auth, Tokens, USER_KEY};
use crate::types::{LoginCredentials, PlayerStatus, PokerError, RegisterData, User};

#[derive(Deserialize)]
struct AuthResponse {
    user: BackendUser,
    tokens: Tokens,
}

/// Player record as the backend returns it from login/register/profile.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BackendUser {
    id: Uuid,
    username: String,
    #[serde(default)]
    email: String,
    #[serde(default)]
    chip_count: f64,
    #[serde(default)]
    created_at: Option<DateTime<Utc>>,
}

impl BackendUser {
    fn into_user(self, display_name: Option<String>) -> User {
        let display_name = display_name
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| self.username.clone());
        User {
            id: self.id,
            username: self.username,
            email: self.email,
            display_name,
            avatar_url: None,
            chips: self.chip_count as i64,
            balance: self.chip_count as i64,
            level: 1,
            experience: 0,
            created_at: self.created_at.unwrap_or_else(Utc::now),
            last_active: Utc::now(),
            status: Some(PlayerStatus::Online),
        }
    }
}

#[derive(Clone)]
pub struct AuthService {
    on_auth_success: Callback<User>,
    on_auth_error: Callback<String>,
}

impl AuthService {
    pub fn new(on_auth_success: Callback<User>, on_auth_error: Callback<String>) -> Self {
        Self {
            on_auth_success,
            on_auth_error,
        }
    }

    pub fn new_for_app(link: Scope<crate::app::App>) -> Self {
        let on_success = link.callback(AppMsg::UserLoggedIn);
        let on_error = link.callback(AppMsg::Error);
        Self::new(on_success, on_error)
    }

    pub async fn login(&self, credentials: LoginCredentials) -> Result<User, PokerError> {
        if credentials.username.trim().is_empty() || credentials.password.is_empty() {
            return self.fail("Username and password are required");
        }

        // The backend accepts either the username or the email in `username`.
        let body = json!({
            "username": credentials.username.trim(),
            "password": credentials.password,
        });
        let result: Result<AuthResponse, PokerError> =
            api::post("/api/auth/login", &body, Auth::None).await;
        self.finish(result, None).await
    }

    pub async fn register(&self, register_data: RegisterData) -> Result<User, PokerError> {
        if register_data.username.trim().is_empty()
            || register_data.email.trim().is_empty()
            || register_data.password.is_empty()
        {
            return self.fail("Username, email and password are required");
        }

        let body = json!({
            "username": register_data.username.trim(),
            "email": register_data.email.trim(),
            "password": register_data.password,
        });
        let result: Result<AuthResponse, PokerError> =
            api::post("/api/auth/register", &body, Auth::None).await;
        // The backend has no display-name field, so it is kept client-side.
        self.finish(result, Some(register_data.display_name)).await
    }

    async fn finish(
        &self,
        result: Result<AuthResponse, PokerError>,
        display_name: Option<String>,
    ) -> Result<User, PokerError> {
        match result {
            Ok(response) => {
                api::store_tokens(&response.tokens);
                let mut user = response.user.into_user(display_name);
                if let Some(balance) = fetch_wallet_balance().await {
                    user.balance = balance;
                    user.chips = balance;
                }
                store_user(&user);
                self.on_auth_success.emit(user.clone());
                Ok(user)
            }
            Err(error) => {
                let message = match &error {
                    PokerError::AuthenticationError(m) | PokerError::GameError(m) => m.clone(),
                    other => other.to_string(),
                };
                self.fail(&message)
            }
        }
    }

    fn fail(&self, message: &str) -> Result<User, PokerError> {
        self.on_auth_error.emit(message.to_string());
        Err(PokerError::AuthenticationError(message.to_string()))
    }

    pub fn get_stored_token(&self) -> Option<String> {
        api::access_token()
    }

    /// Validate the stored session by loading the player's profile.
    pub async fn verify_token(&self, _token: &str) -> Result<User, PokerError> {
        refresh_stored_user().await
    }

    pub async fn refresh_token(&self) -> Result<String, PokerError> {
        api::refresh_tokens().await?;
        api::access_token()
            .ok_or_else(|| PokerError::AuthenticationError("Token refresh failed".to_string()))
    }
}

pub fn stored_user() -> Option<User> {
    LocalStorage::get::<User>(USER_KEY).ok()
}

pub fn store_user(user: &User) {
    let _ = LocalStorage::set(USER_KEY, user);
}

/// True when a user record and an access token are both present.
pub fn is_signed_in() -> bool {
    stored_user().is_some() && api::access_token().is_some()
}

/// Tell the backend the session is over (best effort) and clear local state.
pub async fn logout() {
    if api::access_token().is_some() {
        let _: Result<Value, PokerError> =
            api::post("/api/auth/logout", &json!({}), Auth::Bearer).await;
    }
    api::clear_session();
}

/// Bankroll from the wallet service, if it can be read.
pub async fn fetch_wallet_balance() -> Option<i64> {
    let wallet: Value = api::get("/api/wallet", Auth::Bearer).await.ok()?;
    wallet.get("balance")?.as_f64().map(|b| b as i64)
}

/// Re-read profile and wallet from the backend and update the stored user.
/// Fails with an authentication error when the session is no longer valid.
pub async fn refresh_stored_user() -> Result<User, PokerError> {
    let profile: BackendUser = api::get("/api/players/me", Auth::Bearer).await?;
    let previous = stored_user();
    let mut user = profile.into_user(previous.as_ref().map(|u| u.display_name.clone()));
    if let Some(previous) = previous {
        user.created_at = previous.created_at;
    }
    if let Some(balance) = fetch_wallet_balance().await {
        user.balance = balance;
        user.chips = balance;
    }
    store_user(&user);
    Ok(user)
}
