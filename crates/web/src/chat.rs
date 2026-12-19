//! Chats, the new lesson form and the Ask page.

use english_core::*;
use icons::{ArrowUp, Check, LoaderCircle};
use leptos::html;
use leptos::prelude::*;
use leptos::task::spawn_local;
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::Closure;
use web_sys::{EventSource, MessageEvent};

use crate::api;
use crate::app::{Page, use_ctx};
use crate::components::ui::alert::{Alert, AlertDescription};
use crate::components::ui::button::{Button, ButtonSize, ButtonVariant};
use crate::components::ui::label::Label;
use crate::modal::Modal;
use crate::util::{Route, clear_draft, draft, markdown};

const FIELD: &str = "w-full rounded-md border border-input bg-transparent px-3 py-2 text-[0.9375rem] leading-relaxed outline-none placeholder:text-muted-foreground focus-visible:border-ring focus-visible:ring-2 focus-visible:ring-ring/50 dark:bg-input/30";

/// Message box: Enter sends, Shift+Enter adds a new line.
#[component]
fn Composer(
    text: RwSignal<String>,
    #[prop(into)] busy: Signal<bool>,
    #[prop(into)] on_send: Callback<()>,
    placeholder: &'static str,
) -> impl IntoView {
    let input = NodeRef::<html::Textarea>::new();
    let form = NodeRef::<html::Form>::new();
    // Grows with its content up to about half the screen (max-h in the class).
    Effect::new(move |_| {
        text.track();
        // Wait for the next frame: only then does the textarea hold the new text.
        request_animation_frame(move || {
            let (Some(el), Some(form)) = (
                input.try_get_untracked().flatten(),
                form.try_get_untracked().flatten(),
            ) else {
                return;
            };
            // Measuring needs height:auto, which shrinks the box for a moment. Hold the
            // form at its height meanwhile, or the messages above grow, the browser
            // clamps their scroll position and the reader loses their place.
            let form_style = web_sys::HtmlElement::style(&form);
            let _ = form_style.set_property("min-height", &format!("{}px", form.offset_height()));
            let inner = el.scroll_top();
            let style = web_sys::HtmlElement::style(&el);
            let _ = style.set_property("height", "auto");
            let _ = style.set_property("height", &format!("{}px", el.scroll_height()));
            el.set_scroll_top(inner);
            let _ = form_style.remove_property("min-height");
        });
    });
    Effect::new(move |_| {
        if let Some(el) = input.get() {
            let _ = el.focus();
        }
    });
    let can_send = move || !busy.get() && !text.with(|t| t.trim().is_empty());
    let submit = move || {
        if can_send() {
            on_send.run(());
        }
    };
    view! {
        <form
            node_ref=form
            class="mx-auto w-full max-w-3xl px-4 pb-4"
            on:submit=move |e| {
                e.prevent_default();
                submit();
            }
        >
            <div class="flex items-end gap-2 rounded-2xl border border-input bg-background p-2 shadow-sm focus-within:border-ring focus-within:ring-2 focus-within:ring-ring/50 dark:bg-input/30">
                <textarea
                    node_ref=input
                    rows="1"
                    aria-label="Message"
                    class="max-h-[45dvh] min-h-9 flex-1 resize-none bg-transparent px-2 py-1.5 text-[0.9375rem] leading-relaxed outline-none placeholder:text-muted-foreground"
                    placeholder=placeholder
                    bind:value=text
                    on:keydown=move |e| {
                        // Vietnamese input methods use Enter to confirm a word: do not send then.
                        let composing = e.is_composing() || e.key_code() == 229;
                        if e.key() == "Enter" && !e.shift_key() && !composing {
                            e.prevent_default();
                            submit();
                        }
                    }
                />
                <Button
                    variant=ButtonVariant::Success
                    size=ButtonSize::Icon
                    class="rounded-xl"
                    attr:r#type="submit"
                    attr:aria-label="Send"
                    attr:disabled=move || !can_send()
                >
                    <ArrowUp />
                </Button>
            </div>
            <p class="mt-1.5 text-center text-xs text-muted-foreground">
                "Enter to send, Shift + Enter for a new line"
            </p>
        </form>
    }
}

