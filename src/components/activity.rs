// /activity: the signed-in player's private activity board, and the
// compact summary other pages mount (`ActivitySummary`). Days played, a
// streak, an optional weekly goal and recaps: none of it is chips, a
// prize, XP or a ranking, and none of it is shown to anyone else.
use gloo_events::EventListener;
use wasm_bindgen_futures::spawn_local;
use web_sys::{HtmlInputElement, HtmlSelectElement};
use yew::prelude::*;
use yew_router::prelude::Link;

use crate::services::engagement_service::{
    self as engagement, date_text, days_text, hands_text, short_date, Board, Recap, Refusal, Suggestion, DAY_MS,
};
use crate::types::AppRoute;

/// The kept board, read when this component appears and redrawn whenever
/// it changes. While mounted, the board follows settled hands, the
/// foreground and the UTC date by itself.
#[hook]
pub fn use_activity() -> Option<Board> {
    let update = use_force_update();
    use_effect_with((), move |_| {
        let window = web_sys::window().expect("window");
        let listener = EventListener::new(&window, engagement::ACTIVITY_EVENT, move |_| update.force_update());
        engagement::watched(true);
        move || {
            drop(listener);
            engagement::watched(false);
        }
    });
    engagement::board()
}

/// Where a suggestion leads. The goal ones lead to the goal panel.
fn suggestion_route(suggestion: &Suggestion) -> Option<AppRoute> {
    match suggestion {
        Suggestion::ExploreTables => Some(AppRoute::Lobby),
        Suggestion::ReviewHistory => Some(AppRoute::Hands),
        Suggestion::ReviewChallenges => Some(AppRoute::Challenges),
        Suggestion::ViewGoal | Suggestion::SetGoal => Some(AppRoute::Activity),
        Suggestion::Other(_) => None,
    }
}

/// "2 of 3 days" / "Goal met: 3 of 3 days".
fn goal_text(board: &Board) -> Option<String> {
    let goal = board.goal?;
    let played = board.current_week.active_days;
    Some(if goal.met {
        format!("Weekly goal met: {} of {}", played, days_text(goal.days))
    } else {
        format!("Weekly goal: {} of {}, {} to go", played, days_text(goal.days), goal.remaining)
    })
}

/// One line about this week for another page's header: days played this
/// week, the streak and the goal, linking to /activity. It takes no props,
/// shows nothing until the board is known and nothing when it cannot be
/// read, and never acts on the suggestion.
#[function_component(ActivitySummary)]
pub fn activity_summary() -> Html {
    let Some(board) = use_activity() else {
        return html! {};
    };
    let week = board.current_week;
    html! {
        <Link<AppRoute> to={AppRoute::Activity} classes="ac-summary">
            <span class="sr-only">{"Your activity, private to you: "}</span>
            <span class="ac-summary-item" data-testid="ac-summary-week">
                { format!("This week: {} played", days_text(week.active_days)) }
            </span>
            if board.streak_current > 0 {
                <span class="ac-summary-item" data-testid="ac-summary-streak">
                    { format!("{}-day streak", board.streak_current) }
                </span>
            }
            if let Some(goal) = goal_text(&board) {
                <span class={classes!("ac-summary-item", board.goal.is_some_and(|goal| goal.met).then_some("met"))} data-testid="ac-summary-goal">
                    { goal }
                </span>
            }
        </Link<AppRoute>>
    }
}

/// Monday = 0 … Sunday = 6 for a UTC date.
fn weekday(starts_at: i64) -> i64 {
    (starts_at.div_euclid(DAY_MS) + 3).rem_euclid(7)
}

