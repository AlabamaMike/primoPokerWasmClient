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
/// The query of a club page a signed-out visitor asked for
/// (`/clubs/{id}?season={seasonId}` opens a league season), or the filters
/// of a statistics link.
const RETURN_CLUB_QUERY_KEY: &str = "primo_poker_return_club_query";
/// Do not re-read profile and wallet more often than this (milliseconds).
const REFRESH_MIN_INTERVAL_MS: f64 = 3000.0;
const UNREACHABLE_RETRY_MS: u32 = 5000;

/// Delay before re-reading the bankroll after leaving a table.
const AFTER_TABLE_REFRESH_MS: u32 = 1_500;

/// Delay before the re-read that follows a wallet event (coalesces bursts).
const WALLET_REFRESH_MS: u32 = 300;
/// Second re-read after a wallet event, for settlements that land late.
const WALLET_SETTLE_MS: u32 = 3_500;

thread_local! {
    static WALLET_REFRESH_PENDING: Cell<bool> = const { Cell::new(false) };
    static LAST_REFRESH: Cell<f64> = const { Cell::new(0.0) };
}

fn current_user() -> Option<User> {
    auth_service::stored_user().filter(|_| auth_service::is_signed_in())
}

/// Re-read profile and bankroll regardless of how recently that was done.
/// `fresh` also drops the cached wallet first, without announcing it.
fn refresh_user_now(fresh: bool) {
    if !auth_service::is_signed_in() {
        return;
    }
    LAST_REFRESH.with(|last| last.set(js_sys::Date::now()));
    wasm_bindgen_futures::spawn_local(async move {
        if fresh {
            auth_service::drop_cached_wallet();
        }
        let _ = auth_service::refresh_stored_user().await;
    });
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
            // A link to the new-case form carries its details in the query,
            // which the route cannot hold through the sign-in redirect.
            if path == "/support/new" {
                if let Ok(query) = location.search() {
                    let _ = SessionStorage::set(crate::components::support::RETURN_QUERY_KEY, query);
                }
            }
            if path.starts_with("/clubs/") || path == "/statistics" {
                match location.search() {
                    Ok(query) if query.len() > 1 => {
                        let _ = SessionStorage::set(RETURN_CLUB_QUERY_KEY, query);
                    }
                    _ => SessionStorage::delete(RETURN_CLUB_QUERY_KEY),
                }
            }
            let _ = SessionStorage::set(RETURN_TO_KEY, path);
        }
    }
}

/// The route to open after a successful sign-in.
pub fn take_return_route() -> AppRoute {
    let path = SessionStorage::get::<String>(RETURN_TO_KEY).ok();
    SessionStorage::delete(RETURN_TO_KEY);
    path.and_then(|path| AppRoute::recognize(&path))
        .filter(|route| {
            matches!(
                route,
                AppRoute::Game { .. }
                    | AppRoute::Profile
                    | AppRoute::Tournaments
                    | AppRoute::Tournament { .. }
                    | AppRoute::Hands
                    | AppRoute::Hand { .. }
                    | AppRoute::HandReplay { .. }
                    | AppRoute::Notifications
                    | AppRoute::Clubs
                    | AppRoute::Club { .. }
                    | AppRoute::Community
                    | AppRoute::Progress
                    | AppRoute::Challenges
                    | AppRoute::Statistics
                    | AppRoute::Support
                    | AppRoute::SupportNew
                    | AppRoute::Feedback
                    | AppRoute::Activity
                    | AppRoute::Rankings
                    | AppRoute::Invite
                    | AppRoute::Store
                    | AppRoute::SupportCase { .. }
            )
        })
        .unwrap_or(AppRoute::Lobby)
}

/// The `season` of a remembered club query (`"?season=abc&x=1"`), if it
/// is a plain id. Nothing else of the query is carried over.
fn season_of(query: &str) -> Option<String> {
    query
        .trim_start_matches('?')
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .find(|(key, _)| *key == "season")
        .map(|(_, value)| value.to_string())
        .filter(|value| {
            !value.is_empty() && value.len() <= 64 && value.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        })
}

