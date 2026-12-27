// App shell: session state, route guards, header/footer and the
// "server unreachable" banner around the routed pages.
use std::cell::Cell;

use gloo_events::EventListener;
use gloo_storage::{SessionStorage, Storage};
use gloo_timers::callback::Interval;
use yew::prelude::*;
use yew_router::prelude::*;

use crate::components::{Footer, Header};
use crate::config;
use crate::services::{api, auth_service, table_service};
use crate::types::{AppRoute, User};

/// Where to go after signing in, when a guard sent the visitor to login.
const RETURN_TO_KEY: &str = "primo_poker_return_to";
/// Do not re-read profile and wallet more often than this (milliseconds).
const REFRESH_MIN_INTERVAL_MS: f64 = 3000.0;
const UNREACHABLE_RETRY_MS: u32 = 5000;

/// Delay before re-reading the bankroll after leaving a table.
const AFTER_TABLE_REFRESH_MS: u32 = 1_500;

thread_local! {
    static LAST_REFRESH: Cell<f64> = const { Cell::new(0.0) };
}

fn current_user() -> Option<User> {
    auth_service::stored_user().filter(|_| auth_service::is_signed_in())
}

/// Re-read profile and bankroll in the background. The result reaches the
/// header through the session event; an invalid session is cleared by the
/// API layer, which the route guards turn into a return to login.
fn refresh_user_in_background() {
    if !auth_service::is_signed_in() {
        return;
    }
    let now = js_sys::Date::now();
    if now - LAST_REFRESH.with(Cell::get) < REFRESH_MIN_INTERVAL_MS {
        return;
    }
    LAST_REFRESH.with(|last| last.set(now));
    wasm_bindgen_futures::spawn_local(async {
        let _ = auth_service::refresh_stored_user().await;
    });
}

/// Remember the page a signed-out visitor asked for.
fn remember_return_path() {
    if api::signed_out_by_user() {
        return;
    }
    if let Some(location) = web_sys::window().map(|window| window.location()) {
        if let Ok(path) = location.pathname() {
            let _ = SessionStorage::set(RETURN_TO_KEY, path);
        }
    }
}

/// The route to open after a successful sign-in.
pub fn take_return_route() -> AppRoute {
    let path = SessionStorage::get::<String>(RETURN_TO_KEY).ok();
    SessionStorage::delete(RETURN_TO_KEY);
    path.and_then(|path| AppRoute::recognize(&path))
        .filter(|route| matches!(route, AppRoute::Game { .. } | AppRoute::Profile))
        .unwrap_or(AppRoute::Lobby)
}

#[function_component(App)]
pub fn app() -> Html {
    html! {
        <BrowserRouter>
            <Shell />
        </BrowserRouter>
    }
}

