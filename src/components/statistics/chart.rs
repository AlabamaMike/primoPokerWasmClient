// The trend chart: one line of the cumulative result per period, drawn as
// plain SVG. The same numbers are in the data table under it. The drawing
// is hidden from assistive technology; the wrapper is one tab stop whose
// arrow keys step through the periods, and the chosen period is read out
// from a live line of text. Nothing here moves or animates.
use web_sys::KeyboardEvent;
use yew::prelude::*;

use crate::services::statistics_service::{
    compact_text, count_text, date_short, date_words, label_indexes, period_short, scale, signed_text, Plot, TrendRow,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Unit {
    BigBlinds,
    Chips,
}

impl Unit {
    pub fn words(self) -> &'static str {
        match self {
            Unit::BigBlinds => "big blinds",
            Unit::Chips => "chips",
        }
    }

    fn short(self) -> &'static str {
        match self {
            Unit::BigBlinds => "BB",
            Unit::Chips => "chips",
        }
    }
}

/// "5 Dec 2026", or "1 Dec to 7 Dec 2026" for a longer period.
pub fn period_words(row: &TrendRow) -> String {
    if row.start_date == row.end_date {
        date_words(&row.start_date)
    } else {
        format!("{} to {}", date_short(&row.start_date), date_words(&row.end_date))
    }
}

fn cumulative(row: &TrendRow, unit: Unit) -> f64 {
    match unit {
        Unit::BigBlinds => row.cumulative_net_big_blinds,
        Unit::Chips => row.cumulative_net_chips,
    }
}

fn in_period(row: &TrendRow, unit: Unit) -> f64 {
    match unit {
        Unit::BigBlinds => row.metrics.net_big_blinds,
        Unit::Chips => row.metrics.net_chips,
    }
}

/// The sentence read out for one period.
pub fn point_words(row: &TrendRow, unit: Unit, tournament: bool) -> String {
    let hands = match row.metrics.hands_played {
        0 => "no hands".to_string(),
        1 => "1 hand".to_string(),
        many => format!("{} hands", count_text(many)),
    };
    let noun = if tournament && unit == Unit::Chips { "playing chips" } else { unit.short() };
    format!(
        "{}: {}, {} {} in the period, {} {} since the start of the selection.",
        period_words(row),
        hands,
        signed_text(in_period(row, unit)),
        noun,
        signed_text(cumulative(row, unit)),
        noun
    )
}

#[derive(Properties, PartialEq)]
pub struct TrendChartProps {
    pub rows: Vec<TrendRow>,
    pub unit: Unit,
    #[prop_or_default]
    pub tournament: bool,
}

fn is_narrow() -> bool {
    web_sys::window()
        .and_then(|window| window.inner_width().ok())
        .and_then(|width| width.as_f64())
        .is_some_and(|width| width < 720.0)
}

