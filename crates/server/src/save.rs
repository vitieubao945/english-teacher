//! The `<save>{json}</save>` block at the end of a reply: split from the visible text, then stored in SQLite.

use anyhow::{Context, Result, bail};
use english_core::ChatKind;
use rusqlite::{OptionalExtension, params};
use serde::Deserialize;

use crate::db::{Chat, Db, today};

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
    #[serde(default)]
    corrections: Vec<Correction>,
    translation: String,
    #[serde(default)]
    notes: String,
    questions: Vec<NewQuestion>,
    #[serde(default)]
    vocab: Vec<VocabResult>,
}

#[derive(Debug, Deserialize)]
struct Correction {
    wrong: String,
    right: String,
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

/// Applies one block. If anything is wrong, nothing is saved and the error goes back to Claude.
pub fn apply(db: &mut Db, chat_id: i64, json: &str) -> Result<Applied> {
    let ops: Ops = serde_json::from_str(json).context("invalid JSON")?;
    let chat = db.chat(chat_id)?;
    db.conn.execute_batch("BEGIN IMMEDIATE")?;
    match run(db, &chat, ops) {
        Ok(done) => {
            db.conn.execute_batch("COMMIT")?;
            Ok(done)
        }
        Err(e) => {
            db.conn.execute_batch("ROLLBACK")?;
            Err(e)
        }
    }
}

fn run(db: &Db, chat: &Chat, ops: Ops) -> Result<Applied> {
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
        let mut original = chat.source_text.clone();
        for c in l.corrections.iter().filter(|c| !c.wrong.is_empty()) {
            original = original.replacen(&c.wrong, &c.right, 1);
        }
        let id = db.insert_lesson(&l.title, &original, &l.translation, &l.notes)?;
        for (i, q) in l.questions.iter().enumerate() {
            db.conn.execute(
                "INSERT INTO questions (lesson_id, no, question, model_answer, last_asked, note)
                 VALUES (?1,?2,?3,?4,?5,?6)",
                params![id, i as i64 + 1, q.question, q.model_answer, today, q.note],
            )?;
        }
        for v in &l.vocab {
            add_vocab(db, Some(id), v, &today)?;
        }
        db.conn.execute(
            "UPDATE chats SET lesson_id=?2, title=?3 WHERE id=?1",
            params![chat.row.id, id, format!("Lesson {id}: {}", l.title)],
        )?;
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
    for q in &ops.questions {
        let id = lesson_id.context("this chat has no lesson yet, so it has no questions")?;
        let (status, add) = match q.result {
            Outcome::Correct => ("ok", 0),
            Outcome::Wrong => ("retype_needed", 1),
        };
        let n = db.conn.execute(
            "UPDATE questions SET status=?3, times_wrong=times_wrong+?4, last_asked=?5,
                note=CASE WHEN ?6='' THEN note ELSE ?6 END
             WHERE lesson_id=?1 AND no=?2",
            params![id, q.no, status, add, today, q.note],
        )?;
        if n == 0 {
            bail!("lesson {id} has no question {}", q.no);
        }
        if add == 0 { right += 1 } else { wrong += 1 }
    }
    if right + wrong > 0 {
        out.summary.push(match (right, wrong) {
            (_, 0) => format!("Questions: {right} correct"),
            (0, _) => format!("Questions: {wrong} to retype"),
            _ => format!("Questions: {right} correct, {wrong} to retype"),
        });
    }

    let (mut right, mut wrong) = (0, 0);
    for v in &ops.vocab {
        let outcome = v.result.unwrap_or(Outcome::Wrong);
        let (status, add) = match outcome {
            Outcome::Correct => ("ok", 0),
            Outcome::Wrong => ("weak", 1),
        };
        // Prefer the word from the current lesson, then the newest one elsewhere.
        let found: Option<i64> = db
            .conn
            .query_row(
                "SELECT id FROM vocab WHERE lower(word)=lower(?1)
                 ORDER BY (lesson_id IS ?2) DESC, id DESC LIMIT 1",
                params![v.word.trim(), lesson_id],
                |r| r.get(0),
            )
            .optional()?;
        match found {
            Some(id) => {
                db.conn.execute(
                    "UPDATE vocab SET status=?2, times_wrong=times_wrong+?3, last_asked=?4,
                        note=CASE WHEN ?5='' THEN note ELSE ?5 END
                     WHERE id=?1",
                    params![id, status, add, today, v.note],
                )?;
            }
            None => {
                let v = VocabResult {
                    word: v.word.clone(),
                    meaning: v.meaning.clone(),
                    result: Some(outcome),
                    note: v.note.clone(),
                };
                add_vocab(db, lesson_id, &v, &today)?;
            }
        }
        if add == 0 { right += 1 } else { wrong += 1 }
    }
    if right > 0 {
        out.summary.push(format!("Words: {right} remembered"));
    }
    if wrong > 0 {
        out.summary.push(format!("Words: {wrong} to ask again"));
    }

    let mut added = vec![];
    for w in &ops.weak_add {
        if !["grammar", "vocab", "answer"].contains(&w.kind.as_str()) {
            bail!("`weak_add.kind` must be grammar, vocab or answer");
        }
        let lesson = if w.all_lessons { None } else { lesson_id };
        db.conn.execute(
            "INSERT INTO weak_items (kind, lesson_id, item, correct_form, date_added)
             VALUES (?1,?2,?3,?4,?5)",
            params![w.kind, lesson, w.item, w.correct_form, today],
        )?;
        added.push(format!("W{} = {}", db.conn.last_insert_rowid(), w.item));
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
        update_weak(db, *id, "status='open', times_wrong=times_wrong+1")?;
    }
    for id in &ops.weak_resolved {
        update_weak(db, *id, "status='resolved'")?;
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
            Some(n) => db.mark_review(id, n, &r.status)?,
            None => format!("Lesson {id}: extra practice, schedule unchanged"),
        });
        if !r.notes.is_empty() {
            db.conn.execute(
                "UPDATE lessons SET notes=?2 WHERE id=?1",
                params![id, r.notes],
            )?;
        }
    }
    Ok(out)
}

