// Notification UI: the header bell, the inbox page, toasts and the in-app
// notification preferences. State and the socket live in
// `services::notification_service`; these components only follow it.
use gloo_events::EventListener;
use wasm_bindgen::JsValue;
use web_sys::{HtmlInputElement, HtmlSelectElement};
use yew::prelude::*;
use yew_router::prelude::*;

use crate::components::auth::NETWORK_DOWN_MESSAGE;
use crate::components::lobby::lobby_data;
use crate::services::notification_service::{
    self as service, InApp, Link as LiveLink, Notification, Preferences, Quiet, Target, Toast, View,
};
use crate::services::support_service;
use crate::types::{AppRoute, PokerError};
use crate::utils::format;

fn describe_error(error: &PokerError) -> String {
    match error {
        PokerError::NetworkError(_) => NETWORK_DOWN_MESSAGE.to_string(),
        PokerError::AuthenticationError(_) => "Your session has ended. Please sign in again.".to_string(),
        PokerError::GameError(message) if message == "Invalid notification request" => {
            "The server did not accept that. Reload the page and try again.".to_string()
        }
        PokerError::GameError(message) => message.clone(),
        _ => "The server sent a reply this page did not understand.".to_string(),
    }
}

fn when(millis: f64) -> String {
    format::timestamp(&support_service::millis_text(millis))
}

/// The notification state, re-read whenever it changes.
#[hook]
fn use_inbox() -> View {
    let update = use_force_update();
    use_effect_with((), move |_| {
        let listener = web_sys::window()
            .map(|window| EventListener::new(&window, service::INBOX_EVENT, move |_| update.force_update()));
        move || drop(listener)
    });
    service::view()
}

/// Go to a path the router knows, keeping its `#fragment` (which a route
/// cannot carry): the profile reads it to show the right section.
fn go_to(path: &str, navigator: &Navigator, fallback: AppRoute) {
    let pushed = web_sys::window().is_some_and(|window| {
        window
            .history()
            .is_ok_and(|history| history.push_state_with_url(&JsValue::NULL, "", Some(path)).is_ok())
            && web_sys::Event::new("popstate").is_ok_and(|event| window.dispatch_event(&event).is_ok())
    });
    if !pushed {
        navigator.push(&fallback);
    }
}

/// What a second look at an invited or watched table found.
#[derive(Debug, Clone, Copy, PartialEq)]
enum TableCheck {
    /// There, with a free seat right now (or its state could not be read).
    Open,
    Full,
    Gone,
}

const TABLE_GONE: &str = "That table has closed or is no longer listed.";
const TABLE_FULL: &str = "That table is full right now. You can open it and take a seat if one frees up.";

async fn check_table(table_id: &str) -> TableCheck {
    match lobby_data::fetch_table(table_id).await {
        Ok(None) => TableCheck::Gone,
        Ok(Some(table)) if table.is_full() => TableCheck::Full,
        _ => TableCheck::Open,
    }
}

fn open_target(target: &Target, navigator: &Navigator) {
    match target {
        // `/lobby?panel=friends`: the lobby opens its friends panel.
        Target::Friends => {
            if navigator.push_with_query(&AppRoute::Lobby, &[("panel", "friends")]).is_err() {
                navigator.push(&AppRoute::Lobby);
            }
        }
        Target::Table(id) => navigator.push(&AppRoute::Game { room_id: id.clone() }),
        Target::Tournament(id) => navigator.push(&AppRoute::Tournament { id: id.clone() }),
        Target::Case(id) => navigator.push(&AppRoute::SupportCase { id: id.clone() }),
        Target::Security => go_to("/profile#account-security", navigator, AppRoute::Profile),
        Target::Club(id) => navigator.push(&AppRoute::Club { id: id.clone() }),
        Target::ClubSeason(id, season) => {
            let route = AppRoute::Club { id: id.clone() };
            if navigator.push_with_query(&route, &[("season", season.as_str())]).is_err() {
                navigator.push(&route);
            }
        }
        Target::Progress => navigator.push(&AppRoute::Progress),
        Target::Challenges => navigator.push(&AppRoute::Challenges),
        Target::Seating => navigator.push(&AppRoute::Lobby),
        Target::Activity => navigator.push(&AppRoute::Activity),
        Target::Community => navigator.push(&AppRoute::Community),
        Target::None => {}
    }
}