#[component]
pub fn NewLessonPage() -> impl IntoView {
    let ctx = use_ctx();
    let original = draft("lesson-original");
    let translation = draft("lesson-translation");
    let disabled = move || ctx.starting.get() || original.with(|t| t.trim().is_empty());
    let submit = move |e: web_sys::SubmitEvent| {
        e.prevent_default();
        if disabled() {
            return;
        }
        let req = NewChat {
            kind: ChatKind::Lesson,
            lesson_id: None,
            text: original.get_untracked(),
            translation: translation.get_untracked(),
        };
        ctx.start(req, move || {
            original.try_set(String::new());
            translation.try_set(String::new());
            clear_draft("lesson-original");
            clear_draft("lesson-translation");
        });
    };
    view! {
        <Page>
            <form class="flex flex-col gap-6" on:submit=submit>
                <div class="flex flex-col gap-2">
                    <h1 class="text-2xl font-semibold">"New lesson"</h1>
                    <p class="text-muted-foreground">
                        "The teacher checks your translation, lists useful words and asks questions. The lesson is saved with reviews after 1, 3 and 7 days."
                    </p>
                </div>
                <div class="grid gap-6 lg:grid-cols-2">
                    <div class="flex flex-col gap-2">
                        <Label html_for="original">"English text"</Label>
                        <textarea id="original" class=FIELD rows="16" bind:value=original />
                    </div>
                    <div class="flex flex-col gap-2">
                        <Label html_for="translation">"Your translation"</Label>
                        <textarea
                            id="translation"
                            class=FIELD
                            rows="16"
                            placeholder="Leave out anything you cannot translate yet"
                            bind:value=translation
                        />
                    </div>
                </div>
                <Button
                    variant=ButtonVariant::Success
                    size=ButtonSize::Lg
                    attr:r#type="submit"
                    attr:disabled=disabled
                >
                    "Check my work"
                </Button>
            </form>
        </Page>
    }
}

#[component]
pub fn AskPage(lesson_id: Option<i64>) -> impl IntoView {
    let ctx = use_ctx();
    let text = draft("ask");
    let send = move |()| {
        let req = NewChat {
            kind: ChatKind::Ask,
            lesson_id,
            text: text.get_untracked(),
            translation: String::new(),
        };
        ctx.start(req, move || {
            text.try_set(String::new());
            clear_draft("ask");
        });
    };
    let title = move || {
        let lesson = lesson_id.and_then(|id| {
            ctx.overview.with(|o| {
                Some(
                    o.as_ref()?
                        .lessons
                        .iter()
                        .find(|l| l.id == id)?
                        .title
                        .clone(),
                )
            })
        });
        lesson.map_or("What would you like to ask?".to_string(), |t| {
            format!("Ask about “{t}”")
        })
    };
    view! {
        <div class="flex flex-1 flex-col justify-end md:justify-center">
            <div class="mx-auto w-full max-w-3xl px-4 pb-6">
                <h1 class="text-2xl font-semibold">{title}</h1>
                <p class="mt-2 text-muted-foreground">
                    "Ask about a word, grammar, or a sentence to correct. Words you ask about are saved for review."
                </p>
            </div>
            <Composer text busy=ctx.starting on_send=send placeholder="Example: What is the difference between affect and effect?" />
        </div>
    }
}

