// The two forms a club's owner and managers use for leagues: a tournament
// template, and a season.
//
// Both check what the documentation states before sending, but the server
// decides: an `INVALID_LEAGUE_INPUT` is shown under the field it names. A
// conflict makes the page read the club's templates and seasons again before
// the form can be sent again, and after a request that got no answer the
// form first looks whether the thing was created after all.
use web_sys::{HtmlInputElement, HtmlSelectElement};
use yew::prelude::*;

use crate::services::league_service::{
    self as leagues, FieldErrors, LocalTime, Season, SeasonDraft, Template, TemplateDraft,
};

/// One labelled input with its hint and error.
#[derive(Properties, PartialEq)]
struct FieldProps {
    id: AttrValue,
    label: AttrValue,
    value: AttrValue,
    oninput: Callback<String>,
    #[prop_or_default]
    error: Option<String>,
    #[prop_or_default]
    hint: Option<String>,
    #[prop_or(AttrValue::from("text"))]
    kind: AttrValue,
    #[prop_or_default]
    list: Option<AttrValue>,
    #[prop_or_default]
    inputmode: Option<AttrValue>,
    #[prop_or_default]
    maxlength: Option<AttrValue>,
}

#[function_component(Field)]
fn field(props: &FieldProps) -> Html {
    let oninput = {
        let oninput = props.oninput.clone();
        Callback::from(move |event: InputEvent| oninput.emit(event.target_unchecked_into::<HtmlInputElement>().value()))
    };
    let error_id = format!("{}-error", props.id);
    let hint_id = format!("{}-hint", props.id);
    let described = match (&props.error, &props.hint) {
        (Some(_), _) => Some(error_id.clone()),
        (None, Some(_)) => Some(hint_id.clone()),
        _ => None,
    };
    html! {
        <div class={classes!("lobby-field", props.error.is_some().then_some("invalid"))}>
            <label for={props.id.clone()}>{props.label.clone()}</label>
            <input
                id={props.id.clone()}
                class="lobby-input"
                type={props.kind.clone()}
                value={props.value.clone()}
                list={props.list.clone()}
                inputmode={props.inputmode.clone()}
                maxlength={props.maxlength.clone()}
                autocomplete="off"
                aria-invalid={props.error.is_some().to_string()}
                aria-describedby={described}
                {oninput}
            />
            if let Some(message) = &props.error {
                <p class="lobby-field-error" id={error_id} role="alert">{message}</p>
            } else if let Some(hint) = &props.hint {
                <p class="lobby-hint" id={hint_id}>{hint}</p>
            }
        </div>
    }
}

/// The message for a field: the server's refusal first, then this form's
/// own check once the form has been submitted.
fn message(field: &str, server: &Option<(String, String)>, local: &FieldErrors, show_local: bool) -> Option<String> {
    if let Some((server_field, text)) = server {
        if leagues::form_field(server_field) == field {
            return Some(text.clone());
        }
    }
    show_local
        .then(|| local.iter().find(|(name, _)| *name == field).map(|(_, text)| text.clone()))
        .flatten()
}

// ------------------------------------------------------------------ template

#[derive(Properties, PartialEq)]
pub struct TemplateFormProps {
    pub club_id: String,
    /// Names already taken (a template's name is unique in the club).
    pub taken: Vec<String>,
    /// `Some(template)` when one was created, `None` on cancel.
    pub on_done: Callback<Option<Template>>,
    /// The club's templates may have changed: read them again.
    pub on_stale: Callback<()>,
}

