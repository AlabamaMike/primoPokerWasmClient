use yew::prelude::*;

use super::controls::LobbySelect;
use super::lobby_data::{default_filter, game_type_name, RoomSort};
use crate::types::{GameType, RoomFilter};

#[derive(Properties, PartialEq)]
pub struct RoomFiltersProps {
    pub current_filter: RoomFilter,
    pub sort: RoomSort,
    /// Text searched for in table names.
    #[prop_or_default]
    pub search: String,
    /// Tables on screen / public tables passing the filters on the server.
    pub shown: usize,
    pub total: usize,
    /// The server filters and orders the list (false on a server without a
    /// public listing, where the browser's own list is all there is).
    #[prop_or(true)]
    pub server_filtered: bool,
    #[prop_or_default]
    pub on_search: Callback<String>,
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

/// The games the server deals and filters by.
const GAME_TYPES: [(&str, GameType); 2] = [
    ("texas_holdem", GameType::TexasHoldem),
    ("omaha", GameType::Omaha),
];

/// Filter, search and sort bar for the table list. Controlled by its props;
/// the lobby page owns (and persists) the filter and asks the server with it
/// (only the table size is applied in the browser).
#[function_component(RoomFilters)]
pub fn room_filters(props: &RoomFiltersProps) -> Html {
    let filter = &props.current_filter;
    let is_default = *filter == default_filter() && props.search.trim().is_empty();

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
    let on_include_empty = toggle(|filter| filter.show_empty_rooms = !filter.show_empty_rooms);
    let on_search = {
        let callback = props.on_search.clone();
        Callback::from(move |event: InputEvent| {
            if let Some(input) = event.target_dyn_into::<web_sys::HtmlInputElement>() {
                callback.emit(input.value());
            }
        })
    };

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
                <label class="filter-field filter-search">
                    <span class="filter-label">{"Table name"}</span>
                    <input
                        type="search"
                        class="lobby-input table-search"
                        placeholder="Search by name"
                        maxlength="50"
                        autocomplete="off"
                        value={props.search.clone()}
                        oninput={on_search}
                    />
                </label>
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
                    <input type="checkbox" class="include-empty" checked={filter.show_empty_rooms} onchange={on_include_empty} />
                    <span>{"Include empty tables"}</span>
                </label>
                <span class="filter-summary" aria-live="polite">
                    if !props.server_filtered {
                        {format!("Showing {} of your tables", props.shown)}
                    } else if is_default {
                        {"Showing live tables: players are seated"}
                    } else if filter.max_players_filter.is_some() {
                        {format!("Showing {} of the loaded tables ({} before table size)", props.shown, props.total)}
                    } else {
                        {format!("{} public table{} match{}", props.total,
                            if props.total == 1 { "" } else { "s" },
                            if props.total == 1 { "es" } else { "" })}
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
