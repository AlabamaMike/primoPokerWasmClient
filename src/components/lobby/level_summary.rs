// The signed-in player's level in one line, for the lobby header:
// "Level 3 · 140 XP to next", linking to the progress page.
//
// Everything shown is the server's own answer (`GET /api/players/me/progression`,
// read through the shared progression service, which keeps one copy for the
// whole app): nothing is worked out here. XP and levels are decoration; the
// line sits apart from the bankroll and never uses its wording or colours.
use yew::prelude::*;
use yew_router::prelude::*;

use crate::services::progression_service::{self, Progression, PROGRESS_EVENT};
use crate::types::AppRoute;

/// "Level 3 · 140 XP to next" (or "Level 20 · 4,300 XP" when the server
/// reports no further level).
pub fn summary_text(level: u64, xp: u64, xp_to_next: u64, has_next: bool) -> String {
    let number = |value: u64| super::lobby_data::format_chips(value.min(i64::MAX as u64) as i64);
    if has_next {
        format!("Level {} · {} XP to next", level, number(xp_to_next))
    } else {
        format!("Level {} · {} XP", level, number(xp))
    }
}

#[function_component(LevelSummary)]
pub fn level_summary() -> Html {
    // What the app already knows paints at once; the read below corrects it.
    let progress = use_state(progression_service::latest);
    {
        let progress = progress.clone();
        use_effect_with((), move |_| {
            let read = {
                let progress = progress.clone();
                move || {
                    let progress = progress.clone();
                    wasm_bindgen_futures::spawn_local(async move {
                        // A failed read keeps what is shown (or nothing).
                        if let Ok(latest) = progression_service::my_progression().await {
                            progress.set(Some(latest));
                        }
                    });
                }
            };
            read();
            // Fired by the app when a hand, a tournament or a notification
            // says the player's progress moved.
            let listener = web_sys::window()
                .map(|window| gloo_events::EventListener::new(&window, PROGRESS_EVENT, move |_| read()));
            move || drop(listener)
        });
    }
    // The statistics link needs no data of its own, so it shows even when
    // the progress read failed.
    let statistics = html! {
        <Link<AppRoute> to={AppRoute::Statistics} classes="lobby-statistics-link">{"Statistics"}</Link<AppRoute>>
    };
    let Some(progress): Option<Progression> = (*progress).clone() else {
        return html! { <span class="lobby-level-row">{statistics}</span> };
    };
    let text = summary_text(progress.level, progress.xp, progress.xp_to_next_level, progress.has_next_level());
    html! {
        <span class="lobby-level-row">
            <Link<AppRoute> to={AppRoute::Progress} classes="lobby-level-summary">
                <span class="lobby-level-text">{text}</span>
                <span class="lobby-level-bar" aria-hidden="true">
                    <span class="lobby-level-fill" style={format!("width: {:.0}%", (progress.level_fraction() * 100.0).clamp(0.0, 100.0))}></span>
                </span>
                <span class="sr-only">{" Open your progress and badges."}</span>
            </Link<AppRoute>>
            {statistics}
        </span>
    }
}

#[cfg(test)]
mod tests {
    use super::summary_text;

    #[test]
    fn summary_reads_the_servers_numbers() {
        assert_eq!(summary_text(1, 10, 90, true), "Level 1 · 90 XP to next");
        assert_eq!(summary_text(12, 7800, 1200, true), "Level 12 · 1,200 XP to next");
        assert_eq!(summary_text(20, 19000, 0, false), "Level 20 · 19,000 XP");
    }
}
