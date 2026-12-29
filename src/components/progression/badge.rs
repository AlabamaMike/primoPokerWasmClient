// Badge medallions. The server sends no art, so each rarity gets a simple
// drawn shape; the name and the rarity are always there as text, so the
// shape and its colour never carry meaning alone.
use yew::prelude::*;

use crate::services::progression_service::{rarity_key, rarity_label, Achievement};

/// The drawn shape of a rarity: a disc, a shield, a hexagon or a star.
fn shape(rarity: &str) -> Html {
    match rarity_key(rarity) {
        "common" => html! { <circle cx="12" cy="12" r="8.5" /> },
        "rare" => html! { <path d="M12 2.5 20 5.5v6.2c0 4.6-3.3 8-8 9.8-4.7-1.8-8-5.2-8-9.8V5.5z" /> },
        "epic" => html! { <path d="M12 2.2 20.5 7.1v9.8L12 21.8 3.5 16.9V7.1z" /> },
        "legendary" => html! {
            <path d="M12 1.8l2.9 6.2 6.8.8-5 4.7 1.3 6.7-6-3.3-6 3.3 1.3-6.7-5-4.7 6.8-.8z" />
        },
        _ => html! { <rect x="4" y="4" width="16" height="16" rx="4" /> },
    }
}

#[derive(Properties, PartialEq)]
pub struct MedallionProps {
    pub rarity: AttrValue,
    /// Drawn hollow for a badge that is not earned.
    #[prop_or_default]
    pub locked: bool,
}

/// The shape alone, hidden from assistive technology. Put the name and the
/// rarity next to it as text.
#[function_component(Medallion)]
pub fn medallion(props: &MedallionProps) -> Html {
    let class = classes!(
        "pg-medal",
        format!("pg-rarity-{}", rarity_key(&props.rarity)),
        props.locked.then_some("pg-medal-locked")
    );
    html! {
        <svg {class} viewBox="0 0 24 24" width="28" height="28" aria-hidden="true" focusable="false">
            { shape(&props.rarity) }
        </svg>
    }
}

#[derive(Properties, PartialEq)]
pub struct BadgeChipProps {
    pub id: String,
    pub name: String,
    pub rarity: String,
    /// Shown as the chip's tooltip and read out after the name.
    #[prop_or_default]
    pub description: Option<String>,
}

/// One earned badge as a compact chip: shape, name and rarity in words.
/// Badges are decoration only; the chip says nothing about chips or rank.
#[function_component(BadgeChip)]
pub fn badge_chip(props: &BadgeChipProps) -> Html {
    let description = props.description.as_deref().map(str::trim).filter(|text| !text.is_empty());
    let name = if props.name.trim().is_empty() { props.id.clone() } else { props.name.clone() };
    html! {
        <span
            class={classes!("pg-chip", format!("pg-rarity-{}", rarity_key(&props.rarity)))}
            data-badge={props.id.clone()}
            title={description.map(str::to_string)}
        >
            <Medallion rarity={props.rarity.clone()} />
            <span class="pg-chip-text">
                <span class="pg-chip-name">{ name }</span>
                <span class="pg-chip-rarity">{ rarity_label(&props.rarity) }</span>
            </span>
            if let Some(description) = description {
                <span class="sr-only">{ format!(": {}", description) }</span>
            }
        </span>
    }
}

#[derive(Properties, PartialEq)]
pub struct BadgeRowProps {
    /// In the order to show them.
    pub badges: Vec<Achievement>,
    /// The list's accessible name.
    #[prop_or(AttrValue::from("Featured badges"))]
    pub label: AttrValue,
}

/// Badges side by side, wrapping on a narrow screen. Renders nothing for an
/// empty list.
#[function_component(BadgeRow)]
pub fn badge_row(props: &BadgeRowProps) -> Html {
    if props.badges.is_empty() {
        return Html::default();
    }
    html! {
        <ul class="pg-row" aria-label={props.label.clone()}>
            { for props.badges.iter().map(|badge| html! {
                <li key={badge.id.clone()}>
                    <BadgeChip
                        id={badge.id.clone()}
                        name={badge.name.clone()}
                        rarity={badge.rarity.clone()}
                        description={Some(badge.description.clone())}
                    />
                </li>
            }) }
        </ul>
    }
}