#[function_component(Shell)]
fn shell() -> Html {
    let user = use_state(current_user);
    let unreachable = use_state(api::server_unreachable);
    let checking = use_state(|| false);
    let route = use_route::<AppRoute>();

    // Follow the stored session: login, logout, expiry and bankroll updates
    // all announce themselves on `window`.
    {
        let user = user.clone();
        let unreachable = unreachable.clone();
        use_effect_with((), move |_| {
            let window = web_sys::window().expect("window");
            let session = EventListener::new(&window, api::SESSION_EVENT, move |_| {
                user.set(current_user());
            });
            let network = EventListener::new(&window, api::NETWORK_EVENT, move |_| {
                unreachable.set(api::server_unreachable());
            });
            // Coming back to the tab is a good moment to re-check the bankroll.
            let focus = EventListener::new(&window, "focus", |_| refresh_user_in_background());
            move || drop((session, network, focus))
        });
    }

    // Validate the session and refresh the bankroll on start and whenever the
    // visitor moves between pages. The lobby does this itself on arrival.
    // Coming away from a table the bankroll may have changed, and the request
    // that leaves the table can still be in flight, so read it again shortly
    // after as well.
    {
        let route = route.clone();
        let was_at_table = use_mut_ref(|| false);
        use_effect_with(route, move |route| {
            let at_table = matches!(route, Some(AppRoute::Game { .. }));
            let left_table = was_at_table.replace(at_table) && !at_table;
            if left_table {
                gloo_timers::callback::Timeout::new(AFTER_TABLE_REFRESH_MS, || {
                    LAST_REFRESH.with(|last| last.set(0.0));
                    auth_service::forget_wallet();
                    refresh_user_in_background();
                })
                .forget();
            }
            if !matches!(route, Some(AppRoute::Lobby)) {
                refresh_user_in_background();
            }
            if let Some(window) = web_sys::window() {
                window.scroll_to_with_x_and_y(0.0, 0.0);
            }
        });
    }

    // While the backend is unreachable, keep trying until it answers.
    {
        let is_unreachable = *unreachable;
        use_effect_with(is_unreachable, move |is_unreachable| {
            let interval = is_unreachable.then(|| {
                Interval::new(UNREACHABLE_RETRY_MS, || {
                    wasm_bindgen_futures::spawn_local(async {
                        let _ = table_service::server_reachable().await;
                    });
                })
            });
            move || drop(interval)
        });
    }

    let on_retry = {
        let checking = checking.clone();
        Callback::from(move |_| {
            let checking = checking.clone();
            checking.set(true);
            wasm_bindgen_futures::spawn_local(async move {
                let _ = table_service::server_reachable().await;
                checking.set(false);
            });
        })
    };

    let signed_in = user.is_some();
    let render = Callback::from(move |route: AppRoute| switch(route, signed_in));
    let in_game = matches!(route, Some(AppRoute::Game { .. }));

    html! {
        <div class={classes!("app", in_game.then_some("app-in-game"))}>
            <a class="skip-link" href="#main-content">{"Skip to content"}</a>
            <Header user={(*user).clone()} />

            if *unreachable {
                <div class="server-banner" role="alert">
                    <span class="server-banner-text">
                        <strong>{"Can't reach the poker server. "}</strong>
                        {format!("No answer from {}. Retrying automatically.", config::api_base())}
                    </span>
                    <button type="button" class="server-banner-retry" onclick={on_retry} disabled={*checking}>
                        { if *checking { "Checking…" } else { "Retry now" } }
                    </button>
                </div>
            }

            <main class="main-content" id="main-content">
                <Switch<AppRoute> render={render} />
            </main>

            <Footer />
        </div>
    }
}

/// Route table with the session guards: the lobby, tables and the profile
/// need a session; the sign-in pages are skipped when one exists.
fn switch(route: AppRoute, signed_in: bool) -> Html {
    let needs_session = matches!(
        route,
        AppRoute::Lobby | AppRoute::Game { .. } | AppRoute::Profile
    );
    if needs_session && !signed_in {
        remember_return_path();
        return html! { <Redirect<AppRoute> to={AppRoute::Login} /> };
    }
    if signed_in && matches!(route, AppRoute::Login | AppRoute::Register) {
        return html! { <Redirect<AppRoute> to={take_return_route()} /> };
    }

    match route {
        AppRoute::Home => html! { <crate::components::pages::HomePage signed_in={signed_in} /> },
        AppRoute::Login => html! { <crate::components::auth::LoginPage /> },
        AppRoute::Register => html! { <crate::components::auth::RegisterPage /> },
        AppRoute::Lobby => html! { <crate::components::lobby::LobbyPage /> },
        AppRoute::Game { room_id } => html! {
            <crate::components::game::GamePage room_id={room_id} />
        },
        AppRoute::Profile => html! { <crate::components::profile::ProfilePage /> },
        AppRoute::Rules => html! { <crate::components::pages::RulesPage /> },
        AppRoute::Help => html! { <crate::components::pages::HelpPage /> },
        AppRoute::Demo => html! { <crate::components::demo::ComponentDemo /> },
        AppRoute::NotFound => html! { <crate::components::pages::NotFoundPage /> },
    }
}