/// After signing in: go where the visitor was headed, keeping a club
/// page's `season`.
#[function_component(ReturnAfterSignIn)]
fn return_after_sign_in() -> Html {
    let navigator = use_navigator();
    use_effect_with((), move |_| {
        let route = take_return_route();
        let query = SessionStorage::get::<String>(RETURN_CLUB_QUERY_KEY).ok();
        SessionStorage::delete(RETURN_CLUB_QUERY_KEY);
        if let Some(navigator) = navigator {
            let season = query.as_deref().and_then(season_of).filter(|_| matches!(route, AppRoute::Club { .. }));
            // A statistics link keeps its filters: only the ones the page
            // understands, re-read and written out again.
            let filters = query
                .as_deref()
                .filter(|_| route == AppRoute::Statistics)
                .map(crate::components::statistics::clean_query)
                .filter(|pairs| !pairs.is_empty());
            match (season, filters) {
                (Some(season), _) if navigator.replace_with_query(&route, &[("season", season.as_str())]).is_ok() => {}
                (_, Some(filters)) if navigator.replace_with_query(&route, &filters).is_ok() => {}
                _ => navigator.replace(&route),
            }
        }
    });
    Html::default()
}

#[function_component(App)]
pub fn app() -> Html {
    // Before the router reads the address: referral and offer codes are
    // taken out of it and the address bar is cleared of them at once.
    use_memo((), |_| crate::services::referral_service::capture_arrival());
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
                // The saved deal receipts belong to one account: emptied
                // the moment another signs in or this one signs out.
                crate::components::game::receipts::account_changed();
                user.set(current_user());
            });
            let network = EventListener::new(&window, api::NETWORK_EVENT, move |_| {
                unreachable.set(api::server_unreachable());
            });
            // Coming back to the tab is a good moment to re-check the bankroll.
            let focus = EventListener::new(&window, "focus", |_| refresh_user_in_background());
            // Chips moved somewhere in the app: read the wallet again now,
            // and once more a little later because a table or tournament
            // settles with the wallet shortly after it announces the result.
            let wallet = EventListener::new(&window, api::WALLET_EVENT, |_| {
                if WALLET_REFRESH_PENDING.with(|pending| pending.replace(true)) {
                    return;
                }
                gloo_timers::callback::Timeout::new(WALLET_REFRESH_MS, || {
                    WALLET_REFRESH_PENDING.with(|pending| pending.set(false));
                    refresh_user_now(false);
                })
                .forget();
                gloo_timers::callback::Timeout::new(WALLET_SETTLE_MS, || refresh_user_now(true)).forget();
            });
            move || drop((session, network, focus, wallet))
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
                    auth_service::forget_wallet();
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
            // Scheduled or running maintenance, and a suspension of chip
            // movements: in the page flow, so it never covers a table.
            <crate::components::status::StatusBar at_table={in_game} />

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
            // The app-wide notification socket and its toasts.
            <crate::components::notifications::NotificationHost />
        </div>
    }
}

