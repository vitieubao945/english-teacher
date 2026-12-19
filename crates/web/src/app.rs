//! Page frame: sidebar, navigation, shared state and the "Today" page.

use english_core::*;
use icons::{
    BookOpen, CalendarCheck, Cloud, HardDrive, Languages, MessageCircle, PanelLeftClose,
    PanelLeftOpen, Plus, Trash2,
};
use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::api;
use crate::chat::{AskPage, ChatPage, NewLessonPage};
use crate::components::ui::alert::{Alert, AlertDescription};
use crate::components::ui::badge::{Badge, BadgeVariant};
use crate::components::ui::button::{Button, ButtonVariant};
use crate::components::ui::table::{
    Table, TableBody, TableCell, TableHead, TableHeader, TableRow, TableWrapper,
};
use crate::lessons::LessonPage;
use crate::modal::{Confirm, ConfirmModal};
use crate::util::{Route, short_date, stored_flag};
use crate::vocab::VocabPage;

#[derive(Clone, Copy)]
pub struct Ctx {
    pub overview: RwSignal<Option<Overview>>,
    pub error: RwSignal<Option<String>>,
    pub route: RwSignal<Route>,
    pub confirm: RwSignal<Option<Confirm>>,
    /// A chat is being created (locks the buttons against double clicks).
    pub starting: RwSignal<bool>,
    /// Changes each time the learner comes back to this tab.
    pub focused: RwSignal<u32>,
}

impl Ctx {
    pub fn reload(self) {
        spawn_local(async move {
            match api::overview().await {
                Ok(o) => self.overview.set(Some(o)),
                Err(e) => self.error.set(Some(e)),
            }
        });
    }

    /// Creates a chat and opens it. `done` runs on success.
    pub fn start(self, req: NewChat, done: impl FnOnce() + 'static) {
        if self.starting.get_untracked() {
            return;
        }
        self.starting.set(true);
        self.error.set(None);
        spawn_local(async move {
            match api::new_chat(req).await {
                Ok(id) => {
                    done();
                    self.reload();
                    Route::Chat(id).go();
                }
                Err(e) => self.error.set(Some(e)),
            }
            self.starting.set(false);
        });
    }

    pub fn start_review(self, lesson_id: i64) {
        let req = NewChat {
            kind: ChatKind::Review,
            lesson_id: Some(lesson_id),
            text: String::new(),
            translation: String::new(),
        };
        self.start(req, || {});
    }

    /// The next lesson to review, skipping lesson `skip`.
    pub fn next_due(self, skip: Option<i64>) -> Option<LessonRow> {
        self.overview.with(|o| {
            let o = o.as_ref()?;
            let id = o.due.iter().find(|id| Some(**id) != skip)?;
            o.lessons.iter().find(|l| l.id == *id).cloned()
        })
    }
}

pub fn use_ctx() -> Ctx {
    expect_context()
}

#[component]
pub fn App() -> impl IntoView {
    let ctx = Ctx {
        overview: RwSignal::new(None),
        error: RwSignal::new(None),
        route: RwSignal::new(Route::current()),
        confirm: RwSignal::new(None),
        starting: RwSignal::new(false),
        focused: RwSignal::new(0),
    };
    provide_context(ctx);
    window_event_listener_untyped("hashchange", move |_| {
        ctx.route.set(Route::current());
        ctx.error.set(None);
        ctx.reload();
    });
    ctx.reload();
    // Another machine may have changed the data while this tab was in the background.
    window_event_listener_untyped("visibilitychange", move |_| {
        if !document().hidden() {
            ctx.focused.update(|n| *n += 1);
            ctx.reload();
        }
    });

    view! {
        <div class="flex h-dvh flex-col md:flex-row">
            <Sidebar />
            <main class="flex min-h-0 min-w-0 flex-1 flex-col">
                {move || {
                    ctx.error
                        .get()
                        .map(|e| {
                            view! {
                                <div class="p-4 pb-0">
                                    <Alert class="border-destructive/50 text-destructive">
                                        <AlertDescription>{e}</AlertDescription>
                                    </Alert>
                                </div>
                            }
                        })
                }}
                {move || match ctx.route.get() {
                    Route::Today => view! { <TodayPage /> }.into_any(),
                    Route::NewLesson => view! { <NewLessonPage /> }.into_any(),
                    Route::Ask(id) => view! { <AskPage lesson_id=id /> }.into_any(),
                    Route::Vocab => view! { <VocabPage /> }.into_any(),
                    Route::Lesson(id) => view! { <LessonPage id /> }.into_any(),
                    Route::Chat(id) => view! { <ChatPage id /> }.into_any(),
                }}
            </main>
        </div>
        <ConfirmModal confirm=ctx.confirm />
    }
}