fn acknowledge(id: Option<i64>) {
    if let Some(id) = id {
        wasm_bindgen_futures::spawn_local(async move {
            // The list is already marked here; a failed request leaves the
            // item unread on the server, which the next snapshot shows.
            let _ = service::mark_read(vec![id]).await;
        });
    }
}

// ---------------------------------------------------------------------------
// Toasts (rendered once by the app shell)
// ---------------------------------------------------------------------------

/// Starts the notification service and shows its toasts. The region is a
/// polite live region that never takes focus.
#[function_component(NotificationHost)]
pub fn notification_host() -> Html {
    use_effect_with((), |_| service::start());
    let view = use_inbox();
    let navigator = use_navigator();

    let toast = |toast: &Toast| {
        let key = toast.key;
        let on_dismiss = Callback::from(move |_| service::dismiss_toast(key));
        let on_open = {
            let (target, id, navigator) = (toast.target.clone(), toast.id, navigator.clone());
            Callback::from(move |_| {
                let Some(navigator) = navigator.clone() else { return };
                service::dismiss_toast(key);
                acknowledge(id);
                match (&target, id) {
                    // A seat is never promised: look at the table again first.
                    (Target::Table(table_id), Some(_)) => {
                        let (table_id, target) = (table_id.clone(), target.clone());
                        wasm_bindgen_futures::spawn_local(async move {
                            match check_table(&table_id).await {
                                TableCheck::Open => open_target(&target, &navigator),
                                TableCheck::Full => service::show_toast(TABLE_FULL, target),
                                TableCheck::Gone => service::show_toast(TABLE_GONE, Target::None),
                            }
                        });
                    }
                    _ => open_target(&target, &navigator),
                }
            })
        };
        let action = service::action_label(&toast.target);
        html! {
            <div class="nt-toast" key={key} data-testid="toast">
                <p class="nt-toast-text">{&toast.text}</p>
                <div class="nt-toast-actions">
                    if !action.is_empty() {
                        <button type="button" class="nt-toast-open" onclick={on_open}>{action}</button>
                    }
                    <button type="button" class="nt-toast-close" onclick={on_dismiss} aria-label="Dismiss notification">
                        <span aria-hidden="true">{"×"}</span>
                    </button>
                </div>
            </div>
        }
    };

    html! {
        <div class="nt-toasts" role="status" aria-live="polite" aria-atomic="false" id="notification-toasts">
            { for view.toasts.iter().map(toast) }
        </div>
    }
}

// ---------------------------------------------------------------------------
// Header bell
// ---------------------------------------------------------------------------

/// Link to the inbox with the unread count, for the header.
#[function_component(Bell)]
pub fn bell() -> Html {
    let view = use_inbox();
    let route = use_route::<AppRoute>();
    let unread = view.inbox.unread;
    let label = match unread {
        0 => "Notifications".to_string(),
        1 => "Notifications, 1 unread".to_string(),
        count => format!("Notifications, {} unread", count),
    };
    let badge = if unread > 99 { "99+".to_string() } else { unread.to_string() };
    let current = route == Some(AppRoute::Notifications);
    html! {
        <Link<AppRoute> to={AppRoute::Notifications} classes={classes!("nt-bell", current.then_some("active"))}>
            <svg class="nt-bell-icon" viewBox="0 0 24 24" width="20" height="20" aria-hidden="true" focusable="false">
                <path
                    d="M12 3a6 6 0 0 0-6 6v3.6l-1.6 3.2a.8.8 0 0 0 .7 1.2h13.8a.8.8 0 0 0 .7-1.2L18 12.6V9a6 6 0 0 0-6-6zm-2.2 15.5a2.3 2.3 0 0 0 4.4 0z"
                    fill="currentColor"
                />
            </svg>
            <span class="sr-only" id="bell-label">{label}</span>
            if unread > 0 {
                <span class="nt-bell-count" aria-hidden="true" id="bell-count">{badge}</span>
            }
        </Link<AppRoute>>
    }
}

