// /statistics: the signed-in player's own results and betting figures for
// a format, game, scope and period. The filters live in the page address,
// so a reload or a shared link shows the same view (of the reader's own
// play: a report always belongs to whoever is signed in). The report is
// held in this component only and is dropped on sign-out, on an account
// change and when the page closes. Nothing is written to browser storage.
use std::cell::RefCell;
use std::rc::Rc;

use gloo_events::EventListener;
use gloo_timers::callback::Timeout;
use gloo_timers::future::TimeoutFuture;
use wasm_bindgen_futures::spawn_local;
use web_sys::{HtmlInputElement, HtmlSelectElement};
use yew::prelude::*;
use yew_router::prelude::*;

use super::chart::{period_words, TrendChart, Unit};
use crate::services::statistics_service::{
    self as statistics, check_dates, count_text, date_of, date_words, percent_text, position_words, ratio_text,
    sample_text, signed_rate_text, signed_text, today_from, Failure, Filters, Format, Game, Interval, Metrics,
    Outcome, Period, Problem, Report, Scope, Tickets,
};
use crate::services::{api, auth_service, progression_service};
use crate::types::AppRoute;

/// What the page shows besides (or instead of) a report.
#[derive(Clone, PartialEq)]
enum Phase {
    Loading,
    /// 202: the server is putting the report together.
    Preparing,
    Ready,
    /// 429: seconds left before the next request may go out.
    Limited(u32),
    /// 503: seconds until the next automatic retry, or `None` when the
    /// automatic retries are used up.
    Unavailable(Option<u32>),
    SignedOut,
    Failed(String),
}

/// Bookkeeping that must not cause a render.
#[derive(Default)]
struct Control {
    tickets: Tickets,
    /// When the last request went out (Unix ms).
    last_request_ms: f64,
    /// A request is on its way or waiting to be repeated.
    busy: bool,
    /// No background refresh before this time (after a 429).
    quiet_until_ms: f64,
    /// A refresh that waits for the ten seconds to pass.
    pending: Option<Timeout>,
    /// The account the report on screen belongs to.
    owner: Option<String>,
    /// Counts the times the same filters were asked for again.
    round: u32,
}

impl Control {
    fn next_round(&mut self) -> u32 {
        self.round = self.round.wrapping_add(1);
        self.round
    }
}

fn now_ms() -> f64 {
    js_sys::Date::now()
}

fn owner_now() -> Option<String> {
    api::access_token()?;
    auth_service::stored_user().map(|user| user.id.to_string())
}

fn unit_of(query: &str) -> Unit {
    let chips = query.trim_start_matches('?').split('&').any(|pair| pair == "unit=chips");
    if chips {
        Unit::Chips
    } else {
        Unit::BigBlinds
    }
}

fn query_pairs(filters: &Filters, unit: Unit) -> Vec<(&'static str, String)> {
    let mut pairs = filters.pairs();
    if unit == Unit::Chips {
        pairs.push(("unit", "chips".to_string()));
    }
    pairs
}

/// The filters of a remembered statistics address, checked and written out
/// again, for returning to the page after signing in.
pub fn clean_query(query: &str) -> Vec<(&'static str, String)> {
    let (filters, _) = Filters::from_query(query, today_from(now_ms()));
    query_pairs(&filters, unit_of(query))
}

/// Which filter a refusal by the server most likely concerns. The server
/// sends one message for every cause, and this page only sends values it
/// has checked, so what is left is a date that went out of range (the UTC
/// day changed, or the clock here is wrong).
fn refused_filter(filters: &Filters) -> &'static str {
    match filters.period {
        Period::Custom { .. } => "The dates",
        Period::Days(days) if days != statistics::DEFAULT_DAYS => "The period",
        Period::Days(_) => "One of the filters",
    }
}

fn hands(count: u64) -> String {
    if count == 1 {
        "1 hand".to_string()
    } else {
        format!("{} hands", count_text(count))
    }
}

struct Figure {
    id: &'static str,
    label: &'static str,
    value: String,
    sample: String,
    hint: &'static str,
}

