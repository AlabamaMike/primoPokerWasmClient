// The site-wide service notice (Phase 7A) and the hook pages use to follow
// the launch status.
//
// The bar shows a scheduled maintenance window with a countdown, a running
// one with the time it should end, and a suspension of chip movements. It
// sits in the page flow under the header: it never covers the table, the
// action clock or a hand result, and at a table it is one compact line.
// The staff's message is shown as plain text.
use gloo_events::EventListener;
use gloo_timers::callback::Interval;
use yew::prelude::*;

use crate::services::status_service::{self as status, Maintenance};

/// Re-render the calling component whenever the launch status changes
/// (`primo-status`), and make sure it has been asked for once.
#[hook]
pub fn use_status() {
    let update = use_force_update();
    use_effect_with((), move |_| {
        if status::status().is_none() {
            status::refresh();
        }
        let window = web_sys::window().expect("window");
        let listener = EventListener::new(&window, status::STATUS_EVENT, move |_| update.force_update());
        move || drop(listener)
    });
}

/// At a table the notice is pinned from this long before the start.
const PIN_BEFORE_S: i64 = 600;

/// How far from the top a pinned notice sits: under the header when the
/// header itself stays at the top of the window, at the very top otherwise.
fn header_bottom() -> i32 {
    let found = web_sys::window().and_then(|window| {
        let header = window.document()?.query_selector("header.app-header").ok()??;
        let position = window.get_computed_style(&header).ok()??.get_property_value("position").ok()?;
        matches!(position.as_str(), "sticky" | "fixed").then(|| wasm_bindgen::JsCast::dyn_ref::<web_sys::HtmlElement>(&header).map_or(0, web_sys::HtmlElement::offset_height))
    });
    found.unwrap_or(0).max(0)
}

/// "14:30 UTC" for a Unix-millisecond time.
fn clock(millis: i64) -> String {
    chrono::DateTime::<chrono::Utc>::from_timestamp_millis(millis)
        .map(|moment| moment.format("%-d %b, %H:%M UTC").to_string())
        .unwrap_or_default()
}

/// The words of the maintenance notice: headline, what it means, and the
/// staff's message when there is one.
pub(crate) fn maintenance_lines(window: &Maintenance, at_table: bool) -> (String, &'static str) {
    let effect = match (window.active, at_table) {
        (false, true) => "The hand in play will be finished; after that the table settles and chips go back to wallets.",
        (false, false) => "From then on no new seats, games, registrations or chip movements until it ends. Hands in play are finished first.",
        (true, true) => "Your hand is finished first. Then the table settles and your chips go back to your wallet.",
        (true, false) => "New seats, games, registrations, chip movements and chat are paused. Hands in play are finished first.",
    };
    (window.headline(), effect)
}

#[derive(Properties, PartialEq)]
pub struct StatusBarProps {
    /// True on a table page: one compact line, nothing taken from the table.
    #[prop_or_default]
    pub at_table: bool,
}

#[function_component(StatusBar)]
pub fn status_bar(props: &StatusBarProps) -> Html {
    use_status();
    // The countdown: once a second while a window is known. The server's
    // clock is `serverTime` plus the time passed here, so this only redraws.
    {
        let update = use_force_update();
        use_effect_with((), move |_| {
            let tick = Interval::new(1_000, move || {
                if status::status().is_some_and(|known| known.window.is_some()) {
                    update.force_update();
                }
            });
            // Back from the background: timers may have slept through a boundary.
            let window = web_sys::window().expect("window");
            let focus = EventListener::new(&window, "focus", |_| {
                if status::status().is_some_and(|known| known.window.is_some() || known.financial_freeze) {
                    status::refresh();
                }
            });
            move || {
                drop(tick);
                drop(focus);
            }
        });
    }

    let maintenance = status::maintenance();
    let freeze = status::financial_freeze();
    // At a table the page scrolls to the seat and the action bar, and the
    // notice would scroll away with it. While maintenance is running or
    // about to start it therefore stays as a slim strip directly under the
    // header (which stays too). It takes one line from the top and never
    // reaches the cards, the clock or the action bar at the bottom.
    let pinned = props.at_table && maintenance.as_ref().is_some_and(|window| window.active || window.seconds_until_start <= PIN_BEFORE_S);
    {
        // The header's height changes with the width.
        let update = use_force_update();
        use_effect_with(pinned, move |pinned| {
            let listener = pinned.then(|| {
                let window = web_sys::window().expect("window");
                EventListener::new(&window, "resize", move |_| update.force_update())
            });
            move || drop(listener)
        });
    }
    if maintenance.is_none() && !freeze {
        return html! {};
    }
    let pin_style = pinned.then(|| format!("top:{}px", header_bottom()));
    html! {
        <div class={classes!("status-bar", props.at_table.then_some("at-table"), pinned.then_some("pinned"))} id="status-bar"
            style={pin_style} data-pinned={pinned.to_string()}>
            if let Some(window) = &maintenance {
                { maintenance_notice(window, props.at_table, pinned) }
            }
            if freeze {
                // During active maintenance the freeze adds nothing the
                // maintenance notice has not said.
                if !maintenance.as_ref().is_some_and(|window| window.active) {
                    <p class="status-notice freeze" id="status-freeze" role="status" data-state="freeze">
                        <strong>{"Chip movements are suspended. "}</strong>
                        <span class="status-detail">
                            {"No deposits, transfers, cash-outs or new buy-ins for now. Balances are safe and still shown; to take chips off a table, leave the table."}
                        </span>
                    </p>
                }
            }
        </div>
    }
}

