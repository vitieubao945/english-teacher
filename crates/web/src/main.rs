mod api;
mod app;
mod chat;
#[allow(dead_code, unused_imports)]
mod components;
mod lessons;
mod modal;
mod util;
mod vocab;

fn main() {
    console_error_panic_hook::set_once();
    leptos::mount::mount_to_body(app::App);
}
