//! The `<save>{json}</save>` block at the end of a reply: split from the visible text, then stored.

use anyhow::{Context, Result, bail};
use english_core::ChatKind;
use serde::Deserialize;
use std::collections::{BTreeMap, HashSet};

use crate::db::{Chat, Db, Store, today};
use crate::sql::{DbError, lit, num};

const OPEN: &str = "<save>";
const CLOSE: &str = "</save>";

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Ops {
    lesson: Option<NewLesson>,
    questions: Vec<QuestionResult>,
    vocab: Vec<VocabResult>,
    weak_add: Vec<WeakAdd>,
    weak_wrong: Vec<i64>,
    weak_resolved: Vec<i64>,
    review: Option<ReviewResult>,
}

#[derive(Debug, Deserialize)]
struct NewLesson {
    title: String,
    text: String,
    translation: String,
    #[serde(default)]
    notes: String,
    questions: Vec<NewQuestion>,
    #[serde(default)]
    vocab: Vec<VocabResult>,
}

#[derive(Debug, Deserialize)]
struct NewQuestion {
    question: String,
    model_answer: String,
    #[serde(default)]
    note: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Outcome {
    Correct,
    Wrong,
}

#[derive(Debug, Deserialize)]
struct QuestionResult {
    no: i64,
    result: Outcome,
    #[serde(default)]
    note: String,
}

#[derive(Debug, Deserialize)]
struct VocabResult {
    word: String,
    #[serde(default)]
    meaning: String,
    result: Option<Outcome>,
    #[serde(default)]
    note: String,
}

#[derive(Debug, Deserialize)]
struct WeakAdd {
    kind: String,
    item: String,
    correct_form: String,
    #[serde(default)]
    all_lessons: bool,
}

#[derive(Debug, Deserialize)]
struct ReviewResult {
    status: String,
    #[serde(default)]
    notes: String,
}

/// Result of saving: lines for the learner and a note for Claude.
#[derive(Debug, Default)]
pub struct Applied {
    pub summary: Vec<String>,
    pub note_for_claude: String,
}

/// The text the learner may see, and true once the `<save>` block has started.
/// Holds back a tail that could be the start of `<save>` so it never flashes on screen.
pub fn visible(text: &str) -> (&str, bool) {
    if let Some(i) = text.find(OPEN) {
        return (text[..i].trim_end(), true);
    }
    for n in (1..OPEN.len()).rev() {
        if text.ends_with(&OPEN[..n]) {
            return (&text[..text.len() - n], false);
        }
    }
    (text, false)
}

/// The JSON inside the block, if there is one.
pub fn block(text: &str) -> Option<&str> {
    let start = text.find(OPEN)? + OPEN.len();
    let body = &text[start..];
    let body = &body[..body.find(CLOSE).unwrap_or(body.len())];
    let body = body.trim();
    let body = body
        .strip_prefix("```json")
        .or(body.strip_prefix("```"))
        .unwrap_or(body);
    Some(body.strip_suffix("```").unwrap_or(body).trim())
}

/// A finished reply, ready to be stored.
pub struct Turn<'a> {
    pub chat_id: i64,
    pub session_id: &'a str,
    /// The visible part of the reply.
    pub shown: &'a str,
}

/// Stores the reply together with the results in its block, all or nothing.
/// `save_error` is shown to the learner when the block had to be given up.
pub async fn store(
    db: &Db,
    turn: &Turn<'_>,
    json: Option<&str>,
    save_error: Option<&str>,
) -> Result<()> {
    let Some(json) = json else {
        return db
            .add_reply(
                turn.chat_id,
                turn.session_id,
                turn.shown,
                &[],
                save_error,
                "",
            )
            .await;
    };
    let ops: Ops = serde_json::from_str(json).context("invalid JSON")?;
    let tx = db.begin().await?;
    let result = async {
        let chat = tx.chat(turn.chat_id).await?;
        let done = run(&tx, &chat, ops).await?;
        tx.add_reply(
            turn.chat_id,
            turn.session_id,
            turn.shown,
            &done.summary,
            save_error,
            &done.note_for_claude,
        )
        .await
    }
    .await;
    match result {
        Ok(()) => tx.commit().await,
        Err(e) => {
            let _ = tx.rollback().await;
            Err(e)
        }
    }
}