#[function_component(TemplateForm)]
pub fn template_form(props: &TemplateFormProps) -> Html {
    let draft = use_state(TemplateDraft::default);
    let submitted = use_state(|| false);
    let busy = use_state(|| false);
    // (server field, text) of the last refusal that named a field.
    let refused = use_state(|| None::<(String, String)>);
    let error = use_state(|| None::<String>);
    // The last request got no answer: look before sending again.
    let unconfirmed = use_state(|| false);

    let mut problems = draft.problems();
    if props.taken.iter().any(|name| leagues::same_label(name, &draft.name)) {
        problems.push(("name", "The club already has a template with this name. Templates cannot be changed: choose a new name.".to_string()));
    }
    let edit = |apply: fn(&mut TemplateDraft, String)| {
        let (draft, refused, error) = (draft.clone(), refused.clone(), error.clone());
        Callback::from(move |value: String| {
            let mut next = (*draft).clone();
            apply(&mut next, value);
            draft.set(next);
            refused.set(None);
            error.set(None);
        })
    };
    let choose = |apply: fn(&mut TemplateDraft, String)| {
        let draft = draft.clone();
        Callback::from(move |event: Event| {
            let mut next = (*draft).clone();
            apply(&mut next, event.target_unchecked_into::<HtmlSelectElement>().value());
            draft.set(next);
        })
    };
    let onsubmit = {
        let (draft, submitted, busy, refused, error, unconfirmed) =
            (draft.clone(), submitted.clone(), busy.clone(), refused.clone(), error.clone(), unconfirmed.clone());
        let (club_id, on_done, on_stale) = (props.club_id.clone(), props.on_done.clone(), props.on_stale.clone());
        let blocked = !problems.is_empty();
        Callback::from(move |event: SubmitEvent| {
            event.prevent_default();
            submitted.set(true);
            if blocked || *busy {
                return;
            }
            let Some(body) = draft.body() else {
                return;
            };
            busy.set(true);
            error.set(None);
            refused.set(None);
            let name = draft.name.trim().to_string();
            let look_first = *unconfirmed;
            let (busy, refused, error, unconfirmed) = (busy.clone(), refused.clone(), error.clone(), unconfirmed.clone());
            let (club_id, on_done, on_stale) = (club_id.clone(), on_done.clone(), on_stale.clone());
            wasm_bindgen_futures::spawn_local(async move {
                let existing = |list: leagues::TemplateList| list.templates.into_iter().find(|template| leagues::same_label(&template.name, &name));
                if look_first {
                    match leagues::templates(&club_id).await {
                        Ok(list) => {
                            if let Some(found) = existing(list) {
                                on_done.emit(Some(found));
                                return;
                            }
                            unconfirmed.set(false);
                        }
                        Err(failed) => {
                            error.set(Some(format!("{} The page could not check whether the template was created, so it was not sent again.", leagues::failure(&failed, None).text)));
                            busy.set(false);
                            return;
                        }
                    }
                }
                match leagues::create_template(&club_id, &body).await {
                    Ok(template) => on_done.emit(Some(template)),
                    Err(failed) => {
                        let failure = leagues::failure(&failed, None);
                        if failure.no_answer {
                            // Created after all? Ask before offering a retry.
                            match leagues::templates(&club_id).await {
                                Ok(list) => match existing(list) {
                                    Some(found) => {
                                        on_done.emit(Some(found));
                                        return;
                                    }
                                    None => error.set(Some("The server did not answer, and the template was not created. You can send it again.".to_string())),
                                },
                                Err(_) => {
                                    unconfirmed.set(true);
                                    error.set(Some(format!("{} It is not known whether the template was created; the page will check before sending it again.", failure.text)));
                                }
                            }
                        } else if let (true, Some(field)) = (failure.is("INVALID_LEAGUE_INPUT"), failure.field.clone()) {
                            let text = leagues::server_field_text(&field);
                            if leagues::form_field(&field) == "form" {
                                error.set(Some(text));
                            } else {
                                refused.set(Some((field, text)));
                            }
                        } else {
                            if failure.is_stale() {
                                on_stale.emit(());
                            }
                            error.set(Some(failure.text));
                        }
                        busy.set(false);
                    }
                }
            });
        })
    };
    let cancel = {
        let on_done = props.on_done.clone();
        Callback::from(move |_| on_done.emit(None))
    };
    let show = *submitted;
    let text = |field: &str| message(field, &refused, &problems, show);
    let number = Some(AttrValue::from("numeric"));

    html! {
        <form class="league-form league-template-form" novalidate=true {onsubmit} aria-label="New tournament template">
            <h4>{"New tournament template"}</h4>
            <p class="lobby-hint">
                {"A template holds the settings every game of a season uses. No start time and no players: the season sets the dates, and members register for each game themselves. "}
                <strong>{"A template cannot be edited or deleted once saved."}</strong>
                {" For different settings, save another one under a new name."}
            </p>
            <fieldset class="lobby-fieldset" disabled={*busy}>
                <Field id="league-template-name" label="Template name" value={draft.name.clone()} maxlength={Some(AttrValue::from("50"))}
                    oninput={edit(|draft, value| draft.name = value)} error={text("name")}
                    hint={Some("Each game of a season is listed under this name. Up to 50 characters.".to_string())} />
                <div class="lobby-field-row">
                    <div class="lobby-field">
                        <label for="league-template-game">{"Game"}</label>
                        <select id="league-template-game" class="lobby-input" onchange={choose(|draft, value| draft.game_type = value)}>
                            <option value="texas_holdem" selected={draft.game_type == "texas_holdem"}>{"Texas Hold'em"}</option>
                            <option value="omaha" selected={draft.game_type == "omaha"}>{"Omaha"}</option>
                        </select>
                    </div>
                    <div class="lobby-field">
                        <label for="league-template-betting">{"Betting"}</label>
                        <select id="league-template-betting" class="lobby-input" onchange={choose(|draft, value| draft.betting_structure = value)}>
                            <option value="no_limit" selected={draft.betting_structure == "no_limit"}>{"No-limit"}</option>
                            <option value="pot_limit" selected={draft.betting_structure == "pot_limit"}>{"Pot-limit"}</option>
                        </select>
                    </div>
                </div>
                if let Some(problem) = text("game") {
                    <p class="lobby-field-error" role="alert">{problem}</p>
                }
                <div class="lobby-field-row">
                    <Field id="league-template-buy-in" label="Buy-in (chips)" value={draft.buy_in.clone()} inputmode={number.clone()}
                        oninput={edit(|draft, value| draft.buy_in = value)} error={text("buyIn")} hint={Some("10 to 50,000, from each player's bankroll".to_string())} />
                    <Field id="league-template-big-blind" label="First big blind" value={draft.big_blind.clone()} inputmode={number.clone()}
                        oninput={edit(|draft, value| draft.big_blind = value)} error={text("bigBlind")} hint={Some("2 or more, at most the buy-in".to_string())} />
                </div>
                <div class="lobby-field-row">
                    <Field id="league-template-max" label="Largest field" value={draft.max_players.clone()} inputmode={number.clone()}
                        oninput={edit(|draft, value| draft.max_players = value)} error={text("maxPlayers")} hint={Some("2 to 36 players, at most 4 tables".to_string())} />
                    <Field id="league-template-seats" label="Seats per table" value={draft.seats_per_table.clone()} inputmode={number.clone()}
                        oninput={edit(|draft, value| draft.seats_per_table = value)} error={text("seatsPerTable")} hint={Some("3 to 9".to_string())} />
                </div>
                <div class="lobby-field-row">
                    <Field id="league-template-min" label="Players needed to start" value={draft.min_players.clone()} inputmode={number.clone()}
                        oninput={edit(|draft, value| draft.min_players = value)} error={text("minPlayers")}
                        hint={Some("At least 2 and one per prize. A game with fewer at its start time is cancelled and refunded.".to_string())} />
                    <Field id="league-template-prizes" label="Share of the prize pool per place (%)" value={draft.prizes.clone()}
                        oninput={edit(|draft, value| draft.prizes = value)} error={text("prizePercentages")}
                        hint={Some("Largest first, totalling 100. For example 60, 30, 10".to_string())} />
                </div>
                <div class="lobby-field-row">
                    <Field id="league-template-hands" label="Hands per blind level" value={draft.hands_per_level.clone()} inputmode={number.clone()}
                        oninput={edit(|draft, value| draft.hands_per_level = value)} error={text("handsPerLevel")} hint={Some("1 to 100".to_string())} />
                    <Field id="league-template-clock" label="Seconds to act" value={draft.time_bank.clone()} inputmode={number}
                        oninput={edit(|draft, value| draft.time_bank = value)} error={text("timeBank")} hint={Some("5 to 120".to_string())} />
                </div>
            </fieldset>
            if let Some(problem) = &*error {
                <p class="lobby-notice error inline league-form-error" role="alert">{problem}</p>
            } else if show && !problems.is_empty() {
                <p class="lobby-notice error inline league-form-error" role="alert">{"Check the marked fields."}</p>
            }
            <div class="league-form-actions">
                <button type="button" class="lobby-btn ghost small league-cancel" disabled={*busy} onclick={cancel}>{"Cancel"}</button>
                <button type="submit" class="lobby-btn primary small league-save-template" disabled={*busy} aria-busy={busy.to_string()}>
                    { if *busy { "Saving…" } else { "Save template" } }
                </button>
            </div>
        </form>
    }
}