// ---------------------------------------------------------------------------
// Inbox page
// ---------------------------------------------------------------------------

type Work = fn() -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), PokerError>>>>;

#[function_component(NotificationsPage)]
pub fn notifications_page() -> Html {
    let view = use_inbox();
    let navigator = use_navigator();
    let error = use_state(|| None::<String>);
    let busy = use_state(|| false);
    // A note under one item: what a second look at its table found.
    let table_note = use_state(|| None::<(i64, TableCheck)>);

    // The socket keeps the latest page current. While it is not live, read
    // the page once over HTTP so the list is not older than this visit.
    {
        let error = error.clone();
        use_effect_with((), move |_| {
            if service::view().link != LiveLink::Live {
                wasm_bindgen_futures::spawn_local(async move {
                    if let Err(problem) = service::refresh_over_http().await {
                        error.set(Some(describe_error(&problem)));
                    }
                });
            }
        });
    }

    let run = |work: Work| {
        let (error, busy) = (error.clone(), busy.clone());
        Callback::from(move |_: MouseEvent| {
            if *busy {
                return;
            }
            busy.set(true);
            error.set(None);
            let (error, busy) = (error.clone(), busy.clone());
            wasm_bindgen_futures::spawn_local(async move {
                if let Err(problem) = work().await {
                    error.set(Some(describe_error(&problem)));
                }
                busy.set(false);
            });
        })
    };
    let on_mark_all = run(|| Box::pin(service::mark_all_read()));
    let on_older = run(|| Box::pin(service::load_older()));
    let on_refresh = run(|| Box::pin(service::refresh_over_http()));

    let row = |item: &Notification| {
        let id = item.id;
        let target = service::target(item);
        let unread = item.is_unread();
        let on_read = {
            let error = error.clone();
            Callback::from(move |_: MouseEvent| {
                let error = error.clone();
                wasm_bindgen_futures::spawn_local(async move {
                    match service::mark_read(vec![id]).await {
                        Ok(()) => error.set(None),
                        Err(problem) => error.set(Some(describe_error(&problem))),
                    }
                });
            })
        };
        let on_open = {
            let (target, navigator, table_note) = (target.clone(), navigator.clone(), table_note.clone());
            Callback::from(move |_: MouseEvent| {
                let Some(navigator) = navigator.clone() else { return };
                if unread {
                    acknowledge(Some(id));
                }
                match &target {
                    Target::Table(table_id) if !matches!(*table_note, Some((noted, TableCheck::Full)) if noted == id) => {
                        let (table_id, target, table_note) = (table_id.clone(), target.clone(), table_note.clone());
                        wasm_bindgen_futures::spawn_local(async move {
                            match check_table(&table_id).await {
                                TableCheck::Open => open_target(&target, &navigator),
                                found => table_note.set(Some((id, found))),
                            }
                        });
                    }
                    _ => open_target(&target, &navigator),
                }
            })
        };
        let note = match *table_note {
            Some((noted, found)) if noted == id => Some(found),
            _ => None,
        };
        let action = match note {
            Some(TableCheck::Gone) => "",
            Some(TableCheck::Full) => "Open it anyway",
            _ => service::action_label(&target),
        };
        html! {
            <li class={classes!("nt-item", unread.then_some("unread"))} key={id} data-testid="notification" data-kind={item.kind.clone()} data-id={id.to_string()}>
                <div class="nt-item-main">
                    <p class="nt-item-text">
                        if unread {
                            <span class="nt-dot" aria-hidden="true"></span>
                            <span class="sr-only">{"Unread: "}</span>
                        }
                        {service::describe(item)}
                    </p>
                    <p class="nt-item-when">{when(item.created_at)}</p>
                    if let Some(found) = note {
                        <p class="nt-item-note" role="status" data-testid="table-note">
                            { if found == TableCheck::Gone { TABLE_GONE } else { TABLE_FULL } }
                        </p>
                    }
                </div>
                <div class="nt-item-actions">
                    if !action.is_empty() {
                        <button type="button" class="btn btn-secondary nt-open" onclick={on_open}>{action}</button>
                    }
                    if unread {
                        <button type="button" class="nt-read" onclick={on_read}>{"Mark read"}</button>
                    }
                </div>
            </li>
        }
    };

    let inbox = &view.inbox;
    let status = match view.link {
        LiveLink::Live => html! {
            <p class="nt-status live" id="nt-status">{"Live: new items appear here as they happen."}</p>
        },
        LiveLink::Limited => html! {
            <p class="nt-status" id="nt-status" role="status">
                { match view.limit_retry {
                    // The server said so (`CONNECTION_LIMIT`).
                    Some(seconds) => format!(
                        "This account already has eight tabs or devices connected for live updates, which is the limit. Close one you are not using: this tab tries again in about {} second{}. Until then the list updates when you open or refresh it. ",
                        seconds, if seconds == 1 { "" } else { "s" }
                    ),
                    None => "Live updates could not connect in this tab. An account can have eight tabs or devices connected at once: close one you are not using and this tab connects within a minute or so. Until then the list updates when you open or refresh it. ".to_string(),
                } }
                <button type="button" class="nt-link" onclick={on_refresh.clone()} disabled={*busy}>{"Refresh now"}</button>
            </p>
        },
        LiveLink::Connecting | LiveLink::Off => html! {
            <p class="nt-status" id="nt-status">{"Connecting for live updates…"}</p>
        },
        LiveLink::Waiting => html! {
            <p class="nt-status" id="nt-status" role="status">
                {"Reconnecting. The list may be a little behind. "}
                <button type="button" class="nt-link" onclick={on_refresh.clone()} disabled={*busy}>{"Refresh now"}</button>
            </p>
        },
    };
    let on_preferences = {
        let navigator = navigator.clone();
        Callback::from(move |event: MouseEvent| {
            if let Some(navigator) = &navigator {
                event.prevent_default();
                go_to("/profile#notification-preferences", navigator, AppRoute::Profile);
            }
        })
    };

    html! {
        <div class="nt-page">
            <div class="nt-head">
                <div>
                    <h1>{"Notifications"}</h1>
                    <p class="nt-count" id="nt-unread">
                        { match inbox.unread { 0 => "Nothing unread.".to_string(), 1 => "1 unread.".to_string(), count => format!("{} unread.", count) } }
                    </p>
                </div>
                <button type="button" class="btn btn-secondary" id="nt-mark-all" onclick={on_mark_all} disabled={*busy || inbox.unread == 0}>
                    {"Mark all read"}
                </button>
            </div>
            {status}
            if let Some(message) = &*error {
                <p class="form-status failure" role="alert" id="nt-error">{message}</p>
            }
            if !inbox.loaded {
                <p class="nt-empty">{"Loading…"}</p>
            } else if inbox.items.is_empty() {
                <p class="nt-empty" id="nt-empty">
                    {"Nothing here yet. Friend requests, table, club and group invitations, poker nights, club news, tournament reminders and results, support updates and announcements are listed here for 30 days."}
                </p>
            } else {
                <ul class="nt-list" id="nt-list">
                    { for inbox.items.iter().map(row) }
                </ul>
            }
            if inbox.next_before.is_some() {
                <button type="button" class="btn btn-secondary nt-older" id="nt-older" onclick={on_older} disabled={*busy}>
                    { if *busy { "Loading…" } else { "Show older" } }
                </button>
            }
            <p class="nt-foot">
                {"Choose what is delivered, or set quiet time, under "}
                <a href="/profile#notification-preferences" onclick={on_preferences}>{"notification preferences on your profile"}</a>
                {"."}
            </p>
        </div>
    }
}