fn figures(m: &Metrics, tournament: bool) -> Vec<Figure> {
    let chips = if tournament { "playing chips" } else { "chips" };
    vec![
        Figure {
            id: "st-hands",
            label: "Hands played",
            value: count_text(m.hands_played),
            sample: format!("{} with a complete action record", count_text(m.tracked_hands)),
            hint: "",
        },
        Figure {
            id: "st-won",
            label: "Hands won",
            value: percent_text(m.hands_won_percent),
            sample: sample_text(m.hands_won, m.hands_played, "hands"),
            hint: "Hands in which you were paid any part of a pot.",
        },
        Figure {
            id: "st-net-chips",
            label: if tournament { "Net playing chips" } else { "Net chips" },
            value: signed_text(m.net_chips),
            sample: format!("{} over {}", chips, hands(m.hands_played)),
            hint: if tournament {
                "Tournament chips won and lost in play. Entry fees and prizes are not part of this."
            } else {
                "Chips won minus chips put in. Bets returned uncalled are not counted either way."
            },
        },
        Figure {
            id: "st-net-bb",
            label: "Net big blinds",
            value: signed_text(m.net_big_blinds),
            sample: format!("big blinds over {}", hands(m.hands_played)),
            hint: "Each hand's result divided by its big blind, so tables of different stakes compare.",
        },
        Figure {
            id: "st-bb100",
            label: "Big blinds per 100 hands",
            value: signed_rate_text(m.big_blinds_per_100),
            sample: format!("over {}", hands(m.hands_played)),
            hint: "",
        },
        Figure {
            id: "st-vpip",
            label: "VPIP",
            value: percent_text(m.vpip),
            sample: sample_text(m.vpip_hands, m.tracked_hands, "tracked hands"),
            hint: "Hands in which you chose to put chips in before the flop. Posting a blind does not count.",
        },
        Figure {
            id: "st-pfr",
            label: "PFR",
            value: percent_text(m.pfr),
            sample: sample_text(m.pfr_hands, m.tracked_hands, "tracked hands"),
            hint: "Hands in which you raised before the flop.",
        },
        Figure {
            id: "st-af",
            label: "Aggression factor",
            value: ratio_text(m.aggression_factor),
            sample: format!(
                "{} bets and raises to {}",
                count_text(m.bets + m.raises),
                if m.calls == 1 { "1 call".to_string() } else { format!("{} calls", count_text(m.calls)) }
            ),
            hint: "Bets and raises divided by calls, after the flop. A ratio, not a percentage; no calls, no ratio.",
        },
        Figure {
            id: "st-afq",
            label: "Aggression frequency",
            value: percent_text(m.aggression_frequency),
            sample: sample_text(m.bets + m.raises, m.aggression_sample(), "bets, raises, calls and folds"),
            hint: "The share of your actions after the flop that were a bet or a raise. Checks are left out.",
        },
        Figure {
            id: "st-wtsd",
            label: "Went to showdown",
            value: percent_text(m.went_to_showdown),
            sample: sample_text(m.showdowns, m.flops_seen, "flops seen"),
            hint: "",
        },
        Figure {
            id: "st-wsd",
            label: "Won at showdown",
            value: percent_text(m.won_at_showdown),
            sample: sample_text(m.showdown_wins, m.showdowns, "showdowns"),
            hint: "",
        },
    ]
}

/// A rate with its sample under it, for a table cell.
fn cell(label: &'static str, value: String, part: u64, whole: u64) -> Html {
    html! {
        <td class="num" data-label={label}>
            <span class="st-rate">{ value }</span>
            <span class="st-n">{ format!("{} of {}", count_text(part), count_text(whole)) }</span>
        </td>
    }
}

fn summary_card(report: &Report) -> Html {
    let m = &report.summary;
    html! {
        <section class="pg-card st-summary" aria-labelledby="st-summary-title">
            <h2 id="st-summary-title">{"Summary"}</h2>
            <dl class="st-figures">
                { for figures(m, report.is_tournament()).into_iter().map(|figure| html! {
                    <div class="st-figure" id={figure.id}>
                        <dt>{ figure.label }</dt>
                        <dd>
                            <span class="st-value">{ figure.value }</span>
                            <span class="st-sample">{ figure.sample }</span>
                            if !figure.hint.is_empty() {
                                <span class="st-hint">{ figure.hint }</span>
                            }
                        </dd>
                    </div>
                }) }
            </dl>
            if m.partly_tracked() {
                <p class="pg-note" id="st-coverage">
                    { format!(
                        "The betting figures (VPIP, PFR, aggression and showdowns) cover {} of your {}: the other {} no complete action record. Hands played, hands won and the net result count every hand.",
                        count_text(m.tracked_hands),
                        hands(m.hands_played),
                        if m.hands_played - m.tracked_hands == 1 { "1 has".to_string() } else { format!("{} have", count_text(m.hands_played - m.tracked_hands)) },
                    ) }
                </p>
            }
            <p class="pg-note">
                {"A dash means there was nothing to measure yet; 0 means it was measured and came to zero. Small samples swing widely, so read each figure with the count under it."}
            </p>
            if report.is_tournament() {
                <p class="pg-note" id="st-tournament-note">
                    {"Tournament results here are playing chips only. They are not prizes, entry fees or anything in your wallet."}
                </p>
            } else {
                <p class="pg-note">
                    {"Chips here are table results over the period, not a wallet balance."}
                </p>
            }
        </section>
    }
}

fn positions_card(report: &Report) -> Html {
    // In the order the server sent them: round the table from the button,
    // with hands whose seats were not recorded last.
    let rows = &report.positions;
    html! {
        <section class="pg-card" aria-labelledby="st-positions-title">
            <h2 id="st-positions-title">{"By position"}</h2>
            <table class="cl-table st-table st-stack" id="st-positions">
                <caption class="sr-only">{"Results and betting figures by seat position, round the table starting at the button. A position with no hands has no row. Each rate has its sample under it."}</caption>
                <thead>
                    <tr>
                        <th scope="col">{"Position"}</th>
                        <th scope="col" class="num">{"Hands"}</th>
                        <th scope="col" class="num"><abbr title="Net big blinds">{"Net BB"}</abbr></th>
                        <th scope="col" class="num"><abbr title="Big blinds won per 100 hands">{"BB / 100"}</abbr></th>
                        <th scope="col" class="num"><abbr title="Hands in which you chose to put chips in before the flop">{"VPIP"}</abbr></th>
                        <th scope="col" class="num"><abbr title="Hands in which you raised before the flop">{"PFR"}</abbr></th>
                        <th scope="col" class="num"><abbr title="Aggression frequency: bets and raises as a share of bets, raises, calls and folds after the flop">{"Aggression freq."}</abbr></th>
                        <th scope="col" class="num">{"Won at showdown"}</th>
                    </tr>
                </thead>
                <tbody>
                    { for rows.iter().map(|row| {
                        let m = &row.metrics;
                        let words = position_words(&row.position);
                        html! {
                            <tr data-position={row.position.clone()}>
                                <th scope="row">
                                    <span class="st-position">{ row.position.clone() }</span>
                                    if !words.is_empty() {
                                        <span class="st-n">{ words }</span>
                                    }
                                </th>
                                <td class="num" data-label="Hands">{ count_text(m.hands_played) }</td>
                                <td class="num" data-label="Net big blinds">{ signed_text(m.net_big_blinds) }</td>
                                <td class="num" data-label="Big blinds per 100 hands">{ signed_rate_text(m.big_blinds_per_100) }</td>
                                { cell("VPIP", percent_text(m.vpip), m.vpip_hands, m.tracked_hands) }
                                { cell("PFR", percent_text(m.pfr), m.pfr_hands, m.tracked_hands) }
                                { cell("Aggression frequency", percent_text(m.aggression_frequency), m.bets + m.raises, m.aggression_sample()) }
                                { cell("Won at showdown", percent_text(m.won_at_showdown), m.showdown_wins, m.showdowns) }
                            </tr>
                        }
                    }) }
                </tbody>
            </table>
            <p class="pg-note" id="st-positions-key">
                {"Net BB: net big blinds. BB / 100: big blinds won per 100 hands. VPIP: hands in which you chose to put chips in before the flop. PFR: hands in which you raised before the flop. Aggression freq.: bets and raises as a share of your bets, raises, calls and folds after the flop. Under each rate is the count it comes from."}
            </p>
        </section>
    }
}