// -------------------------------------------------------------------- season

#[derive(Properties, PartialEq)]
pub struct SeasonFormProps {
    pub club_id: String,
    pub templates: Vec<Template>,
    /// The club's seasons as last read (for the league names on offer).
    pub seasons: Vec<Season>,
    /// `Some(season)` when one was created (or found to exist), `None` on cancel.
    pub on_done: Callback<Option<Season>>,
    /// The club's templates and seasons may have changed: read them again.
    pub on_stale: Callback<()>,
}

#[function_component(SeasonForm)]
pub fn season_form(props: &SeasonFormProps) -> Html {
    let viewer_zone = use_memo((), |_| leagues::browser_zone());
    let zones = use_memo((), |_| leagues::zone_names());
    let draft = {
        let zone = (*viewer_zone).clone();
        let only_template = match props.templates.as_slice() {
            [only] => only.id.clone(),
            _ => String::new(),
        };
        use_state(move || SeasonDraft { template_id: only_template, ..SeasonDraft::new(zone) })
    };
    let submitted = use_state(|| false);
    let busy = use_state(|| false);
    let refused = use_state(|| None::<(String, String)>);
    let error = use_state(|| None::<String>);
    let unconfirmed = use_state(|| false);

    let zone = draft.time_zone.trim().to_string();
    let zone_ok = leagues::zone_known(&zone);
    // The wall clock in the season's zone right now: "future" is judged there.
    let now_there: Option<LocalTime> = zone_ok.then(|| leagues::zone_time(js_sys::Date::now(), &zone)).flatten();
    let problems = draft.problems(now_there, zone_ok);

    let mut league_names: Vec<String> = Vec::new();
    for season in &props.seasons {
        if !season.league.is_empty() && !league_names.contains(&season.league) {
            league_names.push(season.league.clone());
        }
    }

    let edit = |apply: fn(&mut SeasonDraft, String)| {
        let (draft, refused, error) = (draft.clone(), refused.clone(), error.clone());
        Callback::from(move |value: String| {
            let mut next = (*draft).clone();
            apply(&mut next, value);
            draft.set(next);
            refused.set(None);
            error.set(None);
        })
    };
    let choose = |apply: fn(&mut SeasonDraft, String)| {
        let (draft, refused, error) = (draft.clone(), refused.clone(), error.clone());
        Callback::from(move |event: Event| {
            let mut next = (*draft).clone();
            apply(&mut next, event.target_unchecked_into::<HtmlSelectElement>().value());
            draft.set(next);
            refused.set(None);
            error.set(None);
        })
    };
    let onsubmit = {
        let (draft, submitted, busy, refused, error, unconfirmed) =
            (draft.clone(), submitted.clone(), busy.clone(), refused.clone(), error.clone(), unconfirmed.clone());
        let (club_id, on_done, on_stale) = (props.club_id.clone(), props.on_done.clone(), props.on_stale.clone());
        let blocked = !problems.is_empty();
        Callback::from(move |event: SubmitEvent| {
            event.prevent_default();
            submitted.set(true);
            if blocked || *busy {
                return;
            }
            let Some(body) = draft.body() else {
                return;
            };
            busy.set(true);
            error.set(None);
            refused.set(None);
            let sent = (*draft).clone();
            let look_first = *unconfirmed;
            let (busy, refused, error, unconfirmed) = (busy.clone(), refused.clone(), error.clone(), unconfirmed.clone());
            let (club_id, on_done, on_stale) = (club_id.clone(), on_done.clone(), on_stale.clone());
            wasm_bindgen_futures::spawn_local(async move {
                if look_first {
                    match leagues::find_season(&club_id, &sent.league, &sent.name).await {
                        Ok(Some(found)) => {
                            on_done.emit(Some(found));
                            return;
                        }
                        Ok(None) => unconfirmed.set(false),
                        Err(failed) => {
                            error.set(Some(format!("{} The page could not check whether the season was created, so it was not sent again.", leagues::failure(&failed, None).text)));
                            busy.set(false);
                            return;
                        }
                    }
                }
                match leagues::create_season(&club_id, &body).await {
                    Ok(season) => on_done.emit(Some(season)),
                    Err(failed) => {
                        let failure = leagues::failure(&failed, None);
                        if failure.no_answer {
                            // Created after all? Look it up by league and name first.
                            match leagues::find_season(&club_id, &sent.league, &sent.name).await {
                                Ok(Some(found)) => {
                                    on_done.emit(Some(found));
                                    return;
                                }
                                Ok(None) => error.set(Some("The server did not answer, and the season was not created. You can send it again.".to_string())),
                                Err(_) => {
                                    unconfirmed.set(true);
                                    error.set(Some(format!("{} It is not known whether the season was created; the page will look for it before sending again.", failure.text)));
                                }
                            }
                        } else if let (true, Some(field)) = (failure.is("INVALID_LEAGUE_INPUT"), failure.field.clone()) {
                            let text = leagues::server_field_text(&field);
                            if leagues::form_field(&field) == "form" {
                                error.set(Some(text));
                            } else {
                                refused.set(Some((field, text)));
                            }
                        } else if failure.is("SEASON_CONFLICT") {
                            // Say why from the club's state as it is now, not as this form last saw it.
                            let fresh = (leagues::seasons(&club_id, 0).await, leagues::templates(&club_id).await);
                            on_stale.emit(());
                            error.set(Some(match fresh {
                                (Ok(page), Ok(list)) => leagues::create_conflict_reason(&sent, &page.seasons, &list.templates, failure.reason.as_deref(), &failure.text),
                                _ => failure.text,
                            }));
                        } else {
                            if failure.is_stale() {
                                on_stale.emit(());
                            }
                            error.set(Some(failure.text));
                        }
                        busy.set(false);
                    }
                }
            });
        })
    };
    let cancel = {
        let on_done = props.on_done.clone();
        Callback::from(move |_| on_done.emit(None))
    };
    let show = *submitted;
    let text = |field: &str| message(field, &refused, &problems, show);
    let number = Some(AttrValue::from("numeric"));
    let preview = draft.scoring().map(|scoring| scoring.words());
    let zone_hint = match (&now_there, zone == *viewer_zone) {
        (Some(now), true) => format!("Your own time zone. It is {} there now.", now.words()),
        (Some(now), false) => format!("It is {} there now. Your own time zone is {}.", now.words(), *viewer_zone),
        (None, _) => format!("An IANA name such as America/Chicago. Your own time zone is {}.", *viewer_zone),
    };

    html! {
        <form class="league-form league-season-form" novalidate=true {onsubmit} aria-label="New season">
            <h4>{"New season"}</h4>
            <p class="lobby-hint">
                {"A season is a run of games on a regular day and time. The server opens each game for registration up to 7 days before it starts; nobody is registered automatically. "}
                <strong>{"The dates, the template and the scoring cannot be changed once the season exists."}</strong>
            </p>
            <fieldset class="lobby-fieldset" disabled={*busy}>
                <div class="lobby-field-row">
                    <Field id="league-season-league" label="League" value={draft.league.clone()} list={Some(AttrValue::from("league-names"))}
                        maxlength={Some(AttrValue::from("50"))} oninput={edit(|draft, value| draft.league = value)} error={text("league")}
                        hint={Some(if league_names.is_empty() { "A league groups seasons by name. Use the same name for the next season.".to_string() }
                            else { "Pick an existing league to add a season to it, or type a new name.".to_string() })} />
                    <datalist id="league-names">
                        { for league_names.iter().map(|name| html! { <option value={name.clone()} /> }) }
                    </datalist>
                    <Field id="league-season-name" label="Season name" value={draft.name.clone()} maxlength={Some(AttrValue::from("50"))}
                        oninput={edit(|draft, value| draft.name = value)} error={text("name")} hint={Some("For example Spring 2027".to_string())} />
                </div>
                <div class={classes!("lobby-field", text("templateId").is_some().then_some("invalid"))}>
                    <label for="league-season-template">{"Template for every game"}</label>
                    <select id="league-season-template" class="lobby-input" onchange={choose(|draft, value| draft.template_id = value)}
                        aria-invalid={text("templateId").is_some().to_string()}>
                        <option value="" selected={draft.template_id.is_empty()}>{"Choose a template"}</option>
                        { for props.templates.iter().map(|template| html! {
                            <option value={template.id.clone()} selected={draft.template_id == template.id}>
                                {format!("{} · {} · buy-in {} chips · up to {} players", template.name, template.game_words(), leagues::group(template.buy_in), template.max_players)}
                            </option>
                        }) }
                    </select>
                    if let Some(problem) = text("templateId") {
                        <p class="lobby-field-error" role="alert">{problem}</p>
                    }
                </div>
            </fieldset>
            <fieldset class="lobby-fieldset league-schedule-fields" disabled={*busy}>
                <legend>{"Schedule"}</legend>
                <Field id="league-season-zone" label="Time zone of the schedule" value={draft.time_zone.clone()} list={Some(AttrValue::from("league-zones"))}
                    oninput={edit(|draft, value| draft.time_zone = value)} error={text("schedule.timeZone")} hint={Some(zone_hint)} />
                <datalist id="league-zones">
                    { for zones.iter().map(|name| html! { <option value={name.clone()} /> }) }
                </datalist>
                <div class="lobby-field-row">
                    <Field id="league-season-first" label="First game (date and time in that time zone)" kind="datetime-local" value={draft.first_local.clone()}
                        oninput={edit(|draft, value| draft.first_local = value)} error={text("schedule.firstLocal")}
                        hint={Some("Sets the weekday, or the day of the month, and the start time of every game. Within the next 366 days.".to_string())} />
                    <Field id="league-season-end" label="Last day of the season" kind="date" value={draft.ends_on.clone()}
                        oninput={edit(|draft, value| draft.ends_on = value)} error={text("schedule.endsOn")}
                        hint={Some("Included. At most 366 days after the first game.".to_string())} />
                </div>
                <div class={classes!("lobby-field", text("schedule.frequency").is_some().then_some("invalid"))}>
                    <label for="league-season-frequency">{"How often"}</label>
                    <select id="league-season-frequency" class="lobby-input" onchange={choose(|draft, value| draft.frequency = value)}>
                        <option value="weekly" selected={draft.frequency == "weekly"}>{"Every week"}</option>
                        <option value="biweekly" selected={draft.frequency == "biweekly"}>{"Every two weeks (14 days)"}</option>
                        <option value="monthly" selected={draft.frequency == "monthly"}>{"Every month, on the same day of the month"}</option>
                    </select>
                    if let Some(problem) = text("schedule.frequency") {
                        <p class="lobby-field-error" role="alert">{problem}</p>
                    }
                </div>
                if let Some(problem) = text("schedule") {
                    <p class="lobby-field-error league-schedule-error" role="alert">{problem}</p>
                }
                <p class="lobby-hint">
                    {"The games keep their clock time in that time zone through daylight-saving changes. A time skipped when clocks go forward moves forward by the change; a time that happens twice when clocks go back uses the first. In a month without the chosen day, the game is on the month's last day. The exact dates are the server's: you see them in the calendar once the season is created."}
                </p>
            </fieldset>
            <fieldset class="lobby-fieldset league-scoring-fields" disabled={*busy}>
                <legend>{"Scoring (league points, not chips)"}</legend>
                <div class="lobby-field-row">
                    <Field id="league-season-participation" label="Points for playing" value={draft.participation.clone()} inputmode={number.clone()}
                        oninput={edit(|draft, value| draft.participation = value)} error={text("scoring.participation")} hint={Some("0 to 10,000".to_string())} />
                    <Field id="league-season-opponent" label="Points per opponent beaten" value={draft.per_opponent.clone()} inputmode={number}
                        oninput={edit(|draft, value| draft.per_opponent = value)} error={text("scoring.perOpponentBeaten")}
                        hint={Some("0 to 10,000, for each player who finishes lower".to_string())} />
                </div>
                <Field id="league-season-places" label="Bonus points by place (1st, 2nd, 3rd…)" value={draft.by_place.clone()}
                    oninput={edit(|draft, value| draft.by_place = value)} error={text("scoring.byPlace")}
                    hint={Some("Up to 36 places, each 0 to 10,000. For example 10, 6, 3".to_string())} />
                if let Some(lines) = preview {
                    <ul class="league-scoring-preview" aria-label="Scoring as it will read">
                        { for lines.iter().map(|line| html! { <li>{line}</li> }) }
                    </ul>
                }
            </fieldset>
            if let Some(problem) = &*error {
                <p class="lobby-notice error inline league-form-error" role="alert">{problem}</p>
            } else if show && !problems.is_empty() {
                <p class="lobby-notice error inline league-form-error" role="alert">{"Check the marked fields."}</p>
            }
            <div class="league-form-actions">
                <button type="button" class="lobby-btn ghost small league-cancel" disabled={*busy} onclick={cancel}>{"Cancel"}</button>
                <button type="submit" class="lobby-btn primary small league-create-season" disabled={*busy} aria-busy={busy.to_string()}>
                    { if *busy { "Creating…" } else { "Create season" } }
                </button>
            </div>
        </form>
    }
}