// ---------------------------------------------------------------------------
// Preferences (on the profile, next to the email preferences)
// ---------------------------------------------------------------------------

const CATEGORIES: [(&str, &str); 6] = [
    ("social", "Friend requests and their answers; club invitations, requests to join and approvals; invitations to friend groups"),
    ("presence", "Friends coming online and going offline (shown in the lobby)"),
    ("tables", "Table invitations, seats opening at tables I watch, new club tables, seats offered to me from a waiting list, table moves, and poker nights in my friend groups (scheduled, moved or cancelled)"),
    ("tournaments", "Tournament reminders and results, new club tournaments, club competitions and challenges between clubs"),
    ("support", "Updates to my support cases"),
    ("announcements", "Announcements and service notices, including announcements from my clubs"),
];

/// The seventh category. Its switch is shown only when the server sent the
/// member; for an older server it stays absent and is never sent.
const PROGRESSION: (&str, &str) = ("progression", "New levels, badges, challenge completions, rewards I earn and activity recaps");

fn category(in_app: &InApp, key: &str) -> bool {
    match key {
        "progression" => in_app.progression.unwrap_or(true),
        "social" => in_app.social,
        "presence" => in_app.presence,
        "tables" => in_app.tables,
        "tournaments" => in_app.tournaments,
        "support" => in_app.support,
        _ => in_app.announcements,
    }
}

