// Primo Poker WebAssembly client - library entry point

pub mod app;
pub mod components;
pub mod config;
pub mod services;
pub mod types;
pub mod utils;

/// Entry point called by the generated JS glue once the module is loaded.
#[cfg(target_arch = "wasm32")]
#[wasm_bindgen::prelude::wasm_bindgen(start)]
pub fn run_app() {
    wasm_logger::init(wasm_logger::Config::default());
    yew::Renderer::<app::App>::new().render();
}
