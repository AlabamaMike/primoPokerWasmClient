// `/hands/:id/replay`: the shell around the hand player.
//
// The replay holds the signed-in player's own hole cards, so it lives in
// this component's state only: it is never written to storage, never put
// in the address (which carries the game id and nothing else) and never
// logged. It is dropped, and anything still on its way refused, when the
// page closes, on sign-out and when another account signs in.
use std::cell::RefCell;
use std::rc::Rc;

use gloo_events::EventListener;
use gloo_timers::callback::{Interval, Timeout};
use yew::prelude::*;
use yew_router::prelude::*;

use crate::services::replay_service::{self, Replay, ReplayError};
use crate::services::{api, auth_service, history_service};
use crate::types::AppRoute;
use crate::utils::format;

#[derive(Properties, PartialEq)]
pub struct HandReplayPageProps {
    pub id: String,
}

#[derive(Clone, PartialEq)]
enum Shown {
    Loading,
    /// A first "not found": asking once more in a moment.
    CheckingAgain,
    Ready(Rc<Replay>),
    Failed(ReplayError),
}

/// What must outlive a render without causing one.
#[derive(Default)]
struct Control {
    /// "Not found" answers for the hand in the address.
    not_found: u32,
    /// The one pending automatic retry.
    retry: Option<Timeout>,
    /// The countdown of a rate-limit wait.
    ticking: Option<Interval>,
    /// The account the view was loaded for.
    owner: Option<String>,
}

impl Control {
    fn cancel(&mut self) {
        self.retry = None;
        self.ticking = None;
    }
}

fn account() -> Option<String> {
    auth_service::stored_user().filter(|_| auth_service::is_signed_in()).map(|user| user.id.to_string())
}