/// Route table with the session guards: the lobby, tables and the profile
/// need a session; the sign-in pages are skipped when one exists.
fn switch(route: AppRoute, signed_in: bool) -> Html {
    let needs_session = matches!(
        route,
        AppRoute::Lobby
            | AppRoute::Game { .. }
            | AppRoute::Profile
            | AppRoute::Tournaments
            | AppRoute::Tournament { .. }
            | AppRoute::Hands
            | AppRoute::Hand { .. }
            | AppRoute::HandReplay { .. }
            | AppRoute::Notifications
            | AppRoute::Clubs
            | AppRoute::Club { .. }
            | AppRoute::Community
            | AppRoute::Progress
            | AppRoute::Challenges
            | AppRoute::Statistics
            | AppRoute::Support
            | AppRoute::SupportNew
            | AppRoute::Feedback
            | AppRoute::Activity
            | AppRoute::Rankings
            | AppRoute::Invite
            | AppRoute::Store
            | AppRoute::SupportCase { .. }
    );
    if needs_session && !signed_in {
        remember_return_path();
        return html! { <Redirect<AppRoute> to={AppRoute::Login} /> };
    }
    // A new visitor who arrived with a referral or offer link goes to the
    // registration form once, where the codes are shown for review.
    if !signed_in && route == AppRoute::Home && crate::services::referral_service::arrival_redirect() {
        return html! { <Redirect<AppRoute> to={AppRoute::Register} /> };
    }
    if route == AppRoute::Register {
        crate::services::referral_service::arrival_shown();
    }
    if signed_in && matches!(route, AppRoute::Login | AppRoute::Register) {
        return html! { <ReturnAfterSignIn /> };
    }

    match route {
        AppRoute::Home => html! { <crate::components::pages::HomePage signed_in={signed_in} /> },
        AppRoute::Login => html! { <crate::components::auth::LoginPage /> },
        AppRoute::Register => html! { <crate::components::auth::RegisterPage /> },
        AppRoute::Lobby => html! { <crate::components::lobby::LobbyPage /> },
        AppRoute::Game { room_id } => html! {
            <crate::components::game::GamePage room_id={room_id} />
        },
        AppRoute::Tournaments => html! { <crate::components::tournaments::TournamentsPage /> },
        AppRoute::Tournament { id } => html! { <crate::components::tournaments::TournamentPage {id} /> },
        AppRoute::Hands => html! { <crate::components::history::HandsPage /> },
        AppRoute::Hand { game_id } => html! { <crate::components::history::HandDetailPage {game_id} /> },
        AppRoute::HandReplay { id } => html! { <crate::components::history::HandReplayPage {id} /> },
        AppRoute::Profile => html! { <crate::components::profile::ProfilePage /> },
        AppRoute::Notifications => html! { <crate::components::notifications::NotificationsPage /> },
        AppRoute::Clubs => html! { <crate::components::clubs::ClubsPage /> },
        AppRoute::Club { id } => html! { <crate::components::clubs::ClubPage {id} /> },
        AppRoute::Community => html! { <crate::components::community::CommunityPage /> },
        AppRoute::Progress => html! { <crate::components::progression::ProgressPage /> },
        AppRoute::Challenges => html! { <crate::components::challenges::ChallengesPage /> },
        AppRoute::Statistics => html! { <crate::components::statistics::StatisticsPage /> },
        AppRoute::Support => html! { <crate::components::support::SupportPage /> },
        AppRoute::SupportNew => html! { <crate::components::support::SupportNewPage /> },
        AppRoute::Feedback => html! { <crate::components::support::FeedbackPage /> },
        AppRoute::Activity => html! { <crate::components::activity::ActivityPage /> },
        AppRoute::Rankings => html! { <crate::components::rankings::RankingsPage /> },
        AppRoute::Invite => html! { <crate::components::referrals::InvitePage /> },
        AppRoute::Store => html! { <crate::components::store::StorePage /> },
        AppRoute::SupportCase { id } => html! { <crate::components::support::SupportCasePage {id} /> },
        AppRoute::Appeal => html! { <crate::components::support::AppealPage /> },
        AppRoute::ForgotPassword => html! { <crate::components::support::ForgotPasswordPage /> },
        AppRoute::ResetPassword => html! { <crate::components::support::ResetPasswordPage /> },
        AppRoute::Rules => html! { <crate::components::pages::RulesPage /> },
        AppRoute::Help => html! { <crate::components::pages::HelpPage /> },
        AppRoute::Demo => html! { <crate::components::demo::ComponentDemo /> },
        AppRoute::NotFound => html! { <crate::components::pages::NotFoundPage /> },
    }
}

#[cfg(test)]
mod tests {
    use super::season_of;

    #[test]
    fn only_a_plain_season_id_survives_the_sign_in_redirect() {
        assert_eq!(season_of("?season=5b0c9c1e-1111-4222-8333-444455556666").as_deref(), Some("5b0c9c1e-1111-4222-8333-444455556666"));
        assert_eq!(season_of("?x=1&season=abc").as_deref(), Some("abc"));
        assert_eq!(season_of("season=abc").as_deref(), Some("abc"));
        assert_eq!(season_of("?season="), None);
        assert_eq!(season_of("?other=abc"), None);
        assert_eq!(season_of(""), None);
        assert_eq!(season_of("?season=a%2Fb"), None);
        assert_eq!(season_of("?season=<script>"), None);
    }
}