/// Scroll container for every page except chats.
#[component]
pub fn Page(children: Children) -> impl IntoView {
    view! {
        <div class="flex-1 overflow-y-auto">
            <div class="mx-auto flex w-full max-w-5xl flex-col gap-8 px-4 py-6 md:px-8 md:py-10">
                {children()}
            </div>
        </div>
    }
}

const NAV: &str = "flex items-center gap-2.5 rounded-md px-3 py-2 text-sm whitespace-nowrap hover:bg-accent aria-[current=page]:bg-accent aria-[current=page]:font-medium [&_svg]:size-4 [&_svg]:shrink-0";

#[component]
fn Sidebar() -> impl IntoView {
    let ctx = use_ctx();
    let current = move |r: Route| (ctx.route.get() == r).then_some("page");
    let due = move || ctx.overview.with(|o| o.as_ref().map_or(0, |o| o.due.len()));
    // Collapsed on wide screens: only the icons stay. Small screens always show the top bar.
    let open = stored_flag("sidebar-open", true);
    let toggle = move || open.update(|o| *o = !*o);
    let _shortcut = window_event_listener(leptos::ev::keydown, move |e| {
        if (e.ctrl_key() || e.meta_key()) && e.key().eq_ignore_ascii_case("b") {
            e.prevent_default();
            toggle();
        }
    });
    // Labels and badges hide when collapsed.
    let label = move || if open.get() { "" } else { "md:hidden" };
    let tip = move |text: &'static str| (!open.get()).then_some(text);
    view! {
        <aside class=move || {
            format!(
                "flex shrink-0 flex-col border-b bg-muted/40 md:border-r md:border-b-0 md:transition-[width] {}",
                if open.get() { "md:w-64" } else { "md:w-14" },
            )
        }>
            <div class=move || {
                format!(
                    "hidden items-center px-3 pt-3 md:flex {}",
                    if open.get() { "justify-between" } else { "justify-center px-2" },
                )
            }>
                <Show when=move || open.get()>
                    <a class="truncate px-3 font-semibold" href=Route::Today.href()>
                        "English Teacher"
                    </a>
                </Show>
                <button
                    type="button"
                    class="rounded-md p-2 text-muted-foreground hover:bg-accent hover:text-foreground [&_svg]:size-4"
                    aria-label=move || if open.get() { "Hide sidebar" } else { "Show sidebar" }
                    title=move || {
                        if open.get() { "Hide sidebar (Ctrl+B)" } else { "Show sidebar (Ctrl+B)" }
                    }
                    on:click=move |_| toggle()
                >
                    {move || {
                        if open.get() {
                            view! { <PanelLeftClose /> }.into_any()
                        } else {
                            view! { <PanelLeftOpen /> }.into_any()
                        }
                    }}
                </button>
            </div>
            <nav class=move || {
                format!(
                    "flex gap-1 overflow-x-auto p-2 md:flex-col {}",
                    if open.get() { "md:p-3 md:pt-1" } else { "md:px-2 md:pt-1" },
                )
            }>
                <a
                    class=NAV
                    href=Route::Today.href()
                    aria-current=move || current(Route::Today)
                    title=move || tip("Today")
                >
                    <span class="relative flex">
                        <CalendarCheck />
                        <Show when=move || { !open.get() && due() > 0 }>
                            <span class="absolute -top-1 -right-1 hidden size-2 rounded-full bg-warning md:block" />
                        </Show>
                    </span>
                    <span class=label>"Today"</span>
                    <Show when=move || { due() > 0 }>
                        <Badge variant=BadgeVariant::Warning class=Signal::derive(move || format!("md:ml-auto {}", label()))>
                            {due}
                        </Badge>
                    </Show>
                </a>
                <a
                    class=NAV
                    href=Route::NewLesson.href()
                    aria-current=move || current(Route::NewLesson)
                    title=move || tip("New lesson")
                >
                    <Plus />
                    <span class=label>"New lesson"</span>
                </a>
                <a
                    class=NAV
                    href=Route::Ask(None).href()
                    aria-current=move || current(Route::Ask(None))
                    title=move || tip("Ask")
                >
                    <MessageCircle />
                    <span class=label>"Ask"</span>
                </a>
                <a
                    class=NAV
                    href=Route::Vocab.href()
                    aria-current=move || current(Route::Vocab)
                    title=move || tip("Vocabulary")
                >
                    <Languages />
                    <span class=label>"Vocabulary"</span>
                </a>
            </nav>
            <Show when=move || open.get()>
                <div class="hidden min-h-0 flex-1 flex-col md:flex">
                    <h2 class="px-6 pt-3 pb-2 text-xs font-medium text-muted-foreground">
                        "Recent chats"
                    </h2>
                    <ul class="flex-1 overflow-y-auto px-3 pb-3">
                        <For
                            each=move || ctx.overview.get().map(|o| o.chats).unwrap_or_default()
                            key=|c| (c.id, c.title.clone())
                            let:chat
                        >
                            <ChatLink chat />
                        </For>
                    </ul>
                    <p class="flex items-center gap-2 border-t px-6 py-3 text-xs text-muted-foreground [&_svg]:size-3.5">
                        {move || {
                            ctx.overview
                                .with(|o| o.as_ref().map(|o| o.cloud))
                                .map(|cloud| {
                                    if cloud {
                                        view! { <Cloud /> "Data shared through Turso" }.into_any()
                                    } else {
                                        view! { <HardDrive /> "Data on this machine" }.into_any()
                                    }
                                })
                        }}
                    </p>
                </div>
            </Show>
        </aside>
    }
}