fn street_words(street: &str) -> String {
    match street {
        "flop" => "Flop".to_string(),
        "turn" => "Turn".to_string(),
        "river" => "River".to_string(),
        other => crate::utils::format::field_label(other),
    }
}

fn streets_card(report: &Report) -> Html {
    html! {
        <section class="pg-card" aria-labelledby="st-streets-title">
            <h2 id="st-streets-title">{"By street"}</h2>
            <table class="cl-table st-table st-stack" id="st-streets">
                <caption class="sr-only">{"Your actions after the flop, by street."}</caption>
                <thead>
                    <tr>
                        <th scope="col">{"Street"}</th>
                        <th scope="col" class="num">{"Bets"}</th>
                        <th scope="col" class="num">{"Raises"}</th>
                        <th scope="col" class="num">{"Calls"}</th>
                        <th scope="col" class="num">{"Checks"}</th>
                        <th scope="col" class="num">{"Folds"}</th>
                        <th scope="col" class="num">{"Aggression factor"}</th>
                        <th scope="col" class="num"><abbr title="Aggression frequency: bets and raises as a share of bets, raises, calls and folds">{"Aggression freq."}</abbr></th>
                    </tr>
                </thead>
                <tbody>
                    { for report.streets.iter().map(|row| html! {
                        <tr data-street={row.street.clone()}>
                            <th scope="row">{ street_words(&row.street) }</th>
                            <td class="num" data-label="Bets">{ count_text(row.bets) }</td>
                            <td class="num" data-label="Raises">{ count_text(row.raises) }</td>
                            <td class="num" data-label="Calls">{ count_text(row.calls) }</td>
                            <td class="num" data-label="Checks">{ count_text(row.checks) }</td>
                            <td class="num" data-label="Folds">{ count_text(row.folds) }</td>
                            <td class="num" data-label="Aggression factor">
                                <span class="st-rate">{ ratio_text(row.aggression_factor) }</span>
                                <span class="st-n">{ format!("{} to {}", count_text(row.bets + row.raises), count_text(row.calls)) }</span>
                            </td>
                            { cell("Aggression frequency", percent_text(row.aggression_frequency), row.bets + row.raises, row.aggression_sample()) }
                        </tr>
                    }) }
                </tbody>
            </table>
            <p class="pg-note">{"A bet opens the betting on a street; a raise answers a bet. The factor is bets and raises to calls; the frequency leaves checks out."}</p>
        </section>
    }
}

/// A trend table with more rows than this scrolls inside its own box.
const LONG_TABLE_ROWS: usize = 31;