fn set_category(in_app: &mut InApp, key: &str, on: bool) {
    match key {
        // Only a server that sent the member gets it back.
        "progression" => in_app.progression = in_app.progression.map(|_| on),
        "social" => in_app.social = on,
        "presence" => in_app.presence = on,
        "tables" => in_app.tables = on,
        "tournaments" => in_app.tournaments = on,
        "support" => in_app.support = on,
        _ => in_app.announcements = on,
    }
}

/// The six in-app categories and quiet time. Saving always posts the
/// complete object, as the server replaces what it has.
#[function_component(NotificationPreferencesForm)]
pub fn notification_preferences_form() -> Html {
    let stored = use_state(|| None::<Preferences>);
    let chosen = use_state(InApp::default);
    let quiet = use_state(|| Quiet::Off);
    let load_error = use_state(|| None::<String>);
    let note = use_state(|| None::<Result<String, String>>);
    let saving = use_state(|| false);

    // Bumped when another tab or device saved the settings
    // (`preferences_changed` on the notification socket).
    let elsewhere = use_state(|| 0u32);
    {
        let elsewhere = elsewhere.clone();
        use_effect_with((), move |_| {
            let count = std::rc::Rc::new(std::cell::Cell::new(0u32));
            let listener = web_sys::window().map(|window| {
                EventListener::new(&window, service::PREFERENCES_EVENT, move |_| {
                    count.set(count.get() + 1);
                    elsewhere.set(count.get());
                })
            });
            move || drop(listener)
        });
    }
    // A read that failed is tried again by itself (bumping `retry`), so a
    // passing network or server hiccup never leaves the form disabled.
    let retry = use_state(|| 0u32);
    {
        let (stored, chosen, quiet, load_error, note, saving, retry) = (
            stored.clone(),
            chosen.clone(),
            quiet.clone(),
            load_error.clone(),
            note.clone(),
            saving.clone(),
            retry.clone(),
        );
        use_effect_with((*elsewhere, *retry), move |(elsewhere, attempt)| {
            let (again, attempt) = (*elsewhere > 0, *attempt);
            let show = {
                let (stored, chosen, quiet) = (stored.clone(), chosen.clone(), quiet.clone());
                move |preferences: Preferences| {
                    let preferences = preferences.normalized(js_sys::Date::now());
                    chosen.set(preferences.in_app);
                    quiet.set(if preferences.quiet_until > 0 { Quiet::Keep } else { Quiet::Off });
                    stored.set(Some(preferences));
                }
            };
            // What the tab already knows makes the form usable at once.
            if stored.is_none() {
                if let Some(known) = service::known_preferences() {
                    show(known);
                }
            }
            let mut timer = None;
            // This tab's own save comes back as the same frame: its answer
            // is already on screen.
            if !(again && *saving) {
                let pending = std::rc::Rc::new(std::cell::RefCell::new(None::<gloo_timers::callback::Timeout>));
                timer = Some(pending.clone());
                wasm_bindgen_futures::spawn_local(async move {
                    match service::fetch_preferences().await {
                        Ok(preferences) => {
                            let fresh = preferences.normalized(js_sys::Date::now());
                            if again && stored.is_some() && *stored != Some(fresh) {
                                note.set(Some(Ok("Updated: these settings were changed in another tab or on another device.".to_string())));
                            }
                            show(preferences);
                            load_error.set(None);
                        }
                        Err(error) => {
                            // Only an empty form reports the failure.
                            if stored.is_none() && service::known_preferences().is_none() {
                                load_error.set(Some(describe_error(&error)));
                            }
                            if let Some(wait) = service::preferences_retry_ms(attempt) {
                                *pending.borrow_mut() =
                                    Some(gloo_timers::callback::Timeout::new(wait, move || retry.set(attempt + 1)));
                            }
                        }
                    }
                });
            }
            // Leaving the page cancels a waiting retry.
            move || drop(timer)
        });
    }
    {
        use_effect_with((), move |_| {
            // Arriving from the inbox page's link: bring the section into view.
            let wanted = web_sys::window()
                .and_then(|window| window.location().hash().ok())
                .is_some_and(|hash| hash == "#notification-preferences");
            if wanted {
                gloo_timers::callback::Timeout::new(400, || {
                    let section = web_sys::window()
                        .and_then(|window| window.document())
                        .and_then(|document| document.get_element_by_id("notification-preferences"));
                    if let Some(section) = section {
                        section.scroll_into_view();
                    }
                })
                .forget();
            }
        });
    }

    let toggle = |key: &'static str| {
        let (chosen, note) = (chosen.clone(), note.clone());
        Callback::from(move |event: Event| {
            let input: HtmlInputElement = event.target_unchecked_into();
            let mut next = *chosen;
            set_category(&mut next, key, input.checked());
            chosen.set(next);
            note.set(None);
        })
    };
    let on_quiet = {
        let (quiet, note) = (quiet.clone(), note.clone());
        Callback::from(move |event: Event| {
            let select: HtmlSelectElement = event.target_unchecked_into();
            quiet.set(Quiet::from_key(&select.value()));
            note.set(None);
        })
    };
    let on_submit = {
        let (stored, chosen, quiet, note, saving) =
            (stored.clone(), chosen.clone(), quiet.clone(), note.clone(), saving.clone());
        Callback::from(move |event: SubmitEvent| {
            event.prevent_default();
            let Some(current) = *stored else { return };
            if *saving {
                return;
            }
            saving.set(true);
            note.set(None);
            let now = js_sys::Date::now() as i64;
            let wanted = Preferences {
                in_app: *chosen,
                quiet_until: quiet.until(now, service::tomorrow_morning_ms(), current.quiet_until),
            };
            let (stored, chosen, quiet, note, saving) =
                (stored.clone(), chosen.clone(), quiet.clone(), note.clone(), saving.clone());
            wasm_bindgen_futures::spawn_local(async move {
                match service::save_preferences(wanted).await {
                    Ok(saved) => {
                        let saved = saved.normalized(js_sys::Date::now());
                        chosen.set(saved.in_app);
                        quiet.set(if saved.quiet_until > 0 { Quiet::Keep } else { Quiet::Off });
                        stored.set(Some(saved));
                        note.set(Some(Ok("Notification preferences saved.".to_string())));
                    }
                    Err(error) => note.set(Some(Err(describe_error(&error)))),
                }
                saving.set(false);
            });
        })
    };

    let quiet_until = stored.map_or(0, |stored| stored.quiet_until);
    let quiet_on = quiet_until as f64 > js_sys::Date::now();
    let changed = stored.is_some_and(|stored| stored.in_app != *chosen)
        || match *quiet {
            Quiet::Keep => false,
            Quiet::Off => quiet_on,
            _ => true,
        };
    let disabled = *saving || stored.is_none();
    let option = |choice: Quiet, label: String| {
        html! { <option value={choice.key()} selected={*quiet == choice}>{label}</option> }
    };

    html! {
        <section class="sec-block sec-preferences nt-preferences" aria-labelledby="nt-pref-title" id="notification-preferences">
            <h3 id="nt-pref-title">{"Notifications in the app"}</h3>
            <p class="profile-muted">
                {"What is added to your notifications (the bell at the top) and shown as it happens. Turning a kind off stops new items of that kind; what is already listed stays. Security alerts, such as a completed password reset, are always delivered and cannot be turned off. These choices are separate from the optional email above."}
            </p>
            if let Some(error) = &*load_error {
                <p class="form-status failure" role="alert">{format!("Could not load your notification preferences: {}", error)}</p>
            }
            <form class="profile-form" onsubmit={on_submit} novalidate=true>
                { for CATEGORIES.iter().chain(chosen.progression.is_some().then_some(&PROGRESSION)).map(|(key, label)| {
                    let id = format!("notify-{}", key);
                    html! {
                        <label class="checkbox-label" for={id.clone()} key={*key}>
                            <input type="checkbox" id={id} checked={category(&chosen, key)} onchange={toggle(key)} {disabled} />
                            <span class="checkbox-text">{*label}</span>
                        </label>
                    }
                }) }
                <div class="nt-quiet">
                    <label for="notify-quiet">{"Quiet time"}</label>
                    <select id="notify-quiet" onchange={on_quiet} {disabled}>
                        {option(Quiet::Off, "Off".to_string())}
                        if quiet_on {
                            {option(Quiet::Keep, format!("On until {}", when(quiet_until as f64)))}
                        }
                        {option(Quiet::OneHour, "For 1 hour".to_string())}
                        {option(Quiet::EightHours, "For 8 hours".to_string())}
                        {option(Quiet::Tomorrow, "Until 8:00 tomorrow morning".to_string())}
                    </select>
                    <p class="profile-muted" id="notify-quiet-state">
                        if quiet_on {
                            {format!("Quiet time is on until {}. ", when(quiet_until as f64))}
                        }
                        {"During quiet time nothing pops up and friends' online status is not pushed to you. Items are kept: they are in the list when you open it and when quiet time ends. Security alerts still arrive."}
                    </p>
                </div>
                <button type="submit" class="btn btn-secondary" id="notify-save" disabled={disabled || !changed}>
                    { if *saving { "Saving…" } else { "Save notification preferences" } }
                </button>
                { match &*note {
                    Some(Ok(text)) => html! { <p class="form-status success" role="status" id="notify-note">{text}</p> },
                    Some(Err(text)) => html! { <p class="form-status failure" role="alert" id="notify-note">{text}</p> },
                    None => html! {},
                } }
            </form>
        </section>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_progression_switch_never_invents_the_member() {
        // A server that sent it: the switch changes it.
        let mut newer = InApp { progression: Some(true), ..InApp::default() };
        assert!(category(&newer, "progression"));
        set_category(&mut newer, "progression", false);
        assert_eq!(newer.progression, Some(false));
        assert!(!category(&newer, "progression"));
        // A server that never sent it: nothing to set, nothing to send.
        let mut older = InApp::default();
        set_category(&mut older, "progression", false);
        assert_eq!(older.progression, None);
        // The other switches are untouched by it.
        set_category(&mut newer, "tables", false);
        assert!(!newer.tables && newer.social && newer.progression == Some(false));
    }
}
