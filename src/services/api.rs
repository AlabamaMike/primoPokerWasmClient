// Thin HTTP client for the serverless backend.
//
// Every endpoint answers with the envelope
//   { "success": bool, "data": T, "error": { "code", "message" }, "timestamp" }
// Authenticated calls send the JWT access token as a Bearer header and, on a
// 401, refresh the token pair once and retry.
use gloo_net::http::{Request, RequestBuilder, Response};
use gloo_storage::{LocalStorage, Storage};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config;
use crate::types::PokerError;

pub const TOKEN_KEY: &str = "primo_poker_token";
pub const REFRESH_TOKEN_KEY: &str = "primo_poker_refresh_token";
pub const USER_KEY: &str = "primo_poker_user";

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Tokens {
    pub access_token: String,
    pub refresh_token: String,
}

pub fn access_token() -> Option<String> {
    LocalStorage::get::<String>(TOKEN_KEY).ok()
}

pub fn store_tokens(tokens: &Tokens) {
    let _ = LocalStorage::set(TOKEN_KEY, &tokens.access_token);
    let _ = LocalStorage::set(REFRESH_TOKEN_KEY, &tokens.refresh_token);
}

pub fn clear_session() {
    LocalStorage::delete(TOKEN_KEY);
    LocalStorage::delete(REFRESH_TOKEN_KEY);
    LocalStorage::delete(USER_KEY);
}

#[derive(Clone, Copy, PartialEq)]
pub enum Auth {
    None,
    Bearer,
}

pub async fn get<T: DeserializeOwned>(path: &str, auth: Auth) -> Result<T, PokerError> {
    request::<(), T>("GET", path, None, auth).await
}

pub async fn post<B: Serialize, T: DeserializeOwned>(
    path: &str,
    body: &B,
    auth: Auth,
) -> Result<T, PokerError> {
    request("POST", path, Some(body), auth).await
}

async fn request<B: Serialize, T: DeserializeOwned>(
    method: &str,
    path: &str,
    body: Option<&B>,
    auth: Auth,
) -> Result<T, PokerError> {
    let mut response = send(method, path, body, auth).await?;

    if response.status() == 401 && auth == Auth::Bearer && refresh_tokens().await.is_ok() {
        response = send(method, path, body, auth).await?;
    }

    let status = response.status();
    let text = response
        .text()
        .await
        .map_err(|e| PokerError::NetworkError(e.to_string()))?;
    let value: Value = serde_json::from_str(&text).unwrap_or(Value::Null);

    let succeeded = (200..300).contains(&status)
        && value.get("success").and_then(Value::as_bool).unwrap_or(true);
    if !succeeded {
        let message = error_message(&value)
            .unwrap_or_else(|| format!("Request failed with status {}", status));
        return Err(if status == 401 {
            PokerError::AuthenticationError(message)
        } else {
            PokerError::GameError(message)
        });
    }

    let data = value.get("data").cloned().unwrap_or(value);
    serde_json::from_value(data).map_err(PokerError::SerializationError)
}

async fn send<B: Serialize>(
    method: &str,
    path: &str,
    body: Option<&B>,
    auth: Auth,
) -> Result<Response, PokerError> {
    let url = format!("{}{}", config::api_base(), path);
    let mut builder: RequestBuilder = match method {
        "POST" => Request::post(&url),
        _ => Request::get(&url),
    };
    if auth == Auth::Bearer {
        let token = access_token()
            .ok_or_else(|| PokerError::AuthenticationError("Please sign in again".to_string()))?;
        builder = builder.header("Authorization", &format!("Bearer {}", token));
    }
    let request = match body {
        Some(body) => builder
            .json(body)
            .map_err(|e| PokerError::NetworkError(e.to_string()))?,
        None if method == "POST" => builder
            .json(&serde_json::json!({}))
            .map_err(|e| PokerError::NetworkError(e.to_string()))?,
        None => builder
            .build()
            .map_err(|e| PokerError::NetworkError(e.to_string()))?,
    };
    request
        .send()
        .await
        .map_err(|e| PokerError::NetworkError(format!("Could not reach the poker server ({})", e)))
}

/// Exchange the stored refresh token for a new token pair.
pub async fn refresh_tokens() -> Result<(), PokerError> {
    let refresh_token: String = LocalStorage::get(REFRESH_TOKEN_KEY)
        .map_err(|_| PokerError::AuthenticationError("No refresh token".to_string()))?;
    let url = format!("{}/api/auth/refresh", config::api_base());
    let response = Request::post(&url)
        .json(&serde_json::json!({ "refreshToken": refresh_token }))
        .map_err(|e| PokerError::NetworkError(e.to_string()))?
        .send()
        .await
        .map_err(|e| PokerError::NetworkError(e.to_string()))?;
    if !response.ok() {
        return Err(PokerError::AuthenticationError("Session expired".to_string()));
    }
    let value: Value = response
        .json()
        .await
        .map_err(|e| PokerError::NetworkError(e.to_string()))?;
    let tokens: Tokens = serde_json::from_value(value.get("data").cloned().unwrap_or(Value::Null))
        .map_err(|_| PokerError::AuthenticationError("Session expired".to_string()))?;
    store_tokens(&tokens);
    Ok(())
}

/// Pull a human-readable message out of an error envelope. Table errors are
/// relayed from the Durable Object as a JSON string inside `error.message`,
/// so unwrap one level of nesting when present.
fn error_message(value: &Value) -> Option<String> {
    let error = value.get("error")?;
    let message = match error {
        Value::String(s) => s.clone(),
        other => other.get("message")?.as_str()?.to_string(),
    };
    if let Ok(inner) = serde_json::from_str::<Value>(&message) {
        if let Some(nested) = error_message(&inner) {
            return Some(nested);
        }
        if let Some(details) = inner.get("details").and_then(Value::as_str) {
            return Some(details.to_string());
        }
    }
    Some(message)
}