#[component]
pub fn ChatPage(id: i64) -> impl IntoView {
    let ctx = use_ctx();
    let detail = RwSignal::new(None::<ChatDetail>);
    let live = RwSignal::new(Live::default());
    let text = draft(&format!("chat-{id}"));
    let show_lesson = RwSignal::new(false);
    let scroller = NodeRef::<html::Div>::new();

    let near_bottom = move || {
        scroller
            .get_untracked()
            .is_none_or(|el| el.scroll_height() - el.scroll_top() - el.client_height() < 120)
    };
    let to_bottom = move || {
        request_animation_frame(move || {
            if let Some(el) = scroller.try_get_untracked().flatten() {
                el.set_scroll_top(el.scroll_height());
            }
        });
    };

    // The start of a review is read from the top: first the text, then the questions.
    let is_review = move |d: &ChatDetail| d.chat.kind == ChatKind::Review && d.text.is_some();
    let opening = move || {
        detail.with_untracked(|d| {
            d.as_ref()
                .is_some_and(|d| is_review(d) && d.messages.len() <= 2)
        })
    };

    // Live state. A new `rev` means the message list changed: reload it before updating
    // the screen, so the visible text never flickers.
    let latest = StoredValue::new(Live::default());
    let known_rev = StoredValue::new(None::<u64>);
    let loading = StoredValue::new(false);
    let refresh = move || {
        if loading.get_value() {
            return;
        }
        loading.set_value(true);
        spawn_local(async move {
            loop {
                let rev = latest.with_value(|l| l.rev);
                let result = api::chat(id).await;
                if live.is_disposed() {
                    return;
                }
                match result {
                    Ok(d) => {
                        let first = detail.with_untracked(Option::is_none);
                        let follow = first || near_bottom();
                        detail.set(Some(d));
                        known_rev.set_value(Some(rev));
                        live.set(latest.get_value());
                        if follow && !opening() {
                            to_bottom();
                        }
                    }
                    Err(e) => {
                        ctx.error.set(Some(e));
                        break;
                    }
                }
                if latest.with_value(|l| l.rev) == rev {
                    break;
                }
            }
            loading.set_value(false);
            ctx.reload();
        });
    };
    let on_event = Closure::<dyn Fn(MessageEvent)>::new(move |e: MessageEvent| {
        let Some(l) = e
            .data()
            .as_string()
            .and_then(|s| serde_json::from_str::<Live>(&s).ok())
        else {
            return;
        };
        latest.set_value(l.clone());
        if known_rev.get_value() != Some(l.rev) {
            refresh();
        } else if !loading.get_value() {
            let follow = near_bottom() && !opening();
            live.set(l);
            if follow {
                to_bottom();
            }
        }
    });
    if let Ok(source) = EventSource::new(&format!("/api/chats/{id}/live")) {
        source.set_onmessage(Some(on_event.as_ref().unchecked_ref()));
        let keep = StoredValue::new_local((source, on_event));
        on_cleanup(move || keep.with_value(|(source, _)| source.close()));
    }

    Effect::new(move |before: Option<()>| {
        ctx.focused.track();
        if before.is_some() {
            refresh();
        }
    });

    let busy = Signal::derive(move || live.with(|l| l.phase != Phase::Idle));
    let send = move |()| {
        let body = text.get_untracked();
        ctx.error.set(None);
        // Block a second send while the server accepts this one.
        live.update(|l| l.phase = Phase::Waiting);
        spawn_local(async move {
            let result = api::send(id, body).await;
            if live.is_disposed() {
                // Already on another page: only the draft needs clearing.
                if result.is_ok() {
                    clear_draft(&format!("chat-{id}"));
                }
                return;
            }
            match result {
                Ok(()) => {
                    text.set(String::new());
                    to_bottom();
                }
                Err(e) => {
                    ctx.error.set(Some(e));
                    live.set(latest.get_value());
                }
            }
        });
    };
    let retry = move |_| {
        spawn_local(async move {
            if let Err(e) = api::retry(id).await {
                ctx.error.set(Some(e));
            }
        });
    };
    let mark_done = move |_| {
        spawn_local(async move {
            match api::review_done(id).await {
                Ok(()) => refresh(),
                Err(e) => ctx.error.set(Some(e)),
            }
        });
    };

    // This chat's review round: None = not a scheduled review, Some(is it done).
    let review_done = Memo::new(move |_| {
        detail.with(|d| {
            let d = d.as_ref()?;
            let (n, l) = (d.review_n?, d.lesson.as_ref()?);
            Some(l.reviews.iter().any(|r| r.n == n && r.status == "done"))
        })
    });
    let lesson = Memo::new(move |_| {
        detail.with(|d| d.as_ref()?.lesson.as_ref().map(|l| (l.id, l.title.clone())))
    });
    // The last message has no reply and nothing is running (an error, or the server restarted).
    let stuck = move || {
        !busy.get()
            && detail.with(|d| {
                d.as_ref()
                    .and_then(|d| d.messages.last())
                    .is_some_and(|m| m.role == "user")
            })
    };

    view! {
        <header class="flex min-h-14 flex-wrap items-center gap-2 border-b px-4 py-2 md:px-6">
            <h1 class="min-w-0 flex-1 truncate font-medium">
                {move || detail.with(|d| d.as_ref().map(|d| d.chat.title.clone()))}
            </h1>
            <Show when=move || lesson.with(Option::is_some)>
                <Button
                    variant=ButtonVariant::Outline
                    size=ButtonSize::Sm
                    on:click=move |_| show_lesson.set(true)
                >
                    "Show text"
                </Button>
            </Show>
            <Show when=move || review_done.get() == Some(false)>
                <Button
                    variant=ButtonVariant::Outline
                    size=ButtonSize::Sm
                    attr:disabled=move || busy.get()
                    on:click=mark_done
                >
                    "Mark as done"
                </Button>
            </Show>
        </header>

        <div node_ref=scroller class="min-h-0 flex-1 overflow-y-auto">
            <div class="mx-auto flex w-full max-w-3xl flex-col gap-6 px-4 py-6">
                <For
                    each=move || detail.get().map(|d| d.messages).unwrap_or_default()
                    key=|m| m.id
                    let:message
                >
                    {
                        let text = detail
                            .with_untracked(|d| {
                                let d = d.as_ref().filter(|d| is_review(d))?;
                                let first = d.messages.first()?.id == message.id;
                                d.text.clone().filter(|_| first)
                            });
                        view! {
                            <Bubble message />
                            {text.map(|text| view! { <ReadingText text /> })}
                        }
                    }
                </For>
                {move || (busy.get()).then(|| view! { <Typing live /> })}
                <Show when=stuck>
                    <Alert class="border-destructive/50">
                        <AlertDescription>
                            {move || {
                                live.with(|l| l.error.clone())
                                    .unwrap_or_else(|| "Your last message has no reply yet.".into())
                            }}
                        </AlertDescription>
                        <Button
                            class="mt-3"
                            variant=ButtonVariant::Outline
                            size=ButtonSize::Sm
                            on:click=retry
                        >
                            "Send again"
                        </Button>
                    </Alert>
                </Show>
                <Show when=move || review_done.get() == Some(true) && !busy.get()>
                    <NextReview done=lesson.get_untracked().map(|(id, _)| id) />
                </Show>
            </div>
        </div>

        <Composer text busy on_send=send placeholder="Answer or ask a question…" />

        <Modal
            open=show_lesson
            on_close=move |_| show_lesson.set(false)
            title=Signal::derive(move || lesson.get().map(|(_, t)| t).unwrap_or_default())
            class="sm:max-w-2xl"
        >
            <p class="leading-relaxed whitespace-pre-wrap">
                {move || detail.with(|d| d.as_ref()?.text.clone())}
            </p>
            {move || {
                lesson
                    .get()
                    .map(|(id, _)| {
                        view! {
                            <a
                                class="text-sm underline underline-offset-4"
                                href=Route::Lesson(id).href()
                            >
                                "Open the lesson page (with translation and answers)"
                            </a>
                        }
                    })
            }}
        </Modal>
    }
}

