use yew::prelude::*;

use super::controls::LobbySelect;
use super::lobby_data::{default_filter, game_type_name, RoomSort};
use crate::types::{GameType, RoomFilter};

#[derive(Properties, PartialEq)]
pub struct RoomFiltersProps {
    pub current_filter: RoomFilter,
    pub sort: RoomSort,
    /// Tables passing the filter / tables in the list.
    pub shown: usize,
    pub total: usize,
    pub on_filter_change: Callback<RoomFilter>,
    pub on_sort_change: Callback<RoomSort>,
    pub on_reset_filters: Callback<()>,
}

/// Stake bands by big blind: (key, label, min, max).
const STAKE_BANDS: [(&str, &str, Option<i64>, Option<i64>); 4] = [
    ("micro", "Micro (big blind up to 10)", None, Some(10)),
    ("low", "Low (big blind 11–50)", Some(11), Some(50)),
    ("mid", "Mid (big blind 51–200)", Some(51), Some(200)),
    ("high", "High (big blind over 200)", Some(201), None),
];

const GAME_TYPES: [(&str, GameType); 4] = [
    ("texas_holdem", GameType::TexasHoldem),
    ("omaha", GameType::Omaha),
    ("omaha_hi_lo", GameType::OmahaHiLo),
    ("seven_card_stud", GameType::SevenCardStud),
];

/// Filter and sort bar for the table list. Controlled by its props; the lobby
/// page owns (and persists) the filter.
#[function_component(RoomFilters)]
pub fn room_filters(props: &RoomFiltersProps) -> Html {
    let filter = &props.current_filter;
    let is_default = *filter == default_filter();

    let change = |apply: fn(&mut RoomFilter, String)| {
        let filter = filter.clone();
        let callback = props.on_filter_change.clone();
        Callback::from(move |value: String| {
            let mut next = filter.clone();
            apply(&mut next, value);
            callback.emit(next);
        })
    };

    let on_game_type = change(|filter, value| {
        filter.game_types = GAME_TYPES
            .iter()
            .filter(|(key, _)| *key == value)
            .map(|(_, game_type)| game_type.clone())
            .collect();
    });
    let on_stakes = change(|filter, value| {
        let band = STAKE_BANDS.iter().find(|(key, ..)| *key == value);
        filter.min_stakes = band.and_then(|band| band.2);
        filter.max_stakes = band.and_then(|band| band.3);
    });
    let on_size = change(|filter, value| {
        filter.max_players_filter = value.parse::<u8>().ok();
    });

    let toggle = |apply: fn(&mut RoomFilter)| {
        let filter = filter.clone();
        let callback = props.on_filter_change.clone();
        Callback::from(move |_: Event| {
            let mut next = filter.clone();
            apply(&mut next);
            callback.emit(next);
        })
    };
    let on_hide_full = toggle(|filter| filter.show_full_rooms = !filter.show_full_rooms);
    let on_hide_empty = toggle(|filter| filter.show_empty_rooms = !filter.show_empty_rooms);

    let on_sort = {
        let callback = props.on_sort_change.clone();
        Callback::from(move |value: String| callback.emit(RoomSort::from_key(&value)))
    };
    let on_reset = {
        let callback = props.on_reset_filters.clone();
        Callback::from(move |_: MouseEvent| callback.emit(()))
    };

    let selected_game = GAME_TYPES
        .iter()
        .find(|(_, game_type)| filter.game_types.first() == Some(game_type))
        .map(|(key, _)| *key)
        .unwrap_or("");
    let selected_band = STAKE_BANDS
        .iter()
        .find(|band| band.2 == filter.min_stakes && band.3 == filter.max_stakes)
        .map(|band| band.0);
    let custom_stakes =
        selected_band.is_none() && (filter.min_stakes.is_some() || filter.max_stakes.is_some());

    let option = |value: &str, label: &str| (AttrValue::from(value.to_string()), AttrValue::from(label.to_string()));
    let mut game_options = vec![option("", "All games")];
    game_options.extend(GAME_TYPES.iter().map(|(key, game_type)| option(key, game_type_name(game_type))));
    let mut stake_options = vec![option("", "Any stakes")];
    stake_options.extend(STAKE_BANDS.iter().map(|(key, label, ..)| option(key, label)));
    if custom_stakes {
        stake_options.push(option("custom", "Custom range"));
    }
    let size_options = vec![
        option("", "Any size"),
        option("2", "Heads-up (2 seats)"),
        option("6", "Short-handed (3–6 seats)"),
        option("10", "Full ring (7–10 seats)"),
    ];
    let sort_options: Vec<_> = RoomSort::ALL
        .into_iter()
        .map(|sort| option(sort.key(), sort.label()))
        .collect();
    let stake_value = selected_band.unwrap_or(if custom_stakes { "custom" } else { "" });
    let size_value = filter
        .max_players_filter
        .map(|size| size.to_string())
        .unwrap_or_default();

    html! {
        <section class="room-filters" aria-label="Filter and sort tables">
            <div class="filter-grid">
                <label class="filter-field">
                    <span class="filter-label">{"Game"}</span>
                    <LobbySelect value={selected_game} options={game_options} onchange={on_game_type} />
                </label>
                <label class="filter-field">
                    <span class="filter-label">{"Stakes"}</span>
                    <LobbySelect value={stake_value} options={stake_options} onchange={on_stakes} />
                </label>
                <label class="filter-field">
                    <span class="filter-label">{"Table size"}</span>
                    <LobbySelect value={size_value} options={size_options} onchange={on_size} />
                </label>
                <label class="filter-field">
                    <span class="filter-label">{"Sort by"}</span>
                    <LobbySelect value={props.sort.key()} options={sort_options} onchange={on_sort} />
                </label>
            </div>

            <div class="filter-toggles">
                <label class="filter-check">
                    <input type="checkbox" checked={!filter.show_full_rooms} onchange={on_hide_full} />
                    <span>{"Hide full tables"}</span>
                </label>
                <label class="filter-check">
                    <input type="checkbox" checked={!filter.show_empty_rooms} onchange={on_hide_empty} />
                    <span>{"Hide empty tables"}</span>
                </label>
                <span class="filter-summary" aria-live="polite">
                    if is_default {
                        {"Showing all tables"}
                    } else {
                        {format!("Showing {} of {}", props.shown, props.total)}
                    }
                </span>
                <button
                    type="button"
                    class="lobby-btn ghost small reset-filters-btn"
                    disabled={is_default}
                    onclick={on_reset}
                >
                    {"Reset filters"}
                </button>
            </div>
        </section>
    }
}