#[function_component(HandReplayPage)]
pub fn hand_replay_page(props: &HandReplayPageProps) -> Html {
    let shown = use_state(|| Shown::Loading);
    // Bumped to read again (a retry, or a change of account).
    let round = use_state(|| 0u32);
    // Seconds left of a rate-limit wait.
    let wait = use_state(|| 0u32);
    let control = use_mut_ref(Control::default);
    let round_counter = use_mut_ref(|| 0u32);
    let again = {
        let (round, round_counter) = (round.clone(), round_counter.clone());
        Callback::from(move |_: ()| {
            let next = {
                let mut counter = round_counter.borrow_mut();
                *counter += 1;
                *counter
            };
            round.set(next);
        })
    };

    // A different hand in the address starts from nothing.
    {
        let control = control.clone();
        use_effect_with(props.id.clone(), move |_| {
            control.borrow_mut().not_found = 0;
        });
    }

    // Read the hand.
    {
        let (shown, wait, control, again) = (shown.clone(), wait.clone(), control.clone(), again.clone());
        use_effect_with((props.id.clone(), *round), move |(id, _)| {
            let id = id.clone();
            let checking_again = {
                let mut control = control.borrow_mut();
                control.cancel();
                control.owner = account();
                control.not_found > 0
            };
            shown.set(if checking_again { Shown::CheckingAgain } else { Shown::Loading });
            wait.set(0);
            {
                let control = control.clone();
                wasm_bindgen_futures::spawn_local(async move {
                    let answer = replay_service::replay(&id).await;
                    match answer {
                        // The page moved on; whoever took over shows its own state.
                        Err(ReplayError::Superseded) => {}
                        Ok(replay) => {
                            control.borrow_mut().not_found = 0;
                            shown.set(Shown::Ready(Rc::new(replay)));
                        }
                        Err(ReplayError::NotAvailable) => {
                            let times = {
                                let mut control = control.borrow_mut();
                                control.not_found += 1;
                                control.not_found
                            };
                            // A hand this browser saw at the table moments ago
                            // is asked for a few more times, further apart.
                            let just_finished = crate::components::game::receipts::seen_within(&id, replay_service::JUST_FINISHED_WINDOW_MS);
                            match replay_service::not_found_retry_after(times, just_finished) {
                                // A hand that has only just finished takes a
                                // moment to be published: ask once more.
                                Some(delay) => {
                                    shown.set(Shown::CheckingAgain);
                                    let again = again.clone();
                                    control.borrow_mut().retry = Some(Timeout::new(delay, move || again.emit(())));
                                }
                                None => shown.set(Shown::Failed(ReplayError::NotAvailable)),
                            }
                        }
                        Err(ReplayError::Limited(seconds)) => {
                            wait.set(seconds);
                            shown.set(Shown::Failed(ReplayError::Limited(seconds)));
                            // Count the wait down, then ask once.
                            let left = Rc::new(RefCell::new(seconds));
                            let (wait, again, inner) = (wait.clone(), again.clone(), control.clone());
                            control.borrow_mut().ticking = Some(Interval::new(1_000, move || {
                                let now = {
                                    let mut left = left.borrow_mut();
                                    *left = left.saturating_sub(1);
                                    *left
                                };
                                wait.set(now);
                                if now == 0 {
                                    // Dropping the interval from inside its own
                                    // callback is not safe; let a timeout do it.
                                    let (again, inner) = (again.clone(), inner.clone());
                                    Timeout::new(0, move || {
                                        inner.borrow_mut().ticking = None;
                                        again.emit(());
                                    })
                                    .forget();
                                }
                            }));
                        }
                        Err(error) => shown.set(Shown::Failed(error)),
                    }
                });
            }
            let control = control.clone();
            move || {
                control.borrow_mut().cancel();
                // Refuse the answers still on their way and drop the equity
                // remembered for this view.
                replay_service::forget();
            }
        });
    }

    // Sign-out or another account: drop the hand at once.
    {
        let (shown, control, again) = (shown.clone(), control.clone(), again.clone());
        use_effect_with((), move |_| {
            let listener = web_sys::window().map(|window| {
                EventListener::new(&window, api::SESSION_EVENT, move |_| {
                    let now = account();
                    let changed = {
                        let mut control = control.borrow_mut();
                        let changed = control.owner != now;
                        if changed {
                            control.cancel();
                            control.not_found = 0;
                            control.owner = now.clone();
                        }
                        changed
                    };
                    if changed {
                        replay_service::forget();
                        shown.set(if now.is_some() { Shown::Loading } else { Shown::Failed(ReplayError::SignedOut) });
                        if now.is_some() {
                            again.emit(());
                        }
                    }
                })
            });
            move || drop(listener)
        });
    }

    let on_retry = {
        let (again, control) = (again.clone(), control.clone());
        Callback::from(move |_: MouseEvent| {
            control.borrow_mut().not_found = 0;
            again.emit(());
        })
    };

    let valid = replay_service::is_game_id(&props.id);
    let back = if valid {
        html! {
            <Link<AppRoute> to={AppRoute::Hand { game_id: props.id.clone() }} classes="hh-back">
                {"← Back to the hand"}
            </Link<AppRoute>>
        }
    } else {
        html! { <Link<AppRoute> to={AppRoute::Hands} classes="hh-back">{"← My hands"}</Link<AppRoute>> }
    };

    let body = match &*shown {
        Shown::Loading => html! {
            <div class="hh-state" role="status" data-testid="replay-loading">
                <div class="spinner" aria-hidden="true"></div>
                <p>{"Loading the hand…"}</p>
            </div>
        },
        Shown::CheckingAgain => html! {
            <div class="hh-state" role="status" data-testid="replay-checking">
                <div class="spinner" aria-hidden="true"></div>
                <p>{"This hand is not available yet. A hand that has just finished can take a moment to appear: checking once more…"}</p>
            </div>
        },
        Shown::Ready(replay) => html! {
            <>
                { summary(replay) }
                <div class="hrp-player" data-testid="replay-player">
                    <crate::components::game::replay::HandReplay
                        replay={(**replay).clone()}
                        game_id={props.id.clone()}
                    />
                </div>
                <p class="hrp-private hh-sub" role="note">
                    {"Private to you: this replay shows your own cards. It is kept only while this page is open, and other players cannot open it, even with this address."}
                </p>
            </>
        },
        Shown::Failed(error) => {
            let (kind, actions) = match error {
                ReplayError::NotAvailable => (
                    "not-available",
                    html! {
                        <>
                            <button type="button" class="btn btn-secondary" onclick={on_retry.clone()}>{"Check again"}</button>
                            <Link<AppRoute> to={AppRoute::Hands} classes="btn btn-primary">{"Back to my hands"}</Link<AppRoute>>
                        </>
                    },
                ),
                ReplayError::SignedOut => (
                    "signed-out",
                    html! { <Link<AppRoute> to={AppRoute::Login} classes="btn btn-primary">{"Sign in"}</Link<AppRoute>> },
                ),
                ReplayError::Limited(_) => ("limited", html! {}),
                _ => (
                    "failed",
                    html! { <button type="button" class="btn btn-secondary" onclick={on_retry.clone()}>{"Try again"}</button> },
                ),
            };
            let text = match error {
                ReplayError::Limited(_) if *wait > 0 => format!(
                    "Too many replay requests in a short time. This page will try again in {} s.",
                    *wait
                ),
                ReplayError::Limited(_) => "Trying again…".to_string(),
                ReplayError::Invalid(_) | ReplayError::Other(_) => {
                    "The replay could not be loaded. Try again in a moment.".to_string()
                }
                other => other.text(),
            };
            html! {
                <div class={classes!("hh-state", (kind == "not-available").then_some("hh-missing"))}
                    role={if kind == "limited" { "status" } else { "alert" }}
                    data-testid={format!("replay-{}", kind)}>
                    <p>{text}</p>
                    <div class="hrp-actions">{actions}</div>
                </div>
            }
        }
    };

    html! {
        <div class="hh-page hrp-page">
            {back}
            <header class="hh-detail-header">
                <div>
                    <h1>{"Hand replay"}</h1>
                    if !matches!(&*shown, Shown::Ready(_)) {
                        <p class="hh-sub">{"Step through a hand you were dealt into, action by action."}</p>
                    }
                </div>
            </header>
            {body}
        </div>
    }
}