/// True if Claude can fix this error by sending a better block (not a database failure).
pub fn is_block_error(e: &anyhow::Error) -> bool {
    !e.chain().any(|c| c.is::<DbError>())
}

async fn run(db: &Store, chat: &Chat, mut ops: Ops) -> Result<Applied> {
    let today = today().to_string();
    let mut out = Applied::default();
    let mut lesson_id = chat.row.lesson_id;

    if let Some(l) = ops.lesson {
        if chat.row.kind != ChatKind::Lesson {
            bail!("`lesson` is only for new lessons");
        }
        if let Some(id) = lesson_id {
            bail!("this lesson is already saved as lesson {id}, do not send `lesson` again");
        }
        if l.questions.is_empty() {
            bail!("`lesson.questions` is empty");
        }
        let (text, translation) = (tidy(&l.text), tidy(&l.translation));
        check_text(&chat.source_text, &text, &translation)?;
        let id = db
            .insert_lesson(&l.title, &text, &translation, &l.notes)
            .await?;
        let rows: Vec<String> = (1..)
            .zip(&l.questions)
            .map(|(no, q)| {
                let (question, answer) = (lit(&q.question), lit(&q.model_answer));
                format!("({id},{no},{question},{answer},'{today}',{})", lit(&q.note))
            })
            .collect();
        db.write(&format!(
            "INSERT INTO questions (lesson_id, no, question, model_answer, last_asked, note)
             VALUES {};
             UPDATE chats SET lesson_id={id}, title={} WHERE id={}",
            rows.join(","),
            lit(&format!("Lesson {id}: {}", l.title)),
            chat.row.id
        ))
        .await?;
        add_vocab(db, chat.row.id, Some(id), &l.vocab, &today).await?;
        lesson_id = Some(id);
        out.summary.push(format!(
            "Saved lesson {id}: {} (questions: {}, words: {})",
            l.title,
            l.questions.len(),
            l.vocab.len()
        ));
        out.note_for_claude = format!("saved as lesson {id}");
    }

    let (mut right, mut wrong) = (0, 0);
    if !ops.questions.is_empty() {
        let id = lesson_id.context("this chat has no lesson yet, so it has no questions")?;
        let known = db
            .batch(&format!("SELECT no FROM questions WHERE lesson_id={id}"))
            .await?;
        let known: Vec<i64> = known[0].iter().filter_map(|r| r.get(0).ok()).collect();
        // One result per question: the last one counts.
        let results: BTreeMap<i64, _> = ops.questions.iter().map(|q| (q.no, q)).collect();
        let mut sql = vec![];
        for (no, q) in results {
            if !known.contains(&no) {
                bail!("lesson {id} has no question {no}");
            }
            let (status, add) = match q.result {
                Outcome::Correct => ("ok", 0),
                Outcome::Wrong => ("retype_needed", 1),
            };
            sql.push(format!(
                "UPDATE questions SET status='{status}', times_wrong=times_wrong+{add},
                    last_asked='{today}', {}{} WHERE lesson_id={id} AND no={no}",
                set_wrong_chat(q.result, chat.row.id),
                set_note(&q.note)
            ));
            if add == 0 { right += 1 } else { wrong += 1 }
        }
        db.write(&sql.join(";")).await?;
    }
    if right + wrong > 0 {
        out.summary.push(match (right, wrong) {
            (_, 0) => format!("Questions: {right} correct"),
            (0, _) => format!("Questions: {wrong} to retype"),
            _ => format!("Questions: {right} correct, {wrong} to retype"),
        });
    }

    let (mut right, mut wrong) = (0, 0);
    if !ops.vocab.is_empty() {
        // Prefer the word from the current lesson, then the newest one elsewhere.
        let mut seen = HashSet::new();
        ops.vocab
            .retain(|v| seen.insert(v.word.trim().to_lowercase()));
        let find: Vec<_> = ops
            .vocab
            .iter()
            .map(|v| {
                format!(
                    "SELECT id FROM vocab WHERE lower(word)=lower({})
                     ORDER BY (lesson_id IS {}) DESC, id DESC LIMIT 1",
                    lit(v.word.trim()),
                    num(lesson_id)
                )
            })
            .collect();
        let found = db.batch(&find.join(";")).await?;
        let (mut sql, mut unknown) = (vec![], vec![]);
        for (mut v, found) in ops.vocab.into_iter().zip(found) {
            let outcome = v.result.unwrap_or(Outcome::Wrong);
            let (status, add) = match outcome {
                Outcome::Correct => ("ok", 0),
                Outcome::Wrong => ("weak", 1),
            };
            if let Some(row) = found.first() {
                sql.push(format!(
                    "UPDATE vocab SET status='{status}', times_wrong=times_wrong+{add},
                        last_asked='{today}', {}{} WHERE id={}",
                    set_wrong_chat(outcome, chat.row.id),
                    set_note(&v.note),
                    row.get::<i64>(0)?
                ));
            } else {
                v.result = Some(outcome);
                unknown.push(v);
            }
            if add == 0 { right += 1 } else { wrong += 1 }
        }
        if !sql.is_empty() {
            db.write(&sql.join(";")).await?;
        }
        add_vocab(db, chat.row.id, lesson_id, &unknown, &today).await?;
    }
    if right > 0 {
        out.summary.push(format!("Words: {right} remembered"));
    }
    if wrong > 0 {
        out.summary.push(format!("Words: {wrong} to ask again"));
    }

    let mut sql = vec![];
    for w in &ops.weak_add {
        if !["grammar", "vocab", "answer"].contains(&w.kind.as_str()) {
            bail!("`weak_add.kind` must be grammar, vocab or answer");
        }
        sql.push(format!(
            "INSERT INTO weak_items (kind, lesson_id, item, correct_form, date_added)
             VALUES ({},{},{},{},'{today}') RETURNING id",
            lit(&w.kind),
            num(lesson_id.filter(|_| !w.all_lessons)),
            lit(&w.item),
            lit(&w.correct_form)
        ));
    }
    let mut added = vec![];
    if !sql.is_empty() {
        for (w, rows) in ops.weak_add.iter().zip(db.write(&sql.join(";")).await?) {
            let id: i64 = rows
                .first()
                .context("the weak point was not added")?
                .get(0)?;
            added.push(format!("W{id} = {}", w.item));
        }
    }
    if !added.is_empty() {
        out.summary
            .push(format!("Weak points added: {}", added.len()));
        if !out.note_for_claude.is_empty() {
            out.note_for_claude.push_str("; ");
        }
        out.note_for_claude
            .push_str(&format!("new weak points: {}", added.join("; ")));
    }

    for id in &ops.weak_wrong {
        update_weak(db, *id, "status='open', times_wrong=times_wrong+1").await?;
    }
    for id in &ops.weak_resolved {
        update_weak(db, *id, "status='resolved'").await?;
    }
    if !ops.weak_resolved.is_empty() {
        out.summary
            .push(format!("Weak points fixed: {}", ops.weak_resolved.len()));
    }

    if let Some(r) = ops.review {
        let (ChatKind::Review, Some(id)) = (chat.row.kind, lesson_id) else {
            bail!("`review` is only for reviews");
        };
        if !["done", "partial"].contains(&r.status.as_str()) {
            bail!("`review.status` must be done or partial");
        }
        out.summary.push(match chat.review_n {
            Some(n) => db.mark_review(id, n, &r.status).await?,
            None => format!("Lesson {id}: extra practice, schedule unchanged"),
        });
        if !r.notes.is_empty() {
            db.write(&format!(
                "UPDATE lessons SET notes={} WHERE id={id}",
                lit(&r.notes)
            ))
            .await?;
        }
    }
    Ok(out)
}

