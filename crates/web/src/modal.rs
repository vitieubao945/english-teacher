//! Modal controlled by a signal (same style as price-watch).

use icons::X;
use leptos::prelude::*;
use tw_merge::tw_merge;

use crate::components::ui::button::{Button, ButtonVariant};

#[component]
pub fn Modal(
    #[prop(into)] open: Signal<bool>,
    #[prop(into)] on_close: Callback<()>,
    #[prop(into)] title: Signal<String>,
    #[prop(optional, into)] class: String,
    children: ChildrenFn,
) -> impl IntoView {
    let esc = window_event_listener(leptos::ev::keydown, move |e| {
        if e.key() == "Escape" && open.get_untracked() {
            on_close.run(());
        }
    });
    on_cleanup(move || esc.remove());
    let class = tw_merge!(
        "fixed top-1/2 left-1/2 z-100 flex w-full max-w-[calc(100%-2rem)] -translate-x-1/2 -translate-y-1/2 flex-col gap-4 overflow-y-auto rounded-2xl border bg-background p-6 shadow-lg max-h-[85vh] sm:max-w-lg",
        class
    );
    view! {
        <Show when=move || open.get()>
            <div class="fixed inset-0 z-60 bg-black/50" on:click=move |_| on_close.run(()) />
            <div role="dialog" aria-modal="true" class=class.clone()>
                <button
                    type="button"
                    aria-label="Close"
                    class="absolute top-4 right-4 p-1 rounded-sm opacity-70 hover:opacity-100 focus:outline-none focus:ring-2 focus:ring-ring [&_svg]:size-4"
                    on:click=move |_| on_close.run(())
                >
                    <X />
                </button>
                <h2 class="pr-8 text-lg font-semibold">{title}</h2>
                {children()}
            </div>
        </Show>
    }
}

/// A deletion waiting for confirmation.
#[derive(Clone)]
pub struct Confirm {
    pub title: String,
    pub body: String,
    pub action: Callback<()>,
}

#[component]
pub fn ConfirmModal(confirm: RwSignal<Option<Confirm>>) -> impl IntoView {
    view! {
        <Modal
            open=Signal::derive(move || confirm.with(Option::is_some))
            on_close=move |_| confirm.set(None)
            title=Signal::derive(move || confirm.get().map(|c| c.title).unwrap_or_default())
        >
            <p class="text-sm text-muted-foreground">
                {move || confirm.get().map(|c| c.body)}
            </p>
            <div class="flex justify-end gap-2">
                <Button variant=ButtonVariant::Outline on:click=move |_| confirm.set(None)>
                    "Keep"
                </Button>
                <Button
                    variant=ButtonVariant::Destructive
                    on:click=move |_| {
                        if let Some(c) = confirm.get_untracked() {
                            confirm.set(None);
                            c.action.run(());
                        }
                    }
                >
                    "Delete"
                </Button>
            </div>
        </Modal>
    }
}