#[component]
fn ChatLink(chat: ChatRow) -> impl IntoView {
    let ctx = use_ctx();
    let route = Route::Chat(chat.id);
    let title = chat.title.clone();
    let ask_delete = move |_| {
        ctx.confirm.set(Some(Confirm {
            title: "Delete this chat?".into(),
            body: format!(
                "“{title}” will be deleted. Lessons, vocabulary and review results stay."
            ),
            action: Callback::new(move |_| {
                spawn_local(async move {
                    match api::delete_chat(chat.id).await {
                        Ok(()) if ctx.route.get_untracked() == route => Route::Today.go(),
                        Ok(()) => ctx.reload(),
                        Err(e) => ctx.error.set(Some(e)),
                    }
                });
            }),
        }));
    };
    view! {
        <li class="group relative">
            <a
                class="block truncate rounded-md py-2 pr-9 pl-3 text-sm hover:bg-accent aria-[current=page]:bg-accent"
                href=route.href()
                title=chat.title.clone()
                aria-current=move || (ctx.route.get() == route).then_some("page")
            >
                {chat.title.clone()}
            </a>
            <button
                type="button"
                aria-label="Delete chat"
                class="absolute top-1/2 right-1.5 -translate-y-1/2 rounded p-1.5 text-muted-foreground opacity-0 group-hover:opacity-100 hover:text-destructive focus-visible:opacity-100 [&_svg]:size-3.5"
                on:click=ask_delete
            >
                <Trash2 />
            </button>
        </li>
    }
}

pub fn review_badge(status: &str, overdue: bool) -> BadgeVariant {
    match status {
        "done" => BadgeVariant::Success,
        _ if overdue => BadgeVariant::Warning,
        _ => BadgeVariant::Muted,
    }
}

#[component]
fn TodayPage() -> impl IntoView {
    let ctx = use_ctx();
    view! {
        <Page>
            {move || {
                ctx.overview
                    .get()
                    .map(|o| {
                        if o.lessons.is_empty() {
                            view! { <EmptyStart /> }.into_any()
                        } else {
                            view! { <DueList o=o.clone() /> <AllLessons o /> }.into_any()
                        }
                    })
            }}
        </Page>
    }
}

#[component]
fn EmptyStart() -> impl IntoView {
    view! {
        <div class="flex flex-col items-start gap-4">
            <h1 class="text-2xl font-semibold">"No lessons yet"</h1>
            <p class="text-muted-foreground">
                "Send an English text with your translation to start."
            </p>
            <Button variant=ButtonVariant::Success href=Route::NewLesson.href()>
                "Start a new lesson"
            </Button>
        </div>
    }
}

