// Small form controls shared by the lobby components.
use wasm_bindgen::JsValue;
use web_sys::HtmlInputElement;
use yew::prelude::*;

#[derive(Properties, PartialEq)]
pub struct LobbySelectProps {
    /// Currently selected option value.
    pub value: AttrValue,
    /// `(value, label)` pairs.
    pub options: Vec<(AttrValue, AttrValue)>,
    pub onchange: Callback<String>,
    #[prop_or_default]
    pub id: Option<AttrValue>,
    #[prop_or_default]
    pub label: Option<AttrValue>,
    #[prop_or_default]
    pub disabled: bool,
}

/// A `<select>` whose shown option always follows `value`.
///
/// The `selected` attribute stops having any effect once the user has touched
/// a select, so the element's `value` property is set after every render.
#[function_component(LobbySelect)]
pub fn lobby_select(props: &LobbySelectProps) -> Html {
    let node = use_node_ref();
    {
        let node = node.clone();
        let value = props.value.clone();
        use_effect(move || {
            if let Some(element) = node.get() {
                let _ = js_sys::Reflect::set(
                    &element,
                    &JsValue::from_str("value"),
                    &JsValue::from_str(&value),
                );
            }
        });
    }
    let onchange = {
        let callback = props.onchange.clone();
        Callback::from(move |event: Event| {
            // A <select> exposes `value` exactly like an <input>.
            callback.emit(event.target_unchecked_into::<HtmlInputElement>().value())
        })
    };

    html! {
        <select
            ref={node}
            class="lobby-select"
            id={props.id.clone()}
            aria-label={props.label.clone()}
            disabled={props.disabled}
            {onchange}
        >
            { for props.options.iter().map(|(value, label)| html! {
                <option value={value.clone()} selected={*value == props.value}>{label.clone()}</option>
            }) }
        </select>
    }
}

/// Text of an `<input>` from its input/change event.
pub fn input_value<E: AsRef<web_sys::Event>>(event: &E) -> String {
    event
        .as_ref()
        .target()
        .map(|target| {
            js_sys::Reflect::get(&target, &JsValue::from_str("value"))
                .ok()
                .and_then(|value| value.as_string())
                .unwrap_or_default()
        })
        .unwrap_or_default()
}

/// Move keyboard focus to the element behind a `NodeRef`, if it is rendered.
pub fn focus_node(node: &NodeRef) {
    if let Some(element) = node.cast::<web_sys::HtmlElement>() {
        let _ = element.focus();
    }
}

/// The element that has focus right now, to hand focus back to later.
pub fn focused_element() -> Option<web_sys::HtmlElement> {
    use wasm_bindgen::JsCast;
    web_sys::window()?
        .document()?
        .active_element()?
        .dyn_into::<web_sys::HtmlElement>()
        .ok()
}