/// Single spaces, no spaces around lines, and exactly one blank line between paragraphs.
fn tidy(text: &str) -> String {
    let mut out = String::new();
    let mut gap = "";
    for line in text.lines() {
        let words: Vec<_> = line.split_whitespace().collect();
        if words.is_empty() {
            gap = if out.is_empty() { "" } else { "\n\n" };
            continue;
        }
        out.push_str(gap);
        out.push_str(&words.join(" "));
        gap = "\n";
    }
    out
}

/// Claude rewrites the text to correct it, so check that nothing was dropped, added or merged.
fn check_text(source: &str, text: &str, translation: &str) -> Result<()> {
    let words = |s: &str| s.split_whitespace().count();
    let (sent, got) = (words(source), words(text));
    if sent.abs_diff(got) > 2 + sent / 10 {
        bail!(
            "`lesson.text` has {got} words but the learner's text has {sent}: \
             send the whole text, corrected but not shortened or rewritten"
        );
    }
    let paragraphs = |s: &str| tidy(s).split("\n\n").count();
    let (sent, got) = (paragraphs(source), paragraphs(text));
    if got < sent {
        bail!(
            "`lesson.text` has {got} paragraphs but the learner's text has {sent}: \
             keep every paragraph, with \\n\\n between them"
        );
    }
    let translated = paragraphs(translation);
    if translated != got {
        bail!(
            "`lesson.translation` has {translated} paragraphs but `lesson.text` has {got}: \
             use the same paragraphs, with \\n\\n between them"
        );
    }
    Ok(())
}