#[component]
fn DueList(o: Overview) -> impl IntoView {
    let ctx = use_ctx();
    let due: Vec<_> = o
        .due
        .iter()
        .filter_map(|id| o.lessons.iter().find(|l| l.id == *id).cloned())
        .collect();
    if due.is_empty() {
        let next = o
            .lessons
            .iter()
            .flat_map(|l| l.reviews.iter().filter(|r| r.status != "done"))
            .map(|r| r.due.clone())
            .min();
        return view! {
            <section class="flex flex-col items-start gap-4">
                <h1 class="text-2xl font-semibold">"Nothing to review today"</h1>
                <p class="text-muted-foreground">
                    {next
                        .map_or(
                            "You have finished every review.".to_string(),
                            |d| format!("Next review: {}.", short_date(&d)),
                        )}
                </p>
                <Button variant=ButtonVariant::Success href=Route::NewLesson.href()>
                    "Start a new lesson"
                </Button>
            </section>
        }
        .into_any();
    }
    let count = due.len();
    let rows = due
        .into_iter()
        .enumerate()
        .map(|(i, l)| {
            let r = l.due.clone().unwrap_or(Review {
                n: 1,
                due: String::new(),
                status: String::new(),
            });
            let when = if r.due == o.today {
                "due today".to_string()
            } else {
                format!("overdue since {}", short_date(&r.due))
            };
            let partial = if r.status == "partial" {
                ", in progress"
            } else {
                ""
            };
            let weak = if l.weak > 0 {
                format!(", weak points: {}", l.weak)
            } else {
                String::new()
            };
            let id = l.id;
            // The first lesson is the one to do now.
            let variant = if i == 0 {
                ButtonVariant::Success
            } else {
                ButtonVariant::Outline
            };
            view! {
                <li class="flex items-center gap-4 px-4 py-3.5">
                    <div class="min-w-0 flex-1">
                        <a class="font-medium hover:underline" href=Route::Lesson(id).href()>
                            {format!("{id}. {}", l.title)}
                        </a>
                        <p class="text-sm text-muted-foreground">
                            {format!("Round {}, {when}{partial}{weak}", r.n)}
                        </p>
                    </div>
                    <Button
                        variant=variant
                        attr:disabled=move || ctx.starting.get()
                        on:click=move |_| ctx.start_review(id)
                    >
                        "Review"
                    </Button>
                </li>
            }
        })
        .collect_view();
    view! {
        <section class="flex flex-col gap-4">
            <h1 class="text-2xl font-semibold">{format!("Lessons to review today: {count}")}</h1>
            <ul class="divide-y rounded-xl border bg-card">{rows}</ul>
        </section>
    }
    .into_any()
}

#[component]
fn AllLessons(o: Overview) -> impl IntoView {
    let today = StoredValue::new(o.today);
    let rows = o
        .lessons
        .into_iter()
        .map(|l| {
            let reviews = l
                .reviews
                .into_iter()
                .map(|r| {
                    let overdue = today.with_value(|t| r.due <= *t);
                    view! {
                        <TableCell>
                            <div class="flex items-center gap-2">
                                <span class="tabular-nums">{short_date(&r.due)}</span>
                                <Badge variant=review_badge(&r.status, overdue)>
                                    {status_label(&r.status)}
                                </Badge>
                            </div>
                        </TableCell>
                    }
                })
                .collect_view();
            view! {
                <TableRow>
                    <TableCell>
                        <a class="font-medium hover:underline" href=Route::Lesson(l.id).href()>
                            {format!("{}. {}", l.id, l.title)}
                        </a>
                    </TableCell>
                    <TableCell class="tabular-nums">{short_date(&l.date_learned)}</TableCell>
                    {reviews}
                    <TableCell class="text-right tabular-nums">{l.weak}</TableCell>
                </TableRow>
            }
        })
        .collect_view();
    view! {
        <section class="flex flex-col gap-4">
            <h2 class="flex items-center gap-2 text-lg font-semibold [&_svg]:size-5">
                <BookOpen />
                "All lessons"
            </h2>
            <TableWrapper>
                <Table>
                    <TableHeader>
                        <TableRow>
                            <TableHead>"Lesson"</TableHead>
                            <TableHead>"Learned"</TableHead>
                            <TableHead>"Round 1"</TableHead>
                            <TableHead>"Round 2"</TableHead>
                            <TableHead>"Round 3"</TableHead>
                            <TableHead class="text-right">"Weak points"</TableHead>
                        </TableRow>
                    </TableHeader>
                    <TableBody>{rows}</TableBody>
                </Table>
            </TableWrapper>
        </section>
    }
}
