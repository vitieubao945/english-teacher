use leptos::prelude::*;
use pulldown_cmark::{Event, Options, Parser, html};

/// The open page, stored in the `#...` part of the address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    Today,
    NewLesson,
    /// Ask, optionally about one lesson.
    Ask(Option<i64>),
    Vocab,
    Lesson(i64),
    Chat(i64),
}

impl Route {
    pub fn current() -> Self {
        let hash = window().location().hash().unwrap_or_default();
        let mut parts = hash.trim_start_matches("#/").split('/');
        let (page, id) = (parts.next(), parts.next().and_then(|s| s.parse().ok()));
        match (page, id) {
            (Some("new"), _) => Self::NewLesson,
            (Some("ask"), id) => Self::Ask(id),
            (Some("vocab"), _) => Self::Vocab,
            (Some("lesson"), Some(id)) => Self::Lesson(id),
            (Some("chat"), Some(id)) => Self::Chat(id),
            _ => Self::Today,
        }
    }

    pub fn href(self) -> String {
        match self {
            Self::Today => "#/".into(),
            Self::NewLesson => "#/new".into(),
            Self::Ask(None) => "#/ask".into(),
            Self::Ask(Some(id)) => format!("#/ask/{id}"),
            Self::Vocab => "#/vocab".into(),
            Self::Lesson(id) => format!("#/lesson/{id}"),
            Self::Chat(id) => format!("#/chat/{id}"),
        }
    }

    pub fn go(self) {
        let _ = window().location().set_hash(&self.href());
    }
}

/// Markdown → HTML, keeping line breaks. Raw HTML in the text is shown as plain text.
pub fn markdown(text: &str) -> String {
    let events =
        Parser::new_ext(text, Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH).map(|e| {
            match e {
                Event::Html(s) | Event::InlineHtml(s) => Event::Text(s),
                Event::SoftBreak => Event::HardBreak,
                e => e,
            }
        });
    let mut out = String::new();
    html::push_html(&mut out, events);
    out
}

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// `2026-12-17` → `17 Dec`
pub fn short_date(date: &str) -> String {
    let mut parts = date.split('-').skip(1).map(|p| p.parse::<usize>().ok());
    match (parts.next().flatten(), parts.next().flatten()) {
        (Some(m @ 1..=12), Some(d)) => format!("{d} {}", MONTHS[m - 1]),
        _ => date.to_string(),
    }
}

fn storage() -> Option<web_sys::Storage> {
    window().local_storage().ok().flatten()
}

/// Unfinished text, kept in the browser so that leaving the page does not lose it.
pub fn draft(name: &str) -> RwSignal<String> {
    let key = format!("draft-{name}");
    let saved = storage().and_then(|s| s.get_item(&key).ok().flatten());
    let signal = RwSignal::new(saved.unwrap_or_default());
    let name = name.to_string();
    Effect::new(move |_| {
        let text = signal.get();
        if text.is_empty() {
            clear_draft(&name);
        } else if let Some(s) = storage() {
            let _ = s.set_item(&key, &text);
        }
    });
    signal
}

pub fn clear_draft(name: &str) {
    if let Some(s) = storage() {
        let _ = s.remove_item(&format!("draft-{name}"));
    }
}

/// A yes/no setting kept in the browser between visits.
pub fn stored_flag(key: &'static str, default: bool) -> RwSignal<bool> {
    let saved = storage().and_then(|s| s.get_item(key).ok().flatten());
    let signal = RwSignal::new(saved.map_or(default, |v| v == "1"));
    Effect::new(move |_| {
        let on = signal.get();
        if let Some(s) = storage() {
            let _ = s.set_item(key, if on { "1" } else { "0" });
        }
    });
    signal
}
