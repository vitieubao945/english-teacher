//! All learning data, in one local SQLite file.

use std::path::Path;

use anyhow::{Context, Result, bail};
use chrono::{Days, Local, NaiveDate};
use english_core::*;
use rusqlite::{Connection, OptionalExtension, Row, params};

/// Days after the lesson for each review round.
pub const REVIEW_DAYS: [u64; 3] = [1, 3, 7];

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS lessons (
    id INTEGER PRIMARY KEY,
    date_learned TEXT NOT NULL,
    title TEXT NOT NULL,
    original TEXT NOT NULL,
    translation TEXT NOT NULL,
    notes TEXT NOT NULL DEFAULT ''
);
CREATE TABLE IF NOT EXISTS reviews (
    lesson_id INTEGER NOT NULL REFERENCES lessons(id) ON DELETE CASCADE,
    n INTEGER NOT NULL,
    due TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'pending' CHECK (status IN ('pending','partial','done')),
    PRIMARY KEY (lesson_id, n)
);
CREATE TABLE IF NOT EXISTS questions (
    lesson_id INTEGER NOT NULL REFERENCES lessons(id) ON DELETE CASCADE,
    no INTEGER NOT NULL,
    question TEXT NOT NULL,
    model_answer TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'new' CHECK (status IN ('new','retype_needed','ok')),
    times_wrong INTEGER NOT NULL DEFAULT 0,
    last_asked TEXT NOT NULL DEFAULT '',
    note TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (lesson_id, no)
);
CREATE TABLE IF NOT EXISTS vocab (
    id INTEGER PRIMARY KEY,
    word TEXT NOT NULL,
    meaning TEXT NOT NULL,
    lesson_id INTEGER REFERENCES lessons(id) ON DELETE CASCADE,
    status TEXT NOT NULL DEFAULT 'new' CHECK (status IN ('new','weak','ok')),
    times_wrong INTEGER NOT NULL DEFAULT 0,
    last_asked TEXT NOT NULL DEFAULT '',
    note TEXT NOT NULL DEFAULT ''
);
CREATE TABLE IF NOT EXISTS weak_items (
    id INTEGER PRIMARY KEY,
    kind TEXT NOT NULL,
    lesson_id INTEGER REFERENCES lessons(id) ON DELETE CASCADE,
    item TEXT NOT NULL,
    correct_form TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'open' CHECK (status IN ('open','resolved')),
    date_added TEXT NOT NULL,
    times_wrong INTEGER NOT NULL DEFAULT 1
);
CREATE TABLE IF NOT EXISTS chats (
    id INTEGER PRIMARY KEY,
    kind TEXT NOT NULL,
    lesson_id INTEGER REFERENCES lessons(id) ON DELETE SET NULL,
    -- Review round this chat will mark (NULL = extra practice, schedule unchanged).
    review_n INTEGER,
    title TEXT NOT NULL,
    -- Original text of a new lesson, waiting to be saved as a lesson.
    source_text TEXT NOT NULL DEFAULT '',
    session_id TEXT NOT NULL,
    -- 1 once Claude Code has this session (use --resume).
    started INTEGER NOT NULL DEFAULT 0,
    -- Note from the app, sent along with the next message.
    pending_note TEXT NOT NULL DEFAULT '',
    updated_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS messages (
    id INTEGER PRIMARY KEY,
    chat_id INTEGER NOT NULL REFERENCES chats(id) ON DELETE CASCADE,
    role TEXT NOT NULL,
    text TEXT NOT NULL,
    saved TEXT NOT NULL DEFAULT '[]',
    save_error TEXT
);
CREATE INDEX IF NOT EXISTS messages_chat ON messages(chat_id);
CREATE INDEX IF NOT EXISTS vocab_lesson ON vocab(lesson_id);
CREATE INDEX IF NOT EXISTS weak_lesson ON weak_items(lesson_id);
";

pub fn today() -> NaiveDate {
    Local::now().date_naive()
}

fn now() -> String {
    Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

pub struct Chat {
    pub row: ChatRow,
    pub review_n: Option<i64>,
    pub source_text: String,
    pub session_id: String,
    pub started: bool,
    pub pending_note: String,
}

pub struct Db {
    pub conn: Connection,
}

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path).with_context(|| format!("open {}", path.display()))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        Self::init(conn)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.pragma_update(None, "foreign_keys", true)?;
        conn.execute_batch(SCHEMA)?;
        Ok(Self { conn })
    }

    #[cfg(test)]
    pub fn memory() -> Self {
        Self::init(Connection::open_in_memory().unwrap()).unwrap()
    }

    /// One backup a day, keeping the last 14.
    pub fn backup(&self, dir: &Path) -> Result<()> {
        std::fs::create_dir_all(dir)?;
        let file = dir.join(format!("english-{}.db", today()));
        if !file.exists() {
            self.conn
                .execute("VACUUM INTO ?1", [file.to_string_lossy()])?;
        }
        let mut files: Vec<_> = std::fs::read_dir(dir)?
            .filter_map(|e| Some(e.ok()?.path()))
            .filter(|p| {
                let name = p.file_name().unwrap_or_default().to_string_lossy();
                name.starts_with("english-") && name.ends_with(".db")
            })
            .collect();
        files.sort();
        for old in files.iter().rev().skip(14) {
            std::fs::remove_file(old)?;
        }
        Ok(())
    }

    // ----- Lessons -------------------------------------------------------

    fn reviews(&self, lesson_id: i64) -> Result<Vec<Review>> {
        let mut st = self
            .conn
            .prepare_cached("SELECT n, due, status FROM reviews WHERE lesson_id=?1 ORDER BY n")?;
        let rows = st.query_map([lesson_id], |r| {
            Ok(Review {
                n: r.get(0)?,
                due: r.get(1)?,
                status: r.get(2)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn lesson_rows(&self) -> Result<Vec<LessonRow>> {
        let mut st = self
            .conn
            .prepare_cached("SELECT id FROM lessons ORDER BY id DESC")?;
        let ids: Vec<i64> = st
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        ids.into_iter().map(|id| self.lesson_row(id)).collect()
    }

    pub fn lesson_row(&self, id: i64) -> Result<LessonRow> {
        let mut row = self
            .conn
            .query_row(
                "SELECT title, date_learned, notes,
                    (SELECT count(*) FROM questions WHERE lesson_id=?1 AND status='retype_needed')
                  + (SELECT count(*) FROM vocab WHERE lesson_id=?1 AND status='weak')
                  + (SELECT count(*) FROM weak_items WHERE lesson_id=?1 AND status='open')
                 FROM lessons WHERE id=?1",
                [id],
                |r| {
                    Ok(LessonRow {
                        id,
                        title: r.get(0)?,
                        date_learned: r.get(1)?,
                        notes: r.get(2)?,
                        weak: r.get(3)?,
                        reviews: vec![],
                        due: None,
                    })
                },
            )
            .optional()?
            .with_context(|| format!("there is no lesson {id}"))?;
        row.reviews = self.reviews(id)?;
        let today = today().to_string();
        row.due = row
            .reviews
            .iter()
            .find(|r| r.status != "done" && r.due <= today)
            .cloned();
        Ok(row)
    }

    pub fn lesson(&self, id: i64) -> Result<LessonDetail> {
        let row = self.lesson_row(id)?;
        let (original, translation) = self.conn.query_row(
            "SELECT original, translation FROM lessons WHERE id=?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let questions = self
            .conn
            .prepare_cached(
                "SELECT no, question, model_answer, status, times_wrong, last_asked, note
                 FROM questions WHERE lesson_id=?1 ORDER BY no",
            )?
            .query_map([id], |r| {
                Ok(Question {
                    no: r.get(0)?,
                    question: r.get(1)?,
                    model_answer: r.get(2)?,
                    status: r.get(3)?,
                    times_wrong: r.get(4)?,
                    last_asked: r.get(5)?,
                    note: r.get(6)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(LessonDetail {
            row,
            original,
            translation,
            questions,
            vocab: self.vocab_where("lesson_id=?1 ORDER BY id", [id])?,
            weak_items: self.weak_where("lesson_id=?1 ORDER BY id", [id])?,
        })
    }

    pub fn delete_lesson(&self, id: i64) -> Result<()> {
        self.conn.execute("DELETE FROM lessons WHERE id=?1", [id])?;
        Ok(())
    }

    /// Marks a review round. Returns a short description.
    pub fn mark_review(&self, lesson_id: i64, n: i64, status: &str) -> Result<String> {
        self.conn.execute(
            "UPDATE reviews SET status=?3 WHERE lesson_id=?1 AND n=?2",
            params![lesson_id, n, status],
        )?;
        Ok(match status {
            "done" => format!("Lesson {lesson_id}: round {n} done"),
            _ => format!("Lesson {lesson_id}: round {n} in progress, it will come back"),
        })
    }

    pub fn overview(&self) -> Result<Overview> {
        let lessons = self.lesson_rows()?;
        let mut due: Vec<(&str, i64)> = lessons
            .iter()
            .filter_map(|l| Some((l.due.as_ref()?.due.as_str(), l.id)))
            .collect();
        due.sort();
        let due = due.into_iter().map(|(_, id)| id).collect();
        let chats = self
            .conn
            .prepare_cached(
                "SELECT id, kind, lesson_id, title, updated_at FROM chats
                 ORDER BY updated_at DESC, id DESC LIMIT 100",
            )?
            .query_map([], chat_row)?
            .collect::<rusqlite::Result<_>>()?;
        Ok(Overview {
            today: today().to_string(),
            lessons,
            due,
            chats,
        })
    }

    // ----- Vocabulary and weak points --------------------------------------

    fn vocab_where(&self, cond: &str, p: impl rusqlite::Params) -> Result<Vec<Vocab>> {
        let sql = format!(
            "SELECT id, word, meaning, lesson_id, status, times_wrong, last_asked, note
             FROM vocab WHERE {cond}"
        );
        let mut st = self.conn.prepare_cached(&sql)?;
        let rows = st.query_map(p, |r| {
            Ok(Vocab {
                id: r.get(0)?,
                word: r.get(1)?,
                meaning: r.get(2)?,
                lesson_id: r.get(3)?,
                status: r.get(4)?,
                times_wrong: r.get(5)?,
                last_asked: r.get(6)?,
                note: r.get(7)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn vocab(&self) -> Result<Vec<Vocab>> {
        self.vocab_where("1 ORDER BY id DESC", [])
    }

    fn weak_where(&self, cond: &str, p: impl rusqlite::Params) -> Result<Vec<WeakItem>> {
        let sql = format!(
            "SELECT id, kind, lesson_id, item, correct_form, status, date_added, times_wrong
             FROM weak_items WHERE {cond}"
        );
        let mut st = self.conn.prepare_cached(&sql)?;
        let rows = st.query_map(p, |r| {
            Ok(WeakItem {
                id: r.get(0)?,
                kind: r.get(1)?,
                lesson_id: r.get(2)?,
                item: r.get(3)?,
                correct_form: r.get(4)?,
                status: r.get(5)?,
                date_added: r.get(6)?,
                times_wrong: r.get(7)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    // ----- Chats ---------------------------------------------------------

    pub fn create_chat(
        &self,
        kind: ChatKind,
        lesson_id: Option<i64>,
        title: &str,
        source_text: &str,
        session_id: &str,
    ) -> Result<Chat> {
        let review_n = match (kind, lesson_id) {
            (ChatKind::Review, Some(id)) => self.lesson_row(id)?.due.map(|r| r.n),
            (ChatKind::Review, None) => bail!("a review needs a lesson"),
            _ => None,
        };
        self.conn.execute(
            "INSERT INTO chats (kind, lesson_id, review_n, title, source_text, session_id, updated_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7)",
            params![kind.as_str(), lesson_id, review_n, title, source_text, session_id, now()],
        )?;
        self.chat(self.conn.last_insert_rowid())
    }

    pub fn chat(&self, id: i64) -> Result<Chat> {
        self.conn
            .query_row(
                "SELECT id, kind, lesson_id, title, updated_at,
                        review_n, source_text, session_id, started, pending_note
                 FROM chats WHERE id=?1",
                [id],
                |r| {
                    Ok(Chat {
                        row: chat_row(r)?,
                        review_n: r.get(5)?,
                        source_text: r.get(6)?,
                        session_id: r.get(7)?,
                        started: r.get(8)?,
                        pending_note: r.get(9)?,
                    })
                },
            )
            .optional()?
            .with_context(|| format!("there is no chat {id}"))
    }

    pub fn set_session(&self, chat_id: i64, session_id: &str, started: bool) -> Result<()> {
        self.conn.execute(
            "UPDATE chats SET session_id=?2, started=?3 WHERE id=?1",
            params![chat_id, session_id, started],
        )?;
        Ok(())
    }

    pub fn set_pending_note(&self, chat_id: i64, note: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE chats SET pending_note=?2 WHERE id=?1",
            params![chat_id, note],
        )?;
        Ok(())
    }

    pub fn delete_chat(&self, id: i64) -> Result<()> {
        self.conn.execute("DELETE FROM chats WHERE id=?1", [id])?;
        Ok(())
    }

    pub fn messages(&self, chat_id: i64) -> Result<Vec<Message>> {
        let mut st = self.conn.prepare_cached(
            "SELECT id, role, text, saved, save_error FROM messages WHERE chat_id=?1 ORDER BY id",
        )?;
        let rows = st.query_map([chat_id], |r| {
            Ok(Message {
                id: r.get(0)?,
                role: r.get(1)?,
                text: r.get(2)?,
                saved: serde_json::from_str(&r.get::<_, String>(3)?).unwrap_or_default(),
                save_error: r.get(4)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn add_message(
        &self,
        chat_id: i64,
        role: &str,
        text: &str,
        saved: &[String],
        save_error: Option<&str>,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT INTO messages (chat_id, role, text, saved, save_error) VALUES (?1,?2,?3,?4,?5)",
            params![
                chat_id,
                role,
                text,
                serde_json::to_string(saved)?,
                save_error
            ],
        )?;
        self.conn.execute(
            "UPDATE chats SET updated_at=?2 WHERE id=?1",
            params![chat_id, now()],
        )?;
        Ok(())
    }

    // ----- Data given to Claude -------------------------------------------

    /// Everything about one lesson, so Claude never has to look anything up.
    pub fn lesson_context(&self, id: i64) -> Result<String> {
        use std::fmt::Write;
        let l = self.lesson(id)?;
        let mut s = String::new();
        writeln!(s, "## Lesson {id}: {}", l.row.title)?;
        writeln!(
            s,
            "Learned on: {}. Notes: {}",
            l.row.date_learned, l.row.notes
        )?;
        writeln!(s, "\n### Text\n{}", l.original)?;
        writeln!(s, "\n### Reference translation\n{}", l.translation)?;
        writeln!(
            s,
            "\n### Questions (no | question | model answer | status | times wrong | note)"
        )?;
        for q in &l.questions {
            writeln!(
                s,
                "{} | {} | {} | {} | {} | {}",
                q.no, q.question, q.model_answer, q.status, q.times_wrong, q.note
            )?;
        }
        writeln!(
            s,
            "\n### Vocabulary (word | meaning | status | times wrong | last asked | note)"
        )?;
        for v in &l.vocab {
            let asked = if v.last_asked.is_empty() {
                "never"
            } else {
                &v.last_asked
            };
            writeln!(
                s,
                "{} | {} | {} | {} | {} | {}",
                v.word, v.meaning, v.status, v.times_wrong, asked, v.note
            )?;
        }
        let extra = self.vocab_where(
            "lesson_id IS NULL AND status='weak' ORDER BY last_asked, id LIMIT 5",
            [],
        )?;
        if !extra.is_empty() {
            writeln!(
                s,
                "\n### Words the learner asked about outside lessons (add them at the end of the vocabulary)"
            )?;
            for v in &extra {
                writeln!(s, "{} | {} | {}", v.word, v.meaning, v.note)?;
            }
        }
        writeln!(s, "\n### Open weak points of this lesson")?;
        write_weak(&mut s, l.weak_items.iter().filter(|w| w.status == "open"))?;
        writeln!(s, "\n### General mistakes that keep coming back")?;
        write_weak(
            &mut s,
            self.weak_where("lesson_id IS NULL AND status='open' ORDER BY id", [])?
                .iter(),
        )?;
        Ok(s)
    }

    /// Short overview: past lessons, weak words, weak points.
    pub fn learner_context(&self) -> Result<String> {
        use std::fmt::Write;
        let mut s = String::from("### Past lessons\n");
        for l in self.lesson_rows()? {
            writeln!(s, "{}. {} ({})", l.id, l.title, l.date_learned)?;
        }
        writeln!(s, "\n### Weak words (word | meaning | times wrong | note)")?;
        for v in self.vocab_where(
            "status='weak' ORDER BY times_wrong DESC, id DESC LIMIT 80",
            [],
        )? {
            writeln!(
                s,
                "{} | {} | {} | {}",
                v.word, v.meaning, v.times_wrong, v.note
            )?;
        }
        writeln!(s, "\n### Open weak points")?;
        write_weak(
            &mut s,
            self.weak_where(
                "status='open' ORDER BY times_wrong DESC, id DESC LIMIT 60",
                [],
            )?
            .iter(),
        )?;
        Ok(s)
    }

    /// Adds a lesson with its review schedule. Returns the lesson number.
    pub fn insert_lesson(
        &self,
        title: &str,
        original: &str,
        translation: &str,
        notes: &str,
    ) -> Result<i64> {
        let day = today();
        self.conn.execute(
            "INSERT INTO lessons (date_learned, title, original, translation, notes)
             VALUES (?1,?2,?3,?4,?5)",
            params![day.to_string(), title, original, translation, notes],
        )?;
        let id = self.conn.last_insert_rowid();
        for (i, days) in REVIEW_DAYS.iter().enumerate() {
            let due = day
                .checked_add_days(Days::new(*days))
                .context("review date")?;
            self.conn.execute(
                "INSERT INTO reviews (lesson_id, n, due) VALUES (?1,?2,?3)",
                params![id, i as i64 + 1, due.to_string()],
            )?;
        }
        Ok(id)
    }
}

fn chat_row(r: &Row) -> rusqlite::Result<ChatRow> {
    Ok(ChatRow {
        id: r.get(0)?,
        kind: ChatKind::parse(&r.get::<_, String>(1)?),
        lesson_id: r.get(2)?,
        title: r.get(3)?,
        updated_at: r.get(4)?,
    })
}

fn write_weak<'a>(s: &mut String, items: impl Iterator<Item = &'a WeakItem>) -> Result<()> {
    use std::fmt::Write;
    let mut any = false;
    for w in items {
        any = true;
        let lesson = w
            .lesson_id
            .map_or("general".into(), |id| format!("lesson {id}"));
        writeln!(
            s,
            "W{} | {} | {} | {} | correct: {} | wrong {} times",
            w.id, w.kind, lesson, w.item, w.correct_form, w.times_wrong
        )?;
    }
    if !any {
        writeln!(s, "(none)")?;
    }
    Ok(())
}