/// Keeps the old note when there is no new one.
fn set_note(note: &str) -> String {
    match note {
        "" => String::new(),
        note => format!(", note={}", lit(note)),
    }
}

/// Wrong: the next review asks it again. Right: only a later chat clears that, so a retyped
/// answer is still asked next time.
fn set_wrong_chat(result: Outcome, chat_id: i64) -> String {
    match result {
        Outcome::Wrong => format!("wrong_chat={chat_id}"),
        Outcome::Correct => {
            format!("wrong_chat=CASE WHEN wrong_chat={chat_id} THEN wrong_chat END")
        }
    }
}

async fn add_vocab(
    db: &Store,
    chat_id: i64,
    lesson_id: Option<i64>,
    words: &[VocabResult],
    today: &str,
) -> Result<()> {
    let mut rows = vec![];
    for v in words {
        if v.word.trim().is_empty() || v.meaning.trim().is_empty() {
            bail!(
                "the word `{}` is not in the data yet, so it needs both `word` and `meaning`",
                v.word
            );
        }
        let (status, wrong, asked) = match v.result {
            None => ("new", 0, ""),
            Some(Outcome::Correct) => ("ok", 0, today),
            Some(Outcome::Wrong) => ("weak", 1, today),
        };
        rows.push(format!(
            "({},{},{},'{status}',{wrong},'{asked}',{},{})",
            lit(v.word.trim()),
            lit(v.meaning.trim()),
            num(lesson_id),
            lit(&v.note),
            num((wrong > 0).then_some(chat_id))
        ));
    }
    if !rows.is_empty() {
        db.write(&format!(
            "INSERT INTO vocab
                (word, meaning, lesson_id, status, times_wrong, last_asked, note, wrong_chat)
             VALUES {}",
            rows.join(",")
        ))
        .await?;
    }
    Ok(())
}