fn trends_card(report: &Report, unit: Unit, on_unit: &Callback<Unit>) -> Html {
    let tournament = report.is_tournament();
    let unit_short = match unit {
        Unit::BigBlinds => "BB",
        Unit::Chips if tournament => "playing chips",
        Unit::Chips => "chips",
    };
    let grouping = Interval::from_wire(&report.interval).unwrap_or_default();
    let grouping_words = match grouping {
        Interval::Day => "by day",
        Interval::Week => "by week (Monday to Sunday, UTC)",
        Interval::Month => "by month (UTC)",
    };
    let choose = |to: Unit| on_unit.reform(move |_: Event| to);
    html! {
        <section class="pg-card st-trend" aria-labelledby="st-trend-title">
            <div class="st-trend-head">
                <h2 id="st-trend-title">{ format!("Trend {}", grouping_words) }</h2>
                <fieldset class="st-units" id="st-units">
                    <legend>{"Show the result in"}</legend>
                    <label>
                        <input type="radio" name="st-unit" id="st-unit-bb" value="bb" checked={unit == Unit::BigBlinds} onchange={choose(Unit::BigBlinds)} />
                        <span>{"Big blinds"}</span>
                    </label>
                    <label>
                        <input type="radio" name="st-unit" id="st-unit-chips" value="chips" checked={unit == Unit::Chips} onchange={choose(Unit::Chips)} />
                        <span>{ if tournament { "Playing chips" } else { "Chips" } }</span>
                    </label>
                </fieldset>
            </div>
            <TrendChart rows={report.trends.clone()} {unit} {tournament} />
            if grouping != Interval::Day {
                <p class="pg-note">{"The first and last periods stop at the dates you chose, so they can be shorter than a full week or month."}</p>
            }
            <details class="st-data" id="st-data" open={report.trends.len() <= 14}>
                <summary>{ format!("The trend as a table ({} {})", report.trends.len(), if report.trends.len() == 1 { "period" } else { "periods" }) }</summary>
                if report.trends.len() > LONG_TABLE_ROWS {
                    <p class="st-hint st-scroll-cue" id="st-scroll-cue">{ format!("The table has {} rows; scroll inside it to see them all.", report.trends.len()) }</p>
                }
                <div class={classes!("st-scroll", (report.trends.len() > LONG_TABLE_ROWS).then_some("st-scroll-long"))} tabindex="0" role="region" aria-label="Trend table">
                    <table class="cl-table st-table" id="st-trend-table">
                        <caption class="sr-only">{ format!("One row per period with the result in {}. Dates are UTC.", unit_short) }</caption>
                        <thead>
                            <tr>
                                <th scope="col">{"Period (UTC)"}</th>
                                <th scope="col" class="num">{"Hands"}</th>
                                <th scope="col" class="num">{ format!("Net {}", unit_short) }</th>
                                <th scope="col" class="num">{ format!("Running total, {}", unit_short) }</th>
                                <th scope="col" class="num">{"VPIP"}</th>
                                <th scope="col" class="num">{"PFR"}</th>
                            </tr>
                        </thead>
                        <tbody>
                            { for report.trends.iter().map(|row| {
                                let m = &row.metrics;
                                let (net, total) = match unit {
                                    Unit::BigBlinds => (m.net_big_blinds, row.cumulative_net_big_blinds),
                                    Unit::Chips => (m.net_chips, row.cumulative_net_chips),
                                };
                                html! {
                                    <tr data-start={row.start_date.clone()} data-end={row.end_date.clone()}>
                                        <th scope="row">{ period_words(row) }</th>
                                        <td class="num">{ count_text(m.hands_played) }</td>
                                        <td class="num">{ signed_text(net) }</td>
                                        <td class="num">{ signed_text(total) }</td>
                                        <td class="num">{ percent_text(m.vpip) }</td>
                                        <td class="num">{ percent_text(m.pfr) }</td>
                                    </tr>
                                }
                            }) }
                        </tbody>
                    </table>
                </div>
            </details>
        </section>
    }
}

fn resolved_line(report: &Report) -> Html {
    let days = report.day_count().unwrap_or(0);
    html! {
        <p class="st-resolved" id="st-resolved">
            <span class="st-resolved-label">{"Showing: "}</span>
            <span id="st-resolved-filters">{ report.selection_words() }</span>
            {" · "}
            <span id="st-resolved-dates" data-start={report.start_date.clone()} data-end={report.end_date.clone()}>
                { if report.start_date == report.end_date {
                    format!("{} (1 day)", date_words(&report.start_date))
                } else {
                    format!("{} to {} ({} days)", date_words(&report.start_date), date_words(&report.end_date), days)
                } }
            </span>
            {" · All dates are UTC, so a day here can start and end at a different hour than yours."}
        </p>
    }
}

fn empty_state(report: &Report) -> Html {
    let what = if report.is_tournament() { "tournament" } else { "cash game" };
    html! {
        <section class="sp-state-box st-empty" id="st-empty">
            <h2>{ format!("No {} hands in this selection yet", what) }</h2>
            <p>
                { "Once you finish a hand that matches the filters above, your results, betting figures and a trend appear here within moments." }
            </p>
            <p>
                { match (Scope::from_wire(&report.scope), report.day_count()) {
                    (Some(Scope::Club), _) => "Played outside a club? Choose \u{201c}Games outside clubs\u{201d} or \u{201c}All games, with clubs\u{201d} above.",
                    (Some(Scope::Standard), _) => "Played in a club? Choose \u{201c}All games, with clubs\u{201d} above.",
                    (_, Some(days)) if days < 90 => "Played longer ago? Choose a longer period above; statistics go back 90 days.",
                    _ => "Statistics go back 90 days.",
                } }
            </p>
            <p class="st-empty-links">
                if report.is_tournament() {
                    <Link<AppRoute> to={AppRoute::Tournaments} classes="btn btn-secondary btn-sm">{"See tournaments"}</Link<AppRoute>>
                } else {
                    <Link<AppRoute> to={AppRoute::Lobby} classes="btn btn-secondary btn-sm">{"Find a table"}</Link<AppRoute>>
                }
            </p>
        </section>
    }
}

