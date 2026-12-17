//! The page of one lesson.

use english_core::*;
use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::api;
use crate::app::{Page, review_badge, use_ctx};
use crate::components::ui::badge::{Badge, BadgeVariant};
use crate::components::ui::button::{Button, ButtonVariant};
use crate::components::ui::table::{
    Table, TableBody, TableCell, TableHead, TableHeader, TableRow, TableWrapper,
};
use crate::modal::Confirm;
use crate::util::{Route, short_date};
use crate::vocab::VocabTable;

pub fn study_badge(status: &str) -> BadgeVariant {
    match status {
        "ok" | "resolved" => BadgeVariant::Success,
        "weak" | "retype_needed" | "open" => BadgeVariant::Warning,
        _ => BadgeVariant::Muted,
    }
}

#[component]
pub fn LessonPage(id: i64) -> impl IntoView {
    let lesson = LocalResource::new(move || api::lesson(id));
    view! {
        <Page>
            {move || {
                lesson
                    .get()
                    .map(|r| match r {
                        Ok(l) => view! { <Detail l /> }.into_any(),
                        Err(e) => view! { <p class="text-destructive">{e}</p> }.into_any(),
                    })
            }}
        </Page>
    }
}

#[component]
fn Detail(l: LessonDetail) -> impl IntoView {
    let ctx = use_ctx();
    let id = l.row.id;
    let title = l.row.title.clone();
    let today = ctx
        .overview
        .with_untracked(|o| o.as_ref().map(|o| o.today.clone()))
        .unwrap_or_default();
    let show_answers = RwSignal::new(false);

    let ask_delete = move |_| {
        ctx.confirm.set(Some(Confirm {
            title: "Delete this lesson?".into(),
            body: format!("Lesson “{title}” and its questions, vocabulary and review schedule will be permanently deleted."),
            action: Callback::new(move |_| {
                spawn_local(async move {
                    match api::delete_lesson(id).await {
                        Ok(()) => Route::Today.go(),
                        Err(e) => ctx.error.set(Some(e)),
                    }
                });
            }),
        }));
    };

    let reviews = l
        .row
        .reviews
        .into_iter()
        .map(|r| {
            view! {
                <li class="flex items-center gap-2 text-sm">
                    <span class="text-muted-foreground">
                        {format!("Round {}: {}", r.n, short_date(&r.due))}
                    </span>
                    <Badge variant=review_badge(&r.status, r.due <= today)>
                        {status_label(&r.status)}
                    </Badge>
                </li>
            }
        })
        .collect_view();

    let questions = l
        .questions
        .into_iter()
        .map(|q| {
            view! {
                <li class="flex flex-col gap-1 px-4 py-3">
                    <div class="flex items-start justify-between gap-4">
                        <p class="font-medium">{format!("{}. {}", q.no, q.question)}</p>
                        <Badge variant=study_badge(&q.status) class="mt-0.5 shrink-0">
                            {status_label(&q.status)}
                        </Badge>
                    </div>
                    <Show when=move || show_answers.get()>
                        <p>{q.model_answer.clone()}</p>
                    </Show>
                    {(!q.note.is_empty())
                        .then(|| view! { <p class="text-sm text-muted-foreground">{q.note}</p> })}
                </li>
            }
        })
        .collect_view();

    let has_weak = !l.weak_items.is_empty();
    let weak = l
        .weak_items
        .into_iter()
        .map(|w| {
            view! {
                <TableRow>
                    <TableCell>{w.item}</TableCell>
                    <TableCell>{w.correct_form}</TableCell>
                    <TableCell class="text-right tabular-nums">{w.times_wrong}</TableCell>
                    <TableCell>
                        <Badge variant=study_badge(&w.status)>{status_label(&w.status)}</Badge>
                    </TableCell>
                </TableRow>
            }
        })
        .collect_view();

    view! {
        <header class="flex flex-col gap-4">
            <div class="flex flex-col gap-2">
                <h1 class="text-2xl font-semibold">{format!("{id}. {}", l.row.title)}</h1>
                <p class="text-sm text-muted-foreground">
                    {format!("Learned on {}. {}", short_date(&l.row.date_learned), l.row.notes)}
                </p>
                <ul class="flex flex-wrap gap-x-6 gap-y-2">{reviews}</ul>
            </div>
            <div class="flex flex-wrap gap-2">
                <Button
                    variant=ButtonVariant::Success
                    attr:disabled=move || ctx.starting.get()
                    on:click=move |_| ctx.start_review(id)
                >
                    "Review this lesson"
                </Button>
                <Button variant=ButtonVariant::Outline href=Route::Ask(Some(id)).href()>
                    "Ask about this lesson"
                </Button>
                <Button
                    variant=ButtonVariant::Ghost
                    class="ml-auto text-destructive hover:text-destructive"
                    on:click=ask_delete
                >
                    "Delete lesson"
                </Button>
            </div>
        </header>

        <section class="grid gap-x-10 gap-y-6 lg:grid-cols-2">
            <div class="flex flex-col gap-2">
                <h2 class="font-semibold">"Text"</h2>
                <p class="leading-relaxed whitespace-pre-wrap">{l.original}</p>
            </div>
            <div class="flex flex-col gap-2">
                <h2 class="font-semibold">"Translation"</h2>
                <p class="leading-relaxed whitespace-pre-wrap text-muted-foreground">
                    {l.translation}
                </p>
            </div>
        </section>

        <section class="flex flex-col gap-3">
            <div class="flex items-center justify-between">
                <h2 class="font-semibold">"Questions"</h2>
                <Button
                    variant=ButtonVariant::Outline
                    on:click=move |_| show_answers.update(|s| *s = !*s)
                >
                    {move || if show_answers.get() { "Hide answers" } else { "Show answers" }}
                </Button>
            </div>
            <ol class="divide-y rounded-md border">{questions}</ol>
        </section>

        <section class="flex flex-col gap-3">
            <h2 class="font-semibold">"Vocabulary"</h2>
            <VocabTable items=l.vocab show_lesson=false />
        </section>

        {has_weak
            .then(|| {
                view! {
                    <section class="flex flex-col gap-3">
                        <h2 class="font-semibold">"Weak points"</h2>
                        <TableWrapper>
                            <Table>
                                <TableHeader>
                                    <TableRow>
                                        <TableHead>"Mistake"</TableHead>
                                        <TableHead>"Correct form"</TableHead>
                                        <TableHead class="text-right">"Times wrong"</TableHead>
                                        <TableHead>"Status"</TableHead>
                                    </TableRow>
                                </TableHeader>
                                <TableBody>{weak}</TableBody>
                            </Table>
                        </TableWrapper>
                    </section>
                }
            })}
    }
}
