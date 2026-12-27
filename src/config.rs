// Backend endpoints for the Primo Poker serverless (Cloudflare Workers) API.
//
// Resolution order for the API base URL:
//   1. `primo_poker_api_url` in localStorage (handy for pointing a built client
//      at `wrangler dev`, e.g. http://127.0.0.1:8787)
//   2. `PRIMO_API_URL` environment variable at compile time
//   3. The production Workers deployment
use gloo_storage::{LocalStorage, Storage};

pub const DEFAULT_API_URL: &str = "https://primo-poker-server.alabamamike.workers.dev";
pub const API_URL_OVERRIDE_KEY: &str = "primo_poker_api_url";

pub fn api_base() -> String {
    let url = LocalStorage::get::<String>(API_URL_OVERRIDE_KEY)
        .ok()
        .filter(|u| !u.trim().is_empty())
        .or_else(|| option_env!("PRIMO_API_URL").map(str::to_string))
        .unwrap_or_else(|| DEFAULT_API_URL.to_string());
    url.trim().trim_end_matches('/').to_string()
}

/// WebSocket origin derived from the API base (https -> wss, http -> ws).
pub fn ws_base() -> String {
    let api = api_base();
    if let Some(rest) = api.strip_prefix("https://") {
        format!("wss://{}", rest)
    } else if let Some(rest) = api.strip_prefix("http://") {
        format!("ws://{}", rest)
    } else {
        api
    }
}