fn calendar(board: &Board) -> Html {
    let lead = board.calendar.first().map(|day| weekday(day.starts_at)).unwrap_or(0);
    let today = board.today().map(|day| day.starts_at);
    html! {
        <div class="ac-calendar" id="ac-calendar" role="list" aria-label="The last 28 days, in UTC dates">
            { for ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"].iter().map(|name| html! { <span class="ac-weekday" aria-hidden="true">{ *name }</span> }) }
            { for (0..lead).map(|_| html! { <span class="ac-day blank" aria-hidden="true"></span> }) }
            { for board.calendar.iter().map(|day| {
                let is_today = Some(day.starts_at) == today;
                let label = format!(
                    "{}{}: {}",
                    date_text(day.starts_at),
                    if is_today { " (today)" } else { "" },
                    if day.hands == 0 { "no hands".to_string() } else { hands_text(day.hands) },
                );
                html! {
                    <span
                        class={classes!("ac-day", (day.hands > 0).then_some("active"), is_today.then_some("today"))}
                        role="listitem"
                        data-date={day.starts_at.to_string()}
                        data-hands={day.hands.to_string()}
                        aria-label={label.clone()}
                        title={label}
                    >
                        <span class="ac-day-date" aria-hidden="true">{ short_date(day.starts_at) }</span>
                        <span class="ac-day-hands" aria-hidden="true">{ if day.hands > 0 { day.hands.to_string() } else { "·".to_string() } }</span>
                    </span>
                }
            }) }
        </div>
    }
}

#[derive(Clone, PartialEq)]
enum Saved {
    Idle,
    Working,
    Done(String),
    Refused(Refusal),
}

#[function_component(ActivityPage)]
pub fn activity_page() -> Html {
    let board = use_activity();
    // The form: what the player has chosen but not saved yet. `None`
    // means "as on the server".
    let goal_choice = use_state(|| None::<Option<u8>>);
    let recap_choice = use_state(|| None::<bool>);
    let saving = use_state(|| Saved::Idle);
    let recap = use_state(|| Saved::Idle);
    let saved_recap = use_state(|| None::<Recap>);
    let goal_panel = use_node_ref();

    let Some(board) = board else {
        let failure = engagement::failure();
        return html! {
            <main class="sp-page pg-page ac-page" id="main-content">
                <header class="ac-header">
                    <h1>{"Activity"}</h1>
                </header>
                if let Some(failure) = failure {
                    <div class="pg-card ac-card ac-failed" id="ac-failed" role="alert">
                        <p>{ failure.text() }</p>
                        <button type="button" class="btn btn-secondary" id="ac-retry" disabled={engagement::loading()}
                            onclick={Callback::from(|_| engagement::refresh())}>
                            {"Try again"}
                        </button>
                    </div>
                } else {
                    <p class="ac-loading" id="ac-loading" role="status">{"Reading your activity…"}</p>
                }
            </main>
        };
    };

    let server = board.preferences;
    let goal_now = (*goal_choice).unwrap_or(server.weekly_goal_days);
    let recap_now = (*recap_choice).unwrap_or(server.weekly_recap);
    let changed = goal_now != server.weekly_goal_days || recap_now != server.weekly_recap;
    let busy = *saving == Saved::Working;

    let on_goal = {
        let goal_choice = goal_choice.clone();
        let saving = saving.clone();
        Callback::from(move |event: Event| {
            let select: HtmlSelectElement = event.target_unchecked_into();
            goal_choice.set(Some(select.value().parse::<u8>().ok().filter(|days| (1..=7).contains(days))));
            saving.set(Saved::Idle);
        })
    };
    let on_recap = {
        let recap_choice = recap_choice.clone();
        let saving = saving.clone();
        Callback::from(move |event: Event| {
            let input: HtmlInputElement = event.target_unchecked_into();
            recap_choice.set(Some(input.checked()));
            saving.set(Saved::Idle);
        })
    };
    let on_save = {
        let (goal_choice, recap_choice, saving) = (goal_choice.clone(), recap_choice.clone(), saving.clone());
        Callback::from(move |event: SubmitEvent| {
            event.prevent_default();
            if *saving == Saved::Working {
                return;
            }
            saving.set(Saved::Working);
            let (goal_choice, recap_choice, saving) = (goal_choice.clone(), recap_choice.clone(), saving.clone());
            spawn_local(async move {
                match engagement::save_preferences(goal_now, recap_now).await {
                    Ok(_) => {
                        goal_choice.set(None);
                        recap_choice.set(None);
                        saving.set(Saved::Done("Saved.".to_string()));
                    }
                    // The choices stay in the form; nothing is sent again by itself.
                    Err(refusal) => saving.set(Saved::Refused(refusal)),
                }
            });
        })
    };
    let on_recap_save = {
        let (recap, saved_recap) = (recap.clone(), saved_recap.clone());
        Callback::from(move |_: MouseEvent| {
            if *recap == Saved::Working {
                return;
            }
            recap.set(Saved::Working);
            let (recap, saved_recap) = (recap.clone(), saved_recap.clone());
            spawn_local(async move {
                match engagement::save_recap().await {
                    Ok(snapshot) => {
                        saved_recap.set(Some(snapshot));
                        recap.set(Saved::Done(String::new()));
                    }
                    Err(refusal) => recap.set(Saved::Refused(refusal)),
                }
            });
        })
    };
    let to_goal = {
        let goal_panel = goal_panel.clone();
        Callback::from(move |event: MouseEvent| {
            event.prevent_default();
            if let Some(panel) = goal_panel.cast::<web_sys::HtmlElement>() {
                panel.scroll_into_view();
                let _ = panel.focus();
            }
        })
    };

    let week = board.current_week;
    let before = board.previous_week;
    let suggestion = board.suggestion.as_ref().and_then(|hint| Some((hint.clone(), hint.label()?, suggestion_route(hint)?)));
    html! {
        <main class="sp-page pg-page ac-page" id="main-content">
            <header class="ac-header">
                <h1>{"Activity"}</h1>
                <p class="ac-private" id="ac-private">
                    {"Private to you. A day counts once you were dealt into a hand that was completed, in any cash game or tournament. Dates are UTC days. This is not chips, a prize, experience or a ranking, and missing a day costs nothing."}
                </p>
            </header>

            if let Some(failure) = engagement::failure() {
                // A newer read failed: what is shown is the last board that arrived.
                <p class="ac-stale" id="ac-stale" role="status">
                    { format!("This could not be brought up to date: {} Shown as of {} UTC.", failure.text(), crate::services::support_service::millis_text(board.server_time as f64).replace('T', " ").trim_end_matches('Z')) }
                    {" "}
                    <button type="button" class="btn-link" id="ac-retry" onclick={Callback::from(|_| engagement::refresh())}>{"Try again"}</button>
                </p>
            }

            <section class="pg-card ac-card ac-weeks" aria-labelledby="ac-weeks-title">
                <h2 id="ac-weeks-title">{"This week and last week"}</h2>
                <p class="ac-comparison" id="ac-comparison">{ board.comparison() }</p>
                <dl class="ac-figures">
                    <div class="ac-figure" id="ac-this-week">
                        <dt>{ format!("This week ({} to {})", short_date(week.starts_at), short_date(week.last_day())) }</dt>
                        <dd>{ format!("{} played, {}", days_text(week.active_days), hands_text(week.hands)) }</dd>
                    </div>
                    <div class="ac-figure" id="ac-last-week">
                        <dt>{ format!("Last week ({} to {})", short_date(before.starts_at), short_date(before.last_day())) }</dt>
                        <dd>{ format!("{} played, {}", days_text(before.active_days), hands_text(before.hands)) }</dd>
                    </div>
                    <div class="ac-figure" id="ac-streak">
                        <dt>{"Streak"}</dt>
                        <dd>
                            { if board.streak_current > 0 { format!("{} in a row", days_text(board.streak_current)) } else { "None running".to_string() } }
                            <span class="ac-figure-note">{ format!("Best in these 28 days: {}", days_text(board.streak_best)) }</span>
                        </dd>
                    </div>
                    <div class="ac-figure" id="ac-recent">
                        <dt>{"Last 28 days"}</dt>
                        <dd>{ format!("{} played, {}", days_text(board.recent.active_days), hands_text(board.recent.hands)) }</dd>
                    </div>
                </dl>
                if board.streak_current > 0 && board.today().is_some_and(|day| day.hands == 0) {
                    <p class="pg-note ac-note" id="ac-streak-note">{"You have not played today yet. The streak stays as it is until midnight UTC."}</p>
                }
                if let Some((hint, label, route)) = suggestion {
                    <p class="ac-suggestion" id="ac-suggestion" data-suggestion={format!("{:?}", hint)}>
                        if matches!(hint, Suggestion::ViewGoal | Suggestion::SetGoal) {
                            <a href="#ac-goal" onclick={to_goal}>{ label }</a>
                        } else {
                            <Link<AppRoute> to={route}>{ label }</Link<AppRoute>>
                        }
                    </p>
                }
            </section>

            <section class="pg-card ac-card" aria-labelledby="ac-calendar-title">
                <h2 id="ac-calendar-title">{"Last 28 days"}</h2>
                { calendar(&board) }
                <p class="pg-note ac-note">{"The number in a day is the hands you were dealt into that day."}</p>
            </section>

            <section class="pg-card ac-card" id="ac-goal" aria-labelledby="ac-goal-title" tabindex="-1" ref={goal_panel}>
                <h2 id="ac-goal-title">{"Weekly goal and recap"}</h2>
                if let Some(goal) = board.goal {
                    <div
                        class={classes!("ac-goal-progress", goal.met.then_some("met"))}
                        id="ac-goal-progress"
                        role="progressbar"
                        aria-label="Days played towards this week's goal"
                        aria-valuemin="0"
                        aria-valuemax={goal.days.to_string()}
                        aria-valuenow={week.active_days.min(goal.days).to_string()}
                        aria-valuetext={goal_text(&board).unwrap_or_default()}
                    >
                        <span class="ac-goal-fill" style={format!("width: {}%", (week.active_days.min(goal.days) * 100) / goal.days.max(1))}></span>
                    </div>
                    <p class="ac-goal-text" id="ac-goal-text">{ goal_text(&board).unwrap_or_default() }</p>
                } else {
                    <p class="ac-goal-text" id="ac-goal-text">{"No weekly goal. A goal is only a number for yourself: days in a week (Monday to Sunday, UTC) on which you play at least one hand."}</p>
                }
                <form class="ac-form" id="ac-form" onsubmit={on_save}>
                    <div class="ac-field">
                        <label for="ac-goal-days">{"Days a week"}</label>
                        <select class="form-input" id="ac-goal-days" onchange={on_goal} disabled={busy}>
                            <option value="" selected={goal_now.is_none()}>{"No goal"}</option>
                            { for (1..=7u8).map(|days| html! {
                                <option value={days.to_string()} selected={goal_now == Some(days)}>{ days_text(u32::from(days)) }</option>
                            }) }
                        </select>
                    </div>
                    <div class="ac-field ac-check">
                        <input type="checkbox" id="ac-weekly-recap" checked={recap_now} onchange={on_recap} disabled={busy} />
                        <label for="ac-weekly-recap">{"Send me a recap of my week each Monday (to my notifications, never by email)"}</label>
                    </div>
                    <p class="pg-note ac-note" id="ac-recap-next">
                        { match (server.weekly_recap, server.next_recap_at) {
                            (true, Some(next)) => format!("Weekly recaps are on. The next one is due from {} UTC, if you played that week. It can arrive a little later, and not at all while progress notifications are switched off.", date_text(next)),
                            (true, None) => "Weekly recaps are on.".to_string(),
                            (false, _) => "Weekly recaps are off. A week without a hand is skipped, and progress notifications must be on for a recap to arrive.".to_string(),
                        } }
                    </p>
                    <div class="ac-actions">
                        <button type="submit" class="btn btn-primary" id="ac-save" disabled={busy || !changed}>
                            { if busy { "Saving…" } else { "Save" } }
                        </button>
                        { match &*saving {
                            Saved::Done(text) if !changed => html! { <span class="ac-saved" id="ac-saved" role="status">{ text.clone() }</span> },
                            Saved::Refused(refusal) => html! { <span class="ac-refused" id="ac-save-failed" role="alert">{ format!("{} Your choices are still in the form.", refusal.text()) }</span> },
                            _ => html! {},
                        } }
                    </div>
                </form>
            </section>

            <section class="pg-card ac-card" aria-labelledby="ac-recap-title">
                <h2 id="ac-recap-title">{"Save a recap"}</h2>
                <p class="pg-note ac-note">
                    {"Saves a summary of today and the six days before to your notifications. One is kept per week: saving again in the same week shows the first one. Saving one does not switch weekly recaps on."}
                </p>
                <div class="ac-actions">
                    <button type="button" class="btn btn-secondary" id="ac-recap-save" onclick={on_recap_save} disabled={*recap == Saved::Working}>
                        { if *recap == Saved::Working { "Saving…" } else { "Save a recap" } }
                    </button>
                </div>
                { match (&*recap, &*saved_recap) {
                    (Saved::Refused(refusal), _) => html! {
                        <p class="ac-refused" id="ac-recap-failed" role="alert">
                            { refusal.text() }
                            if *refusal == Refusal::RecapDisabled {
                                {" "}
                                <Link<AppRoute> to={AppRoute::Profile}>{"Notification settings are on your profile page"}</Link<AppRoute>>
                                {"."}
                            }
                        </p>
                    },
                    (Saved::Done(_), Some(snapshot)) => html! {
                        <p class="ac-saved" id="ac-recap-saved" role="status">
                            {"Saved to your notifications. "}
                            { snapshot.sentence() }
                            {" "}
                            <Link<AppRoute> to={AppRoute::Notifications}>{"Open notifications"}</Link<AppRoute>>
                        </p>
                    },
                    _ => html! {},
                } }
            </section>
        </main>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weekdays_start_on_monday() {
        // 28 Dec 2026 is a Monday; 1 Jan 1970 was a Thursday.
        assert_eq!(weekday(1_798_416_000_000), 0);
        assert_eq!(weekday(1_798_416_000_000 + 6 * DAY_MS), 6);
        assert_eq!(weekday(0), 3);
    }

    #[test]
    fn a_suggestion_is_only_ever_a_page() {
        assert!(suggestion_route(&Suggestion::ExploreTables) == Some(AppRoute::Lobby));
        assert!(suggestion_route(&Suggestion::ReviewHistory) == Some(AppRoute::Hands));
        assert!(suggestion_route(&Suggestion::ReviewChallenges) == Some(AppRoute::Challenges));
        assert!(suggestion_route(&Suggestion::SetGoal) == Some(AppRoute::Activity));
        assert!(suggestion_route(&Suggestion::ViewGoal) == Some(AppRoute::Activity));
        assert!(suggestion_route(&Suggestion::Other("deposit_now".to_string())) == None);
    }
}