async fn update_weak(db: &Store, id: i64, set: &str) -> Result<()> {
    let changed = db
        .write(&format!(
            "UPDATE weak_items SET {set} WHERE id={id} RETURNING id"
        ))
        .await?;
    if changed[0].is_empty() {
        bail!("there is no weak point W{id}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const LESSON: &str = r#"{"lesson":{"title":"Cats","text":"Cats are nice.",
        "translation":"Mèo.","questions":[{"question":"Q?","model_answer":"A."}],
        "vocab":[{"word":"cat","meaning":"mèo"},{"word":"care","meaning":"chăm","result":"wrong"}]}}"#;

    async fn lesson_chat() -> (Db, i64) {
        let db = Db::temp().await;
        let chat = db
            .create_chat(
                ChatKind::Lesson,
                None,
                None,
                "New lesson",
                "Cat are nice.",
                "s",
                "Hi",
            )
            .await
            .unwrap();
        (db, chat.row.id)
    }

    async fn apply(db: &Db, chat_id: i64, json: &str) -> Result<()> {
        let turn = Turn {
            chat_id,
            session_id: "s",
            shown: "Good.",
        };
        store(db, &turn, Some(json), None).await
    }

    #[test]
    fn hides_save_block_while_streaming() {
        assert_eq!(visible("Tốt lắm!\n\n<sa"), ("Tốt lắm!\n\n", false));
        assert_eq!(visible("Tốt!\n\n<save>{\"a\""), ("Tốt!", true));
        assert_eq!(visible("a < b"), ("a < b", false));
        assert_eq!(block("x <save>```json\n{}\n```</save>"), Some("{}"));
        assert_eq!(block("nothing here"), None);
    }

    #[test]
    fn tidies_spaces_but_keeps_paragraphs() {
        assert_eq!(
            tidy("\n  My  cat \r\n\r\n \n\nIt is\u{a0}nice. \n- Yes.\n\n"),
            "My cat\n\nIt is nice.\n- Yes."
        );
        assert_eq!(tidy(" \n"), "");
    }

    #[test]
    fn rejects_a_text_that_lost_something() {
        let source = "my cat are nice.\n\n\nit sleep all day.";
        let good = "My cat is nice.\n\nIt sleeps all day.";
        let vi = "Mèo của tôi dễ thương.\n\nNó ngủ cả ngày.";
        check_text(source, good, vi).unwrap();
        // A single line break in the source may become a new paragraph.
        check_text(&source.replace("\n\n\n", "\n"), good, vi).unwrap();
        for (text, translation) in [
            ("My cat is nice. It sleeps all day.", "Mèo."),
            ("My cat.\n\nSleeps.", vi),
            (good, "Mèo của tôi dễ thương. Nó ngủ cả ngày."),
        ] {
            let e = check_text(source, text, translation).unwrap_err();
            assert!(is_block_error(&e), "Claude is asked to send it again");
        }
    }

    #[tokio::test]
    async fn saves_lesson_then_grades_it() {
        let (db, chat) = lesson_chat().await;
        apply(&db, chat, LESSON).await.unwrap();
        let l = db.lesson(1).await.unwrap();
        assert_eq!(l.original, "Cats are nice.");
        assert_eq!(l.row.reviews.len(), 3);
        assert!(l.row.due.is_none());
        assert_eq!(
            (l.vocab[0].status.as_str(), l.vocab[1].status.as_str()),
            ("new", "weak")
        );
        assert!(
            apply(&db, chat, LESSON).await.is_err(),
            "the lesson must not be saved twice"
        );

        let graded = r#"{"questions":[{"no":1,"result":"wrong","note":"it's cats; missing -s"}],
            "vocab":[{"word":"Cat","result":"correct"}],
            "weak_add":[{"kind":"grammar","item":"-s","correct_form":"cats","all_lessons":true}]}"#;
        apply(&db, chat, graded).await.unwrap();
        let saved = db.chat(chat).await.unwrap();
        assert!(saved.started && saved.pending_note.contains("W1"));
        let l = db.lesson(1).await.unwrap();
        assert_eq!(l.questions[0].status, "retype_needed");
        assert_eq!(l.questions[0].times_wrong, 1);
        assert_eq!(l.questions[0].note, "it's cats; missing -s");
        assert_eq!(l.vocab[0].status, "ok");
    }

    #[tokio::test]
    async fn bad_block_changes_nothing() {
        let (db, chat) = lesson_chat().await;
        apply(&db, chat, LESSON).await.unwrap();
        let bad = r#"{"questions":[{"no":1,"result":"wrong"},{"no":9,"result":"wrong"}]}"#;
        assert!(apply(&db, chat, bad).await.is_err());
        assert_eq!(db.lesson(1).await.unwrap().questions[0].times_wrong, 0);
        assert_eq!(
            db.messages(chat).await.unwrap().len(),
            2,
            "the failed reply is not stored"
        );
    }

    #[tokio::test]
    async fn review_marks_only_its_own_round() {
        let (db, chat) = lesson_chat().await;
        apply(&db, chat, LESSON).await.unwrap();
        db.write("UPDATE reviews SET due='2020-01-01' WHERE n<3")
            .await
            .unwrap();
        let n = db.lesson_row(1).await.unwrap().due.map(|r| r.n);
        let c = db
            .create_chat(ChatKind::Review, Some(1), n, "Review", "", "s2", "Hi")
            .await
            .unwrap();
        assert_eq!(c.review_n, Some(1));
        for _ in 0..2 {
            apply(&db, c.row.id, r#"{"review":{"status":"done"}}"#)
                .await
                .unwrap();
        }
        let row = db.lesson_row(1).await.unwrap();
        assert_eq!(row.reviews[0].status, "done");
        assert_eq!(row.due.unwrap().n, 2);
    }

    async fn review_chat(db: &Db) -> i64 {
        let c = db
            .create_chat(ChatKind::Review, Some(1), None, "Review", "", "r", "Hi")
            .await
            .unwrap();
        c.row.id
    }

    #[tokio::test]
    async fn review_asks_again_only_what_went_wrong_last_time() {
        let (db, chat) = lesson_chat().await;
        // Question 1 not answered yet, "care" translated wrongly, "cat" fine.
        apply(&db, chat, LESSON).await.unwrap();
        let first = review_chat(&db).await;
        let ctx = db.lesson_context(1, Some(first)).await.unwrap();
        assert!(ctx.contains("Only what went wrong"));
        assert!(ctx.contains("\n1 | Q? |") && ctx.contains("\ncare |"));
        assert!(!ctx.contains("\ncat |"), "never wrong, so not asked");

        // Wrong, then retyped correctly: still asked next time. "care" right at once: done.
        for json in [
            r#"{"questions":[{"no":1,"result":"wrong"}],"vocab":[{"word":"care","result":"correct"}]}"#,
            r#"{"questions":[{"no":1,"result":"correct"}]}"#,
        ] {
            apply(&db, first, json).await.unwrap();
        }
        let second = review_chat(&db).await;
        let ctx = db.lesson_context(1, Some(second)).await.unwrap();
        assert!(ctx.contains("\n1 | Q? |"));
        assert!(!ctx.contains("\ncare |") && !ctx.contains("\ncat |"));
        assert_eq!(db.lesson_row(1).await.unwrap().weak, 1);

        // Right at once: nothing is left, so the next review picks at random.
        apply(
            &db,
            second,
            r#"{"questions":[{"no":1,"result":"correct"}]}"#,
        )
        .await
        .unwrap();
        let third = review_chat(&db).await;
        let ctx = db.lesson_context(1, Some(third)).await.unwrap();
        assert!(ctx.contains("picked these questions and words at random"));
        assert!(ctx.contains("\n1 | Q? |") && ctx.contains("\ncare |") && ctx.contains("\ncat |"));
        assert_eq!(ctx, db.lesson_context(1, Some(third)).await.unwrap());
        // Outside a review, everything.
        assert!(
            !db.lesson_context(1, None)
                .await
                .unwrap()
                .contains("This review")
        );
    }

    #[tokio::test]
    async fn an_old_database_asks_again_what_was_ever_wrong() {
        let file = std::env::temp_dir().join(format!("english-{}.db", uuid::Uuid::new_v4()));
        let db = Db::open_local(&file).await.unwrap();
        let chat = db
            .create_chat(
                ChatKind::Lesson,
                None,
                None,
                "New",
                "Cat are nice.",
                "s",
                "Hi",
            )
            .await
            .unwrap();
        apply(&db, chat.row.id, LESSON).await.unwrap();
        db.write(
            "ALTER TABLE questions DROP COLUMN wrong_chat;
             ALTER TABLE vocab DROP COLUMN wrong_chat",
        )
        .await
        .unwrap();
        drop(db);
        let db = Db::open_local(&file).await.unwrap();
        let r = db
            .batch("SELECT word FROM vocab WHERE wrong_chat=0")
            .await
            .unwrap();
        assert_eq!(r[0].len(), 1, "only `care` was wrong");
    }

    #[tokio::test]
    async fn copies_everything_into_an_empty_database_only() {
        let (db, chat) = lesson_chat().await;
        apply(&db, chat, LESSON).await.unwrap();
        let copy = Db::temp().await;
        db.copy_to(&copy).await.unwrap();
        assert_eq!(copy.lesson(1).await.unwrap(), db.lesson(1).await.unwrap());
        assert_eq!(copy.messages(chat).await.unwrap().len(), 2);
        assert!(db.copy_to(&copy).await.is_err());
    }

    #[tokio::test]
    async fn deleting_a_lesson_keeps_its_chat() {
        let (db, chat) = lesson_chat().await;
        apply(&db, chat, LESSON).await.unwrap();
        db.delete_lesson(1).await.unwrap();
        assert!(db.vocab().await.unwrap().is_empty());
        assert_eq!(db.chat(chat).await.unwrap().row.lesson_id, None);
        db.delete_chat(chat).await.unwrap();
        assert!(db.messages(chat).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn resending_a_message_does_not_add_it_twice() {
        let (db, chat) = lesson_chat().await;
        db.add_question(chat, "Hi").await.unwrap();
        assert_eq!(db.messages(chat).await.unwrap().len(), 1);
        db.add_question(chat, "It's me; really?").await.unwrap();
        let messages = db.messages(chat).await.unwrap();
        assert_eq!(messages[1].text, "It's me; really?");
        assert!(db.add_question(99, "Hi").await.is_err());
    }

    /// Saves a whole lesson on a real Turso database, then rolls it back. Run it with
    /// `TURSO_DATABASE_URL=... TURSO_AUTH_TOKEN=... cargo test -- --ignored`.
    #[tokio::test]
    #[ignore = "needs a Turso database"]
    async fn works_on_turso() {
        let env = |key| std::env::var(key).unwrap();
        let db = Db::open_cloud(&env("TURSO_DATABASE_URL"), &env("TURSO_AUTH_TOKEN"))
            .await
            .unwrap();
        let before = db.overview().await.unwrap();

        let tx = db.begin().await.unwrap();
        let chat = tx
            .create_chat(
                ChatKind::Lesson,
                None,
                None,
                "It's; new",
                "Cat are nice.",
                "s",
                "Hi",
            )
            .await
            .unwrap();
        assert_eq!(chat.row.title, "It's; new");
        run(&tx, &chat, serde_json::from_str(LESSON).unwrap())
            .await
            .unwrap();
        let chat = tx.chat(chat.row.id).await.unwrap();
        let graded = r#"{"questions":[{"no":1,"result":"wrong","note":"it's"}],
            "vocab":[{"word":"Cat","result":"correct"}],
            "weak_add":[{"kind":"grammar","item":"-s","correct_form":"cats"}]}"#;
        run(&tx, &chat, serde_json::from_str(graded).unwrap())
            .await
            .unwrap();
        let lesson = tx.lesson(chat.row.lesson_id.unwrap()).await.unwrap();
        assert_eq!(lesson.original, "Cats are nice.");
        assert_eq!(lesson.questions[0].note, "it's");
        assert_eq!((lesson.vocab.len(), lesson.weak_items.len()), (2, 1));
        // A failed statement must not block the database: the rollback still works.
        assert!(tx.batch("SELECT * FROM no_such_table").await.is_err());
        tx.rollback().await.unwrap();

        assert!(
            db.write("SELECT 1; SELECT * FROM no_such_table")
                .await
                .is_err()
        );
        assert_eq!(db.overview().await.unwrap(), before);
    }
}