#[function_component(TrendChart)]
pub fn trend_chart(props: &TrendChartProps) -> Html {
    let count = props.rows.len();
    let chosen = use_state(|| count.saturating_sub(1));
    // Said after the reading when a key could not move any further.
    let edge = use_state(|| None::<&'static str>);
    let narrow = use_state(is_narrow);
    {
        let narrow = narrow.clone();
        use_effect_with((), move |_| {
            let listener = web_sys::window()
                .map(|window| gloo_events::EventListener::new(&window, "resize", move |_| narrow.set(is_narrow())));
            move || drop(listener)
        });
    }
    // Another report: start at its latest period.
    {
        let chosen = chosen.clone();
        use_effect_with(
            (count, props.rows.first().map(|row| row.start_date.clone()), props.rows.last().map(|row| row.end_date.clone())),
            move |(count, _, _)| chosen.set(count.saturating_sub(1)),
        );
    }
    if count == 0 {
        return Html::default();
    }
    let selected = (*chosen).min(count - 1);

    let (width, height) = if *narrow { (340.0, 240.0) } else { (720.0, 280.0) };
    let plot = Plot { left: 50.0, top: 14.0, right: width - 14.0, bottom: height - 34.0 };
    let values: Vec<f64> = props.rows.iter().map(|row| cumulative(row, props.unit)).collect();
    let scaled = scale(&values, plot);
    let line: String =
        scaled.points.iter().map(|(x, y)| format!("{:.1},{:.1}", x, y)).collect::<Vec<_>>().join(" ");
    let radius = if count > 45 { 1.8 } else { 3.2 };
    let ranges = props.rows.iter().any(|row| row.start_date != row.end_date);
    let labels = label_indexes(count, match (*narrow, ranges) {
        (true, true) => 2,
        (true, false) => 4,
        (false, true) => 5,
        (false, false) => 6,
    });
    let column = if count > 1 { (plot.right - plot.left) / (count - 1) as f64 } else { plot.right - plot.left };

    let on_key = {
        let (chosen, edge) = (chosen.clone(), edge.clone());
        Callback::from(move |event: KeyboardEvent| {
            let current = (*chosen).min(count - 1);
            let next = match event.key().as_str() {
                "ArrowLeft" | "ArrowDown" => current.saturating_sub(1),
                "ArrowRight" | "ArrowUp" => (current + 1).min(count - 1),
                "Home" => 0,
                "End" => count - 1,
                "PageUp" => current.saturating_sub(7),
                "PageDown" => (current + 7).min(count - 1),
                _ => return,
            };
            event.prevent_default();
            edge.set(match (next == current, next) {
                (true, 0) if count > 1 => Some("This is the first period."),
                (true, _) if count > 1 => Some("This is the last period."),
                (true, _) => Some("This is the only period."),
                _ => None,
            });
            chosen.set(next);
        })
    };
    let pick = |index: usize| {
        let (chosen, edge) = (chosen.clone(), edge.clone());
        Callback::from(move |_: MouseEvent| {
            edge.set(None);
            chosen.set(index);
        })
    };
    let (chosen_x, chosen_y) = scaled.points[selected];
    let summary = format!(
        "Line chart of your cumulative result in {} over {} {}, from {} to {}. It ends at {}. The latest period is selected; use the left and right arrow keys, Home and End to read each period. The table below has the same numbers.",
        if props.tournament && props.unit == Unit::Chips { "playing chips" } else { props.unit.words() },
        count,
        if count == 1 { "period" } else { "periods" },
        date_words(&props.rows[0].start_date),
        date_words(&props.rows[count - 1].end_date),
        signed_text(values[count - 1]),
    );

    html! {
        <div class="st-chart-block">
            <div
                class="st-chart"
                id="st-chart"
                tabindex="0"
                role="group"
                aria-roledescription="chart"
                aria-label={summary}
                aria-describedby="st-point"
                onkeydown={on_key}
            >
                <svg
                    viewBox={format!("0 0 {} {}", width, height)}
                    width={width.to_string()}
                    height={height.to_string()}
                    aria-hidden="true"
                    focusable="false"
                    class="st-chart-svg"
                >
                    { for scaled.ticks.iter().map(|(value, y)| {
                        let zero = *value == 0.0;
                        html! {
                            <g>
                                <line
                                    class={if zero { "st-zero" } else { "st-grid" }}
                                    x1={plot.left.to_string()} x2={plot.right.to_string()}
                                    y1={format!("{:.1}", y)} y2={format!("{:.1}", y)}
                                />
                                <text class="st-axis-text" x={(plot.left - 7.0).to_string()} y={format!("{:.1}", y + 4.0)} text-anchor="end">
                                    { compact_text(*value) }
                                </text>
                            </g>
                        }
                    }) }
                    { for labels.iter().map(|index| {
                        let (x, _) = scaled.points[*index];
                        let anchor = if count == 1 {
                            "middle"
                        } else if *index == 0 {
                            "start"
                        } else if *index == count - 1 {
                            "end"
                        } else {
                            "middle"
                        };
                        html! {
                            <g>
                                <line class="st-tick" x1={format!("{:.1}", x)} x2={format!("{:.1}", x)}
                                    y1={plot.bottom.to_string()} y2={(plot.bottom + 5.0).to_string()} />
                                <text class="st-axis-text" x={format!("{:.1}", x)} y={(plot.bottom + 20.0).to_string()} text-anchor={anchor}>
                                    { period_short(&props.rows[*index].start_date, &props.rows[*index].end_date) }
                                </text>
                            </g>
                        }
                    }) }
                    <line class="st-guide" x1={format!("{:.1}", chosen_x)} x2={format!("{:.1}", chosen_x)}
                        y1={plot.top.to_string()} y2={plot.bottom.to_string()} />
                    if count > 1 {
                        <polyline class="st-line" points={line} />
                    }
                    { for scaled.points.iter().map(|(x, y)| html! {
                        <circle class="st-dot" cx={format!("{:.1}", x)} cy={format!("{:.1}", y)} r={radius.to_string()} />
                    }) }
                    <circle class="st-chosen" cx={format!("{:.1}", chosen_x)} cy={format!("{:.1}", chosen_y)} r="7" />
                    { for scaled.points.iter().enumerate().map(|(index, (x, _))| html! {
                        <rect
                            class="st-hit"
                            x={format!("{:.1}", (x - column / 2.0).max(0.0))}
                            y={plot.top.to_string()}
                            width={format!("{:.1}", column.max(4.0))}
                            height={(plot.bottom - plot.top).to_string()}
                            onmouseenter={pick(index)}
                            onclick={pick(index)}
                        />
                    }) }
                </svg>
            </div>
            <p class="st-point" id="st-point" aria-live="polite" data-index={selected.to_string()}>
                { point_words(&props.rows[selected], props.unit, props.tournament) }
                if let Some(edge) = *edge {
                    {" "}<span class="st-edge" id="st-edge">{ edge }</span>
                }
            </p>
            <p class="st-chart-help" id="st-chart-help">
                {"Each point is the running total at the end of a period; the dashed line is zero. Point at the chart, or focus it and use the arrow keys, to read a period."}
            </p>
        </div>
    }
}