/// Where and when the hand was played, from the replay itself.
fn summary(replay: &Replay) -> Html {
    // An older record without a name is identified by its table id (the
    // format is its own line below); with neither, a dash.
    let (place, named) = match (&replay.table_name, &replay.table_id) {
        (Some(name), _) => (name.clone(), true),
        (None, Some(id)) => (format!("Table {}", id), false),
        (None, None) => ("–".to_string(), false),
    };
    let when = replay
        .completed_at
        .and_then(|millis| chrono::DateTime::<chrono::Utc>::from_timestamp_millis(millis as i64))
        .map(|moment| format::timestamp(&moment.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)));
    let blinds = match (replay.small_blind, replay.big_blind) {
        (Some(small), Some(big)) => format!("{} / {}", format::chips(small), format::chips(big)),
        _ => "–".to_string(),
    };
    html! {
        <dl class="hh-facts hrp-facts" data-testid="replay-summary">
            <div><dt>{"Table"}</dt><dd class={classes!("hh-place-name", (!named).then_some("hrp-table-id"))} data-named={named.to_string()}>{place}</dd></div>
            <div><dt>{"Game"}</dt><dd>{history_service::game_label(&replay.game_type)}</dd></div>
            <div><dt>{"Format"}</dt><dd>{history_service::format_label(&replay.format)}</dd></div>
            <div><dt>{"Blinds (chips)"}</dt><dd>{blinds}</dd></div>
            if let Some(number) = replay.hand_number {
                <div><dt>{"Hand"}</dt><dd>{format!("#{}", number)}</dd></div>
            }
            if let Some(round) = replay.round {
                <div><dt>{"Tournament round"}</dt><dd>{round}</dd></div>
            }
            if let Some(table) = replay.table_number {
                <div><dt>{"Tournament table"}</dt><dd>{table}</dd></div>
            }
            <div><dt>{"Finished"}</dt><dd>{when.unwrap_or_else(|| "–".to_string())}</dd></div>
        </dl>
    }
}