fn maintenance_notice(window: &Maintenance, at_table: bool, pinned: bool) -> Html {
    let (_, effect) = maintenance_lines(window, at_table);
    // The bold words say which state it is; the rest is the countdown.
    // Pinned at a table there is one short line for a phone's width, and
    // the bold words are kept for screen readers only.
    let headline = match (window.active, pinned) {
        (true, false) => format!("Play should resume in about {}.", window.countdown()),
        (true, true) => format!("Maintenance in progress: about {} left", window.countdown()),
        (false, _) => format!("Maintenance starts in {}.", window.countdown()),
    };
    let state = if window.active { "active" } else { "scheduled" };
    // The countdown changes every second: only the headline's wording is
    // announced (when the state changes), not each tick.
    html! {
        <p class={classes!("status-notice", "maintenance", state)} id="status-maintenance" data-state={state}
            data-start={window.start.to_string()} data-end={window.end.to_string()}>
            <strong class={classes!(pinned.then_some("sr-only"))} role="status" aria-live="polite" aria-atomic="true">
                { if window.active { "Maintenance is in progress. " } else { "Maintenance is coming. " } }
            </strong>
            <span class="status-countdown" data-testid="status-countdown" aria-hidden="true">{headline}</span>
            <span class="sr-only">
                { if window.active { format!("It should end at {}.", clock(window.end)) } else { format!("It starts at {}.", clock(window.start)) } }
            </span>
            {" "}
            <span class="status-detail">{effect}</span>
            if !window.message.is_empty() {
                {" "}
                <span class="status-message" data-testid="status-message">{format!("“{}”", window.message)}</span>
            }
            <span class="status-times">
                { if window.active { format!(" Ends {}.", clock(window.end)) } else { format!(" {} to {}.", clock(window.start), clock(window.end)) } }
            </span>
        </p>
    }
}

/// One line for a control that the launch status switches off: the reason,
/// as a note next to the control.
#[derive(Properties, PartialEq)]
pub struct BlockedNoteProps {
    pub reason: AttrValue,
    #[prop_or_default]
    pub id: Option<AttrValue>,
}

#[function_component(BlockedNote)]
pub fn blocked_note(props: &BlockedNoteProps) -> Html {
    html! { <p class="status-blocked" id={props.id.clone()} role="note" data-testid="status-blocked">{props.reason.clone()}</p> }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(active: bool) -> Maintenance {
        Maintenance { message: "Scheduled service update".into(), start: 1_800_000_060_000, end: 1_800_000_660_000, active, seconds_until_start: if active { 0 } else { 250 }, seconds_until_end: 610 }
    }

    #[test]
    fn the_notice_says_when_and_what_it_means() {
        let (headline, effect) = maintenance_lines(&window(false), false);
        assert_eq!(headline, "Maintenance starts in 4 min 10 s.");
        assert!(effect.contains("Hands in play are finished first"));
        let (headline, effect) = maintenance_lines(&window(true), true);
        assert_eq!(headline, "Maintenance is in progress. Play should resume in about 10 min 10 s.");
        assert!(effect.contains("Your hand is finished first") && effect.contains("wallet"));
        assert!(maintenance_lines(&window(false), true).1.contains("hand in play will be finished"));
        assert_eq!(clock(1_800_000_060_000), "15 Jan, 08:01 UTC");
    }
}