fn add_vocab(db: &Db, lesson_id: Option<i64>, v: &VocabResult, today: &str) -> Result<()> {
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
    db.conn.execute(
        "INSERT INTO vocab (word, meaning, lesson_id, status, times_wrong, last_asked, note)
         VALUES (?1,?2,?3,?4,?5,?6,?7)",
        params![
            v.word.trim(),
            v.meaning.trim(),
            lesson_id,
            status,
            wrong,
            asked,
            v.note
        ],
    )?;
    Ok(())
}

fn update_weak(db: &Db, id: i64, set: &str) -> Result<()> {
    let n = db
        .conn
        .execute(&format!("UPDATE weak_items SET {set} WHERE id=?1"), [id])?;
    if n == 0 {
        bail!("there is no weak point W{id}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const LESSON: &str = r#"{"lesson":{"title":"Cats","corrections":[{"wrong":"Cat are","right":"Cats are"}],
        "translation":"Mèo.","questions":[{"question":"Q?","model_answer":"A."}],
        "vocab":[{"word":"cat","meaning":"mèo"},{"word":"care","meaning":"chăm","result":"wrong"}]}}"#;

    fn lesson_chat() -> (Db, i64) {
        let db = Db::memory();
        let id = db
            .create_chat(ChatKind::Lesson, None, "New lesson", "Cat are nice.", "s")
            .unwrap()
            .row
            .id;
        (db, id)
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
    fn saves_lesson_then_grades_it() {
        let (mut db, chat) = lesson_chat();
        apply(&mut db, chat, LESSON).unwrap();
        let l = db.lesson(1).unwrap();
        assert_eq!(l.original, "Cats are nice.");
        assert_eq!(l.row.reviews.len(), 3);
        assert!(l.row.due.is_none());
        assert_eq!(
            (l.vocab[0].status.as_str(), l.vocab[1].status.as_str()),
            ("new", "weak")
        );
        assert!(
            apply(&mut db, chat, LESSON).is_err(),
            "the lesson must not be saved twice"
        );

        let graded = r#"{"questions":[{"no":1,"result":"wrong","note":"missing -s"}],
            "vocab":[{"word":"Cat","result":"correct"}],
            "weak_add":[{"kind":"grammar","item":"-s","correct_form":"cats","all_lessons":true}]}"#;
        let done = apply(&mut db, chat, graded).unwrap();
        assert!(done.note_for_claude.contains("W1"));
        let l = db.lesson(1).unwrap();
        assert_eq!(l.questions[0].status, "retype_needed");
        assert_eq!(l.questions[0].times_wrong, 1);
        assert_eq!(l.vocab[0].status, "ok");
    }

    #[test]
    fn bad_block_changes_nothing() {
        let (mut db, chat) = lesson_chat();
        apply(&mut db, chat, LESSON).unwrap();
        let bad = r#"{"questions":[{"no":1,"result":"wrong"},{"no":9,"result":"wrong"}]}"#;
        assert!(apply(&mut db, chat, bad).is_err());
        assert_eq!(db.lesson(1).unwrap().questions[0].times_wrong, 0);
    }

    #[test]
    fn review_marks_only_its_own_round() {
        let (mut db, chat) = lesson_chat();
        apply(&mut db, chat, LESSON).unwrap();
        db.conn
            .execute("UPDATE reviews SET due='2020-01-01' WHERE n<3", [])
            .unwrap();
        let c = db
            .create_chat(ChatKind::Review, Some(1), "Review", "", "s2")
            .unwrap();
        assert_eq!(c.review_n, Some(1));
        for _ in 0..2 {
            apply(&mut db, c.row.id, r#"{"review":{"status":"done"}}"#).unwrap();
        }
        let row = db.lesson_row(1).unwrap();
        assert_eq!(row.reviews[0].status, "done");
        assert_eq!(row.due.unwrap().n, 2);
    }
}