/// The lesson text above the review questions. It can be folded to practise from memory.
#[component]
fn ReadingText(text: String) -> impl IntoView {
    view! {
        <details open class="rounded-xl border bg-card px-5 py-4">
            <summary class="cursor-pointer font-medium">"Reading text"</summary>
            <p class="mt-3 leading-relaxed whitespace-pre-wrap">{text}</p>
        </details>
    }
}

#[component]
fn Bubble(message: Message) -> impl IntoView {
    let is_user = message.role == "user";
    let html = markdown(&message.text);
    if is_user {
        return view! {
            <div class="md ml-auto max-w-[85%] rounded-2xl bg-secondary px-4 py-2.5" inner_html=html />
        }
        .into_any();
    }
    let saved = (!message.saved.is_empty()).then(|| {
        view! {
            <p class="mt-3 flex items-start gap-1.5 text-sm text-success-dark dark:text-success [&_svg]:mt-0.5 [&_svg]:size-4 [&_svg]:shrink-0">
                <Check />
                {message.saved.join(". ")}
            </p>
        }
    });
    let failed = message.save_error.map(|e| {
        view! {
            <p class="mt-3 text-sm text-destructive">
                {format!("The results of this turn were not saved: {e}")}
            </p>
        }
    });
    view! {
        <article>
            <div class="md" inner_html=html />
            {saved}
            {failed}
        </article>
    }
    .into_any()
}

#[component]
fn Typing(live: RwSignal<Live>) -> impl IntoView {
    let status = move || {
        live.with(|l| match l.phase {
            Phase::Waiting => Some("Reading your message…"),
            Phase::Saving => Some("Saving your results, you can start reading…"),
            _ => None,
        })
    };
    view! {
        <article aria-live="polite">
            <div class="md" inner_html=move || live.with(|l| markdown(&l.text)) />
            {move || {
                status()
                    .map(|s| {
                        view! {
                            <p class="mt-3 flex items-center gap-2 text-sm text-muted-foreground [&_svg]:size-4 [&_svg]:animate-spin">
                                <LoaderCircle />
                                {s}
                            </p>
                        }
                    })
            }}
        </article>
    }
}

#[component]
fn NextReview(done: Option<i64>) -> impl IntoView {
    let ctx = use_ctx();
    view! {
        <div class="flex flex-wrap items-center gap-3 rounded-xl border bg-card p-4">
            {move || match ctx.next_due(done) {
                Some(l) => {
                    let id = l.id;
                    view! {
                        <p class="flex-1">
                            "This lesson is done. Next: "
                            <span class="font-medium">{format!("{id}. {}", l.title)}</span>
                        </p>
                        <Button
                            variant=ButtonVariant::Success
                            attr:disabled=move || ctx.starting.get()
                            on:click=move |_| ctx.start_review(id)
                        >
                            "Review next lesson"
                        </Button>
                    }
                        .into_any()
                }
                None => {
                    view! { <p>"This lesson is done. Nothing else to review today."</p> }
                        .into_any()
                }
            }}
        </div>
    }
}