#[function_component(StatisticsPage)]
pub fn statistics_page() -> Html {
    let location = use_location();
    let navigator = use_navigator();
    let query = location.as_ref().map(|location| location.query_str().to_string()).unwrap_or_default();
    let today = today_from(now_ms());
    let (filters, problems) = Filters::from_query(&query, today);
    let unit = unit_of(&query);

    let phase = use_state(|| Phase::Loading);
    // The report on screen and the filters it answers.
    let shown = use_state(|| None::<(Filters, Rc<Report>)>);
    // What was changed about the address or refused by the server.
    let notices = use_state(Vec::<Problem>::new);
    // The query key of the filter the server refused (`error.field`), for
    // marking its control.
    let refused = use_state(|| None::<&'static str>);
    // Bumped to ask again for the same filters.
    let again = use_state(|| 0u32);
    let control = use_mut_ref(Control::default);
    // The custom-dates form: open, start, end, problem.
    let custom_open = use_state(|| matches!(filters.period, Period::Custom { .. }));
    let draft = use_state(|| match &filters.period {
        Period::Custom { start, end } => (start.clone(), end.clone()),
        Period::Days(days) => (date_of(today - i64::from(*days) + 1), date_of(today)),
    });
    let draft_problem = use_state(|| None::<Problem>);

    // An address that could not be used as it stood: say what changed and
    // put the address right, so a reload or a copied link is clean.
    {
        let (notices, navigator, filters) = (notices.clone(), navigator.clone(), filters.clone());
        use_effect_with(problems.clone(), move |problems| {
            if !problems.is_empty() {
                notices.set(problems.clone());
                if let Some(navigator) = navigator {
                    let _ = navigator.replace_with_query(&AppRoute::Statistics, &query_pairs(&filters, unit));
                }
            }
        });
    }

    // One request chain per (filters, ask-again). Starting it takes a new
    // ticket, which makes every older answer and every waiting repeat stale.
    {
        let (phase, shown, notices, control, navigator) =
            (phase.clone(), shown.clone(), notices.clone(), control.clone(), navigator.clone());
        let refused = refused.clone();
        use_effect_with((filters.clone(), *again), move |(filters, _)| {
            let filters = filters.clone();
            let ticket = {
                let mut control = control.borrow_mut();
                control.pending = None;
                control.busy = true;
                control.owner = owner_now();
                control.tickets.take()
            };
            // A refresh of the same view keeps it on screen meanwhile.
            let background = matches!(&*shown, Some((kept, _)) if *kept == filters) && *phase == Phase::Ready;
            if !background {
                phase.set(Phase::Loading);
                if !matches!(&*shown, Some((kept, _)) if *kept == filters) {
                    shown.set(None);
                }
            }
            let chain = control.clone();
            spawn_local(async move {
                let current = |control: &Rc<RefCell<Control>>| control.borrow().tickets.is_current(ticket);
                let finish = |control: &Rc<RefCell<Control>>| control.borrow_mut().busy = false;
                let wait = |seconds: u32, show: Box<dyn Fn(u32)>| {
                    let control = chain.clone();
                    async move {
                        for left in (1..=seconds).rev() {
                            show(left);
                            TimeoutFuture::new(1_000).await;
                            if !control.borrow().tickets.is_current(ticket) {
                                return false;
                            }
                        }
                        true
                    }
                };
                let (mut repeats, mut outages, mut limited) = (0u32, 0usize, false);
                loop {
                    chain.borrow_mut().last_request_ms = now_ms();
                    let answer = statistics::fetch(&filters).await;
                    if !current(&chain) {
                        return;
                    }
                    match answer {
                        Ok(Outcome::Ready(report)) => {
                            shown.set(Some((filters.clone(), Rc::new(*report))));
                            phase.set(Phase::Ready);
                            break;
                        }
                        Ok(Outcome::Preparing(seconds)) => {
                            repeats += 1;
                            if repeats > statistics::PREPARING_MAX_REPEATS {
                                phase.set(Phase::Failed(
                                    "Your statistics are still being prepared. Try again in a minute.".to_string(),
                                ));
                                break;
                            }
                            // Never a partial report while it is prepared.
                            shown.set(None);
                            phase.set(Phase::Preparing);
                            TimeoutFuture::new(seconds * 1_000).await;
                            if !current(&chain) {
                                return;
                            }
                        }
                        Err(Failure::Limited(seconds)) => {
                            chain.borrow_mut().quiet_until_ms = now_ms() + f64::from(seconds) * 1_000.0;
                            if background {
                                // The view on screen stays; the next refresh waits.
                                break;
                            }
                            if limited {
                                // Asked once more after the wait and refused
                                // again: the player decides when to retry.
                                phase.set(Phase::Limited(0));
                                break;
                            }
                            limited = true;
                            let show = phase.clone();
                            if !wait(seconds, Box::new(move |left| show.set(Phase::Limited(left)))).await {
                                return;
                            }
                            phase.set(Phase::Loading);
                        }
                        Err(Failure::Unavailable) => {
                            if background {
                                break;
                            }
                            let Some(pause) = statistics::UNAVAILABLE_BACKOFF_MS.get(outages) else {
                                phase.set(Phase::Unavailable(None));
                                break;
                            };
                            outages += 1;
                            let show = phase.clone();
                            if !wait(pause / 1_000, Box::new(move |left| show.set(Phase::Unavailable(Some(left))))).await {
                                return;
                            }
                        }
                        Err(Failure::Invalid(field)) => {
                            // Say which filter (the server names it), mark
                            // it, and go back to the server's default view
                            // (one more request, then no more).
                            let was_default = filters == Filters::default();
                            let (named, key) = match field.as_deref().map(statistics::refused_field) {
                                Some((label, key)) => (label, key),
                                None => (refused_filter(&filters).to_string(), None),
                            };
                            refused.set(key);
                            notices.set(vec![Problem {
                                filter: named.into(),
                                text: if was_default {
                                    "The server did not accept the request.".to_string()
                                } else {
                                    "The server did not accept this. Statistics cover the last 90 UTC days up to today; the default view is shown instead.".to_string()
                                },
                            }]);
                            if was_default {
                                phase.set(Phase::Failed("Your statistics could not be loaded.".to_string()));
                            } else if let Some(navigator) = &navigator {
                                let _ = navigator.replace_with_query(&AppRoute::Statistics, &query_pairs(&Filters::default(), unit));
                            }
                            break;
                        }
                        Err(Failure::SignedOut) => {
                            shown.set(None);
                            phase.set(Phase::SignedOut);
                            break;
                        }
                        Err(Failure::Other(message)) => {
                            if !background {
                                phase.set(Phase::Failed(message));
                            }
                            break;
                        }
                    }
                }
                finish(&chain);
            });
            // Leaving the page or changing a filter cancels what waits.
            let control = control.clone();
            move || {
                let mut control = control.borrow_mut();
                control.tickets.take();
                control.busy = false;
                control.pending = None;
            }
        });
    }

    // Refresh for a settled hand or a tab shown again, at most once per ten
    // seconds; drop everything when the session ends or changes hands.
    {
        let (again, shown, phase, control) = (again.clone(), shown.clone(), phase.clone(), control.clone());
        use_effect_with((), move |_| {
            let refresh = {
                let (again, control) = (again.clone(), control.clone());
                Rc::new(move || {
                    let now = now_ms();
                    let mut state = control.borrow_mut();
                    if state.busy || state.pending.is_some() {
                        return;
                    }
                    let wait = statistics::refresh_wait_ms(state.last_request_ms, now).max(state.quiet_until_ms - now);
                    let (again, inner) = (again.clone(), control.clone());
                    let go = move || {
                        let round = {
                            let mut state = inner.borrow_mut();
                            state.pending = None;
                            state.next_round()
                        };
                        again.set(round);
                    };
                    if wait <= 0.0 {
                        drop(state);
                        go();
                    } else {
                        state.pending = Some(Timeout::new(wait.ceil() as u32, go));
                    }
                })
            };
            let window = web_sys::window().expect("window");
            let on_progress = {
                let refresh = refresh.clone();
                EventListener::new(&window, progression_service::PROGRESS_EVENT, move |_| refresh())
            };
            let on_visible = window.document().map(|document| {
                let (refresh, page) = (refresh.clone(), document.clone());
                EventListener::new(&document, "visibilitychange", move |_| {
                    if !page.hidden() {
                        refresh();
                    }
                })
            });
            let on_session = EventListener::new(&window, api::SESSION_EVENT, move |_| {
                let now = owner_now();
                let mut state = control.borrow_mut();
                if state.owner == now {
                    return;
                }
                // Signed out, or another account: nothing of the old one stays.
                state.owner = now.clone();
                state.tickets.take();
                state.busy = false;
                state.pending = None;
                state.quiet_until_ms = 0.0;
                state.last_request_ms = 0.0;
                let round = state.next_round();
                drop(state);
                shown.set(None);
                if now.is_some() {
                    again.set(round);
                } else {
                    phase.set(Phase::SignedOut);
                }
            });
            move || drop((on_progress, on_visible, on_session))
        });
    }

    let go = {
        let navigator = navigator.clone();
        Callback::from(move |(filters, unit): (Filters, Unit)| {
            if let Some(navigator) = &navigator {
                let _ = navigator.push_with_query(&AppRoute::Statistics, &query_pairs(&filters, unit));
            }
        })
    };
    let clear_notices = {
        let (notices, refused) = (notices.clone(), refused.clone());
        move || {
            notices.set(Vec::new());
            refused.set(None);
        }
    };
    // The control of a refused filter is marked; the dates fall back to the
    // period when their inputs are not on screen.
    let dates_shown = *custom_open;
    let marked = |key: &'static str| match *refused {
        Some(found) if found == key => true,
        Some("startDate" | "endDate") if key == "days" => !dates_shown,
        _ => false,
    };
    let mark_class = |key: &'static str| classes!("form-input", marked(key).then_some("error"));
    let mark_invalid = |key: &'static str| marked(key).then_some("true");

    let on_format = {
        let (go, filters, clear) = (go.clone(), filters.clone(), clear_notices.clone());
        Callback::from(move |event: Event| {
            if let Some(format) = Format::from_wire(&event.target_unchecked_into::<HtmlSelectElement>().value()) {
                clear();
                go.emit((Filters { format, ..filters.clone() }, unit));
            }
        })
    };
    let on_game = {
        let (go, filters, clear) = (go.clone(), filters.clone(), clear_notices.clone());
        Callback::from(move |event: Event| {
            if let Some(game) = Game::from_wire(&event.target_unchecked_into::<HtmlSelectElement>().value()) {
                clear();
                go.emit((Filters { game, ..filters.clone() }, unit));
            }
        })
    };
    let on_scope = {
        let (go, filters, clear) = (go.clone(), filters.clone(), clear_notices.clone());
        Callback::from(move |event: Event| {
            if let Some(scope) = Scope::from_wire(&event.target_unchecked_into::<HtmlSelectElement>().value()) {
                clear();
                go.emit((Filters { scope, ..filters.clone() }, unit));
            }
        })
    };
    let on_interval = {
        let (go, filters, clear) = (go.clone(), filters.clone(), clear_notices.clone());
        Callback::from(move |event: Event| {
            if let Some(interval) = Interval::from_wire(&event.target_unchecked_into::<HtmlSelectElement>().value()) {
                clear();
                go.emit((Filters { interval, ..filters.clone() }, unit));
            }
        })
    };
    let on_period = {
        let (go, filters, clear) = (go.clone(), filters.clone(), clear_notices.clone());
        let (custom_open, draft, draft_problem, shown) =
            (custom_open.clone(), draft.clone(), draft_problem.clone(), shown.clone());
        Callback::from(move |event: Event| {
            let value = event.target_unchecked_into::<HtmlSelectElement>().value();
            draft_problem.set(None);
            if value == "custom" {
                // Start from the dates on screen; nothing is asked until
                // the dates are applied.
                if let Some((_, report)) = &*shown {
                    draft.set((report.start_date.clone(), report.end_date.clone()));
                }
                custom_open.set(true);
            } else if let Ok(days) = value.parse::<u32>() {
                custom_open.set(false);
                clear();
                go.emit((Filters { period: Period::Days(days), ..filters.clone() }, unit));
            }
        })
    };
    let on_start = {
        let draft = draft.clone();
        Callback::from(move |event: InputEvent| {
            draft.set((event.target_unchecked_into::<HtmlInputElement>().value(), draft.1.clone()));
        })
    };
    let on_end = {
        let draft = draft.clone();
        Callback::from(move |event: InputEvent| {
            draft.set((draft.0.clone(), event.target_unchecked_into::<HtmlInputElement>().value()));
        })
    };
    let on_dates = {
        let (go, filters, clear) = (go.clone(), filters.clone(), clear_notices.clone());
        let (draft, draft_problem) = (draft.clone(), draft_problem.clone());
        Callback::from(move |event: SubmitEvent| {
            event.prevent_default();
            let (start, end) = (*draft).clone();
            match check_dates(&start, &end, today_from(now_ms())) {
                Ok(()) => {
                    draft_problem.set(None);
                    clear();
                    go.emit((Filters { period: Period::Custom { start, end }, ..filters.clone() }, unit));
                }
                Err(found) => {
                    let id = if found.filter == "End date" { "st-end" } else { "st-start" };
                    draft_problem.set(Some(found));
                    if let Some(input) = gloo_utils::document().get_element_by_id(id) {
                        use wasm_bindgen::JsCast;
                        if let Ok(input) = input.dyn_into::<web_sys::HtmlElement>() {
                            let _ = input.focus();
                        }
                    }
                }
            }
        })
    };
    let on_unit = {
        let (go, filters) = (go.clone(), filters.clone());
        Callback::from(move |unit: Unit| go.emit((filters.clone(), unit)))
    };
    let retry = {
        let (again, control) = (again.clone(), control.clone());
        Callback::from(move |_: MouseEvent| {
            let round = control.borrow_mut().next_round();
            again.set(round);
        })
    };
    let on_reset = {
        let (go, clear, custom_open) = (go.clone(), clear_notices.clone(), custom_open.clone());
        Callback::from(move |_: MouseEvent| {
            clear();
            custom_open.set(false);
            go.emit((Filters::default(), Unit::BigBlinds));
        })
    };

    let period_value = if *custom_open {
        "custom".to_string()
    } else {
        match &filters.period {
            Period::Days(days) => days.to_string(),
            Period::Custom { .. } => "custom".to_string(),
        }
    };
    let mut day_choices: Vec<u32> = statistics::PRESET_DAYS.to_vec();
    if let Period::Days(days) = filters.period {
        if !day_choices.contains(&days) {
            day_choices.push(days);
            day_choices.sort_unstable();
        }
    }
    let (oldest, newest) = (date_of(today - statistics::RETENTION_DAYS), date_of(today));
    let report = shown.as_ref().filter(|(kept, _)| *kept == filters).map(|(_, report)| report.clone());
    let is_default = filters == Filters::default() && unit == Unit::BigBlinds;

    html! {
        <div class="sp-page pg-page st-page">
            <header class="sp-header">
                <div>
                    <h1>{"Statistics"}</h1>
                    <p class="sp-sub">
                        {"How you have played over up to the last 90 days: results, betting habits by position and street, and a trend. Only you can see this page."}
                    </p>
                </div>
            </header>

            <form class="pg-card st-filters" id="st-filters" aria-label="Filters" novalidate=true onsubmit={on_dates}>
                <div class="st-filter-row">
                    <label class="st-filter" for="st-format">
                        <span>{"Format"}</span>
                        <select id="st-format" class={mark_class("format")} aria-invalid={mark_invalid("format")} onchange={on_format}>
                            { for Format::ALL.iter().map(|choice| html! {
                                <option value={choice.wire()} selected={*choice == filters.format}>{ choice.label() }</option>
                            }) }
                        </select>
                    </label>
                    <label class="st-filter" for="st-game">
                        <span>{"Game"}</span>
                        <select id="st-game" class={mark_class("gameType")} aria-invalid={mark_invalid("gameType")} onchange={on_game}>
                            { for Game::ALL.iter().map(|choice| html! {
                                <option value={choice.wire()} selected={*choice == filters.game}>{ choice.label() }</option>
                            }) }
                        </select>
                    </label>
                    <label class="st-filter" for="st-scope">
                        <span>{"Games included"}</span>
                        <select id="st-scope" class={mark_class("scope")} aria-invalid={mark_invalid("scope")} onchange={on_scope}>
                            { for Scope::ALL.iter().map(|choice| html! {
                                <option value={choice.wire()} selected={*choice == filters.scope}>{ choice.label() }</option>
                            }) }
                        </select>
                    </label>
                    <label class="st-filter" for="st-period">
                        <span>{"Period"}</span>
                        <select id="st-period" class={mark_class("days")} aria-invalid={mark_invalid("days")} onchange={on_period}>
                            { for day_choices.iter().map(|days| html! {
                                <option value={days.to_string()} selected={period_value == days.to_string()}>
                                    { if *days == 1 { "Today".to_string() } else { format!("Last {} days", days) } }
                                </option>
                            }) }
                            <option value="custom" selected={period_value == "custom"}>{"Custom dates"}</option>
                        </select>
                    </label>
                    <label class="st-filter" for="st-interval">
                        <span>{"Trend grouping"}</span>
                        <select id="st-interval" class={mark_class("interval")} aria-invalid={mark_invalid("interval")} onchange={on_interval} aria-describedby="st-interval-note">
                            { for Interval::ALL.iter().map(|choice| html! {
                                <option value={choice.wire()} selected={*choice == filters.interval}>{ choice.label() }</option>
                            }) }
                        </select>
                    </label>
                </div>
                if *custom_open {
                    <div class="st-dates" id="st-dates">
                        <label class="st-filter" for="st-start">
                            <span>{"Start date (UTC)"}</span>
                            <input
                                type="date" id="st-start" class="form-input" required=true
                                min={oldest.clone()} max={newest.clone()} value={draft.0.clone()} oninput={on_start}
                                aria-invalid={(marked("startDate") || draft_problem.as_ref().is_some_and(|found| found.filter == "Start date")).then_some("true")}
                                aria-describedby="st-dates-note st-dates-problem"
                            />
                        </label>
                        <label class="st-filter" for="st-end">
                            <span>{"End date (UTC)"}</span>
                            <input
                                type="date" id="st-end" class="form-input" required=true
                                min={oldest.clone()} max={newest.clone()} value={draft.1.clone()} oninput={on_end}
                                aria-invalid={(marked("endDate") || draft_problem.as_ref().is_some_and(|found| found.filter == "End date")).then_some("true")}
                                aria-describedby="st-dates-note st-dates-problem"
                            />
                        </label>
                        <button type="submit" class="btn btn-secondary btn-sm" id="st-apply">{"Show these dates"}</button>
                        <p class="st-hint" id="st-dates-note">
                            { format!("Both dates are included. The earliest is {} and the latest is today, {} (UTC).", date_words(&oldest), date_words(&newest)) }
                        </p>
                        <p class="form-status failure" id="st-dates-problem" role="alert">
                            if let Some(found) = &*draft_problem {
                                { format!("{}: {}", found.filter, found.text) }
                            }
                        </p>
                    </div>
                }
                <p class="st-hint" id="st-interval-note">
                    {"Trend grouping only changes the trend at the bottom. The summary and the tables always cover the whole period."}
                    if !is_default {
                        {" "}
                        <button type="button" class="st-link" id="st-reset" onclick={on_reset}>{"Reset filters"}</button>
                    }
                </p>
            </form>

            if !notices.is_empty() {
                <div class="form-status failure st-notices" id="st-notices" role="alert">
                    <ul>
                        { for notices.iter().map(|found| html! {
                            <li>{ format!("{}: {}", found.filter, found.text) }</li>
                        }) }
                    </ul>
                </div>
            }

            { match (&*phase, &report) {
                (Phase::SignedOut, _) => html! {
                    <div class="sp-state-box" role="alert" id="st-signed-out">
                        <p>{"You are signed out. Sign in again to see your statistics."}</p>
                        <Link<AppRoute> to={AppRoute::Login} classes="btn btn-secondary">{"Sign in"}</Link<AppRoute>>
                    </div>
                },
                (Phase::Preparing, _) => html! {
                    <div class="sp-state-box" role="status" id="st-preparing">
                        <div class="spinner" aria-hidden="true"></div>
                        <p>{"Preparing your statistics…"}</p>
                        <p class="st-hint">{"The first report after a while takes a few seconds. This page checks again by itself; nothing is shown until the report is complete."}</p>
                    </div>
                },
                (Phase::Limited(left), _) => html! {
                    <div class="sp-state-box" role="status" id="st-limited">
                        <p>{"Statistics can be read 30 times a minute for your account, counting this page, the summary on your profile and every device you are signed in on. That limit was reached, so the server asked this page to wait."}</p>
                        if *left > 0 {
                            <p id="st-limited-wait" aria-live="off">{ format!("Trying again in {} s.", left) }</p>
                        } else {
                            <p>{"It is still asking to wait. Asking again does not make the wait longer; try again in a minute."}</p>
                            <button type="button" class="btn btn-secondary" id="st-retry" onclick={retry.clone()}>{"Try again"}</button>
                        }
                    </div>
                },
                (Phase::Unavailable(left), _) => html! {
                    <div class="sp-state-box" role="status" id="st-unavailable">
                        <p>{"Statistics are temporarily unavailable. Your hands are still being recorded."}</p>
                        if let Some(left) = left {
                            <p id="st-unavailable-wait" aria-live="off">{ format!("Trying again in {} s.", left) }</p>
                        } else {
                            <p>{"This page has stopped retrying by itself."}</p>
                        }
                        <button type="button" class="btn btn-secondary" id="st-retry" onclick={retry.clone()}>{"Try again now"}</button>
                    </div>
                },
                (Phase::Failed(message), None) => html! {
                    <div class="sp-state-box" role="alert" id="st-failed">
                        <p>{ message.clone() }</p>
                        <button type="button" class="btn btn-secondary" id="st-retry" onclick={retry.clone()}>{"Try again"}</button>
                    </div>
                },
                (_, Some(report)) => html! {
                    <div id="st-report" data-hands={report.summary.hands_played.to_string()}>
                        { resolved_line(report) }
                        if report.summary.hands_played == 0 {
                            { empty_state(report) }
                        } else {
                            { summary_card(report) }
                            if !report.positions.is_empty() {
                                { positions_card(report) }
                            }
                            { streets_card(report) }
                            if !report.trends.is_empty() {
                                { trends_card(report, unit, &on_unit) }
                            }
                        }
                    </div>
                },
                _ => html! {
                    <div class="sp-state-box" role="status" id="st-loading">
                        <div class="spinner" aria-hidden="true"></div>
                        <p>{"Loading your statistics…"}</p>
                    </div>
                },
            } }

            <p class="pg-note st-foot">
                {"Looking for single hands? See your "}
                <Link<AppRoute> to={AppRoute::Hands}>{"hand history"}</Link<AppRoute>>
                {". Levels and badges are on "}
                <Link<AppRoute> to={AppRoute::Progress}>{"Progress"}</Link<AppRoute>>
                {"; "}
                <Link<AppRoute> to={AppRoute::Help}>{"Help"}</Link<AppRoute>>
                {" explains each figure."}
            </p>
        </div>
    }
}
