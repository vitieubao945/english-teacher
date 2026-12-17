//! All vocabulary: search and filter by status.

use english_core::*;
use leptos::prelude::*;

use crate::api;
use crate::app::Page;
use crate::components::ui::badge::Badge;
use crate::components::ui::button::{Button, ButtonSize, ButtonVariant};
use crate::components::ui::input::{Input, InputType};
use crate::components::ui::table::{
    Table, TableBody, TableCell, TableHead, TableHeader, TableRow, TableWrapper,
};
use crate::lessons::study_badge;
use crate::util::Route;

#[component]
pub fn VocabPage() -> impl IntoView {
    let vocab = LocalResource::new(api::vocab);
    view! {
        <Page>
            <h1 class="text-2xl font-semibold">"Vocabulary"</h1>
            {move || {
                vocab
                    .get()
                    .map(|r| match r {
                        Ok(items) => view! { <Browser items /> }.into_any(),
                        Err(e) => view! { <p class="text-destructive">{e}</p> }.into_any(),
                    })
            }}
        </Page>
    }
}

const FILTERS: [(&str, &str); 4] = [
    ("", "All"),
    ("weak", "Weak"),
    ("new", "New"),
    ("ok", "Learned"),
];

#[component]
fn Browser(items: Vec<Vocab>) -> impl IntoView {
    let query = RwSignal::new(String::new());
    let filter = RwSignal::new("");
    let items = StoredValue::new(items);
    let shown = move || {
        let q = query.get().trim().to_lowercase();
        let f = filter.get();
        items.with_value(|all| {
            all.iter()
                .filter(|v| f.is_empty() || v.status == f)
                .filter(|v| {
                    v.word.to_lowercase().contains(&q) || v.meaning.to_lowercase().contains(&q)
                })
                .cloned()
                .collect::<Vec<_>>()
        })
    };
    let buttons = FILTERS
        .iter()
        .map(|&(status, label)| {
            let count = items.with_value(|all| {
                all.iter()
                    .filter(|v| status.is_empty() || v.status == status)
                    .count()
            });
            view! {
                {move || {
                    let on = filter.get() == status;
                    let variant = if on { ButtonVariant::Default } else { ButtonVariant::Outline };
                    view! {
                        <Button
                            variant=variant
                            size=ButtonSize::Sm
                            attr:aria-pressed=on.to_string()
                            on:click=move |_| filter.set(status)
                        >
                            {format!("{label} ({count})")}
                        </Button>
                    }
                }}
            }
        })
        .collect_view();
    view! {
        <div class="flex flex-wrap items-center gap-2">
            <Input
                r#type=InputType::Search
                class="sm:w-64"
                placeholder="Search word or meaning"
                bind_value=query
            />
            {buttons}
        </div>
        {move || {
            let items = shown();
            if items.is_empty() {
                view! { <p class="text-muted-foreground">"No matching words."</p> }.into_any()
            } else {
                view! { <VocabTable items show_lesson=true /> }.into_any()
            }
        }}
    }
}

#[component]
pub fn VocabTable(items: Vec<Vocab>, show_lesson: bool) -> impl IntoView {
    let rows = items
        .into_iter()
        .map(|v| {
            view! {
                <TableRow>
                    <TableCell class="font-medium">{v.word}</TableCell>
                    <TableCell>{v.meaning}</TableCell>
                    <TableCell class="text-muted-foreground">{v.note}</TableCell>
                    <TableCell class="text-right tabular-nums">{v.times_wrong}</TableCell>
                    <TableCell>
                        <Badge variant=study_badge(&v.status)>{status_label(&v.status)}</Badge>
                    </TableCell>
                    {show_lesson
                        .then(|| {
                            view! {
                                <TableCell>
                                    {v.lesson_id
                                        .map(|id| {
                                            view! {
                                                <a
                                                    class="underline underline-offset-4"
                                                    href=Route::Lesson(id).href()
                                                >
                                                    {format!("Lesson {id}")}
                                                </a>
                                            }
                                        })}
                                </TableCell>
                            }
                        })}
                </TableRow>
            }
        })
        .collect_view();
    view! {
        <TableWrapper>
            <Table>
                <TableHeader>
                    <TableRow>
                        <TableHead>"Word"</TableHead>
                        <TableHead>"Meaning"</TableHead>
                        <TableHead>"Note"</TableHead>
                        <TableHead class="text-right">"Times wrong"</TableHead>
                        <TableHead>"Status"</TableHead>
                        {show_lesson.then(|| view! { <TableHead>"Lesson"</TableHead> })}
                    </TableRow>
                </TableHeader>
                <TableBody>{rows}</TableBody>
            </Table>
        </TableWrapper>
    }
}
