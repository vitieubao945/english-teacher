//! All learning data: one SQLite file on this machine, or a Turso database shared by several
//! machines. Each trip to Turso takes about 0.1 s, so related statements are sent together.

use std::ops::Deref;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use chrono::{Days, Local, NaiveDate};
use english_core::*;

use crate::sql::{Database, Row, Session, Turso, lit, num};

/// Days after the lesson for each review round.
pub const REVIEW_DAYS: [u64; 3] = [1, 3, 7];

/// What a review asks when nothing went wrong last time: this many questions and words of the
/// lesson, picked at random.
pub const RANDOM_QUESTIONS: usize = 3;
pub const RANDOM_WORDS: usize = 6;

/// Parents before children, so a copy never breaks a reference.
const TABLES: [&str; 7] = [
    "lessons",
    "reviews",
    "questions",
    "vocab",
    "weak_items",
    "chats",
    "messages",
];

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
    -- Chat where it was last wrong. Cleared only when a later chat gets it right at once, so the
    -- next review asks it again even after it was retyped correctly (0 = unknown chat).
    wrong_chat INTEGER,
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
    note TEXT NOT NULL DEFAULT '',
    -- Chat where it was last wrong (see questions).
    wrong_chat INTEGER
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

#[derive(Clone)]
pub struct Chat {
    pub row: ChatRow,
    pub review_n: Option<i64>,
    pub source_text: String,
    pub session_id: String,
    pub started: bool,
    pub pending_note: String,
}

pub struct Db {
    store: Store,
    cloud: bool,
}

/// Queries, inside or outside a transaction.
pub struct Store {
    database: Arc<Database>,
    session: Option<Session>,
}

/// A transaction. Always finish it: until then, nobody else can write.
pub struct Tx(Store);

impl Deref for Db {
    type Target = Store;
    fn deref(&self) -> &Store {
        &self.store
    }
}

impl Deref for Tx {
    type Target = Store;
    fn deref(&self) -> &Store {
        &self.0
    }
}

impl Tx {
    pub async fn commit(self) -> Result<()> {
        self.0.end("COMMIT").await
    }

    pub async fn rollback(self) -> Result<()> {
        self.0.end("ROLLBACK").await
    }
}

impl Db {
    pub async fn open_local(path: &Path) -> Result<Self> {
        let db = Self::new(Database::File(path.into()), false);
        db.batch("PRAGMA journal_mode=WAL").await?;
        db.create_tables().await?;
        Ok(db)
    }

    pub async fn open_cloud(url: &str, token: &str) -> Result<Self> {
        let db = Self::new(Database::Turso(Turso::new(url, token)?), true);
        db.create_tables().await.context(
            "cannot open the Turso database. Check the network, TURSO_DATABASE_URL and \
             TURSO_AUTH_TOKEN. A free database that was not used for 10 days is archived: \
             wake it up with `turso group unarchive <group>`",
        )?;
        Ok(db)
    }

    fn new(database: Database, cloud: bool) -> Self {
        let store = Store {
            database: Arc::new(database),
            session: None,
        };
        Self { store, cloud }
    }

    async fn create_tables(&self) -> Result<()> {
        let ready = self
            .batch(
                "SELECT 1 FROM sqlite_master WHERE type='table' AND name='messages';
                 SELECT 1 FROM pragma_table_info('vocab') WHERE name='wrong_chat'",
            )
            .await?;
        if ready[0].is_empty() {
            self.write(SCHEMA).await?;
        } else if ready[1].is_empty() {
            // Data from before `wrong_chat`: anything that was ever wrong is asked once more.
            self.write(
                "ALTER TABLE questions ADD COLUMN wrong_chat INTEGER;
                 ALTER TABLE vocab ADD COLUMN wrong_chat INTEGER;
                 UPDATE questions SET wrong_chat=0 WHERE times_wrong>0;
                 UPDATE vocab SET wrong_chat=0 WHERE times_wrong>0",
            )
            .await?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub async fn temp() -> Self {
        let file = std::env::temp_dir().join(format!("english-{}.db", uuid::Uuid::new_v4()));
        Self::open_local(&file).await.unwrap()
    }

    pub async fn begin(&self) -> Result<Tx> {
        Ok(Tx(Store {
            database: self.database.clone(),
            session: Some(self.database.begin().await?),
        }))
    }

    /// One backup a day, keeping the last 14.
    pub async fn backup(&self, dir: &Path) -> Result<()> {
        std::fs::create_dir_all(dir)?;
        let file = dir.join(format!("english-{}.db", today()));
        if !file.exists() {
            let part = dir.join(format!("unfinished-{}.tmp", std::process::id()));
            let remove_part = || {
                for suffix in ["", "-wal", "-shm"] {
                    let mut name = part.clone().into_os_string();
                    name.push(suffix);
                    let _ = std::fs::remove_file(name);
                }
            };
            remove_part();
            let result = async {
                let copy = Self::open_local(&part).await?;
                self.copy_to(&copy).await?;
                // Leaves one complete file, with nothing in a separate -wal file.
                copy.batch("PRAGMA journal_mode=DELETE").await?;
                drop(copy);
                std::fs::rename(&part, &file)?;
                anyhow::Ok(())
            }
            .await;
            if result.is_err() {
                // A failed copy leaves no half-made file behind.
                remove_part();
            }
            result?;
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

    /// Copies everything into an empty database. Returns the number of rows.
    pub async fn copy_to(&self, target: &Db) -> Result<usize> {
        let tables = self
            .batch(&TABLES.map(|t| format!("SELECT * FROM {t}")).join(";"))
            .await?;
        let used = target
            .batch(
                &TABLES
                    .map(|t| format!("SELECT 1 FROM {t} LIMIT 1"))
                    .join(";"),
            )
            .await?;
        if used.iter().any(|rows| !rows.is_empty()) {
            bail!("the target database already has data, refusing to overwrite it");
        }
        let mut sql = vec![];
        for (table, rows) in TABLES.into_iter().zip(&tables) {
            for rows in rows.chunks(100) {
                let values: Vec<String> = rows.iter().map(Row::literal).collect();
                sql.push(format!(
                    "INSERT INTO {table} ({}) VALUES {}",
                    rows[0].columns().join(","),
                    values.join(",")
                ));
            }
        }
        if !sql.is_empty() {
            target.write(&sql.join(";")).await?;
        }
        Ok(tables.iter().map(Vec::len).sum())
    }

    pub async fn overview(&self) -> Result<Overview> {
        let sql = format!(
            "{}; SELECT id, kind, lesson_id, title, updated_at FROM chats
             ORDER BY updated_at DESC, id DESC LIMIT 100",
            lessons_sql(None)
        );
        let r = self.batch(&sql).await?;
        let lessons = read_lessons(&r[0], &r[1])?;
        let mut due: Vec<(&str, i64)> = lessons
            .iter()
            .filter_map(|l| Some((l.due.as_ref()?.due.as_str(), l.id)))
            .collect();
        due.sort();
        let due = due.into_iter().map(|(_, id)| id).collect();
        Ok(Overview {
            today: today().to_string(),
            lessons,
            due,
            chats: read(&r[2], chat_row)?,
            cloud: self.cloud,
        })
    }
}

impl Store {
    // ----- Helpers -------------------------------------------------------

    /// Runs statements separated by `;` in one trip. Returns the rows of each statement.
    pub async fn batch(&self, sql: &str) -> Result<Vec<Vec<Row>>> {
        match &self.session {
            Some(session) => self.database.run_in(session, sql, false).await,
            None => self.database.run(sql).await,
        }
    }

    /// Like `batch`, but all or nothing.
    pub async fn write(&self, sql: &str) -> Result<Vec<Vec<Row>>> {
        if self.session.is_some() {
            return self.batch(sql).await;
        }
        // If a statement fails, the COMMIT is not reached and nothing changes.
        let mut results = self
            .batch(&format!("BEGIN IMMEDIATE; {sql}; COMMIT"))
            .await?;
        results.remove(0);
        Ok(results)
    }

    async fn end(self, how: &str) -> Result<()> {
        if let Some(session) = &self.session {
            self.database.run_in(session, how, true).await?;
        }
        Ok(())
    }

    // ----- Lessons -------------------------------------------------------

    pub async fn lesson_row(&self, id: i64) -> Result<LessonRow> {
        let r = self.batch(&lessons_sql(Some(id))).await?;
        one_lesson(id, &r)
    }

    pub async fn lesson(&self, id: i64) -> Result<LessonDetail> {
        read_lesson(id, &self.batch(&lesson_sql(id)).await?)
    }

    pub async fn delete_lesson(&self, id: i64) -> Result<()> {
        // Children are deleted by hand: foreign keys are not enforced everywhere.
        self.write(&format!(
            "DELETE FROM reviews WHERE lesson_id={id};
             DELETE FROM questions WHERE lesson_id={id};
             DELETE FROM vocab WHERE lesson_id={id};
             DELETE FROM weak_items WHERE lesson_id={id};
             UPDATE chats SET lesson_id=NULL WHERE lesson_id={id};
             DELETE FROM lessons WHERE id={id}"
        ))
        .await?;
        Ok(())
    }

    /// Marks a review round. Returns a short description.
    pub async fn mark_review(&self, lesson_id: i64, n: i64, status: &str) -> Result<String> {
        self.write(&format!(
            "UPDATE reviews SET status={} WHERE lesson_id={lesson_id} AND n={n}",
            lit(status)
        ))
        .await?;
        Ok(match status {
            "done" => format!("Lesson {lesson_id}: round {n} done"),
            _ => format!("Lesson {lesson_id}: round {n} in progress, it will come back"),
        })
    }

    /// Adds a lesson with its review schedule. Returns the lesson number.
    pub async fn insert_lesson(
        &self,
        title: &str,
        original: &str,
        translation: &str,
        notes: &str,
    ) -> Result<i64> {
        let day = today();
        let r = self
            .write(&format!(
                "INSERT INTO lessons (date_learned, title, original, translation, notes)
                 VALUES ('{day}',{},{},{},{}) RETURNING id",
                lit(title),
                lit(original),
                lit(translation),
                lit(notes)
            ))
            .await?;
        let id: i64 = r[0].first().context("the lesson was not added")?.get(0)?;
        let mut rounds = vec![];
        for (n, days) in (1..).zip(REVIEW_DAYS) {
            let due = day
                .checked_add_days(Days::new(days))
                .context("review date")?;
            rounds.push(format!("({id},{n},'{due}')"));
        }
        self.write(&format!(
            "INSERT INTO reviews (lesson_id, n, due) VALUES {}",
            rounds.join(",")
        ))
        .await?;
        Ok(id)
    }

    pub async fn vocab(&self) -> Result<Vec<Vocab>> {
        let r = self.batch(&vocab_sql("1 ORDER BY id DESC")).await?;
        read(&r[0], vocab_row)
    }

    // ----- Chats ---------------------------------------------------------

    /// Creates a chat together with its first message.
    #[allow(clippy::too_many_arguments)]
    pub async fn create_chat(
        &self,
        kind: ChatKind,
        lesson_id: Option<i64>,
        review_n: Option<i64>,
        title: &str,
        source_text: &str,
        session_id: &str,
        message: &str,
    ) -> Result<Chat> {
        let r = self
            .write(&format!(
                "INSERT INTO chats
                    (kind, lesson_id, review_n, title, source_text, session_id, updated_at)
                 VALUES ({},{},{},{},{},{},{}) RETURNING {CHAT};
                 INSERT INTO messages (chat_id, role, text)
                 VALUES (last_insert_rowid(),'user',{})",
                lit(kind.as_str()),
                num(lesson_id),
                num(review_n),
                lit(title),
                lit(source_text),
                lit(session_id),
                lit(&now()),
                lit(message)
            ))
            .await?;
        read_chat(r[0].first().context("the chat was not created")?)
    }

    pub async fn chat(&self, id: i64) -> Result<Chat> {
        let r = self
            .batch(&format!("SELECT {CHAT} FROM chats WHERE id={id}"))
            .await?;
        read_chat(r[0].first().with_context(|| no_chat(id))?)
    }

    /// A chat as the web UI shows it.
    pub async fn chat_detail(&self, id: i64) -> Result<(Chat, ChatDetail)> {
        let lesson = format!("(SELECT lesson_id FROM chats WHERE id={id})");
        let r = self
            .batch(&format!(
                "SELECT {CHAT} FROM chats WHERE id={id}; {}; {};
                 SELECT original FROM lessons WHERE id={lesson}",
                messages_sql(id),
                lessons_where(&format!("={lesson}"))
            ))
            .await?;
        let chat = read_chat(r[0].first().with_context(|| no_chat(id))?)?;
        let detail = ChatDetail {
            chat: chat.row.clone(),
            review_n: chat.review_n,
            messages: read(&r[1], message_row)?,
            lesson: read_lessons(&r[2], &r[3])?.pop(),
            text: r[4].first().map(|r| r.get(0)).transpose()?,
        };
        Ok((chat, detail))
    }

    /// Adds a message from the learner and returns its chat. Sending the last unanswered
    /// message again does not add it twice.
    pub async fn add_question(&self, id: i64, text: &str) -> Result<Chat> {
        let text = lit(text);
        let r = self
            .write(&format!(
                "INSERT INTO messages (chat_id, role, text)
                 SELECT id, 'user', {text} FROM chats WHERE id={id} AND NOT coalesce(
                    (SELECT role='user' AND text={text} FROM messages
                     WHERE chat_id={id} ORDER BY id DESC LIMIT 1), 0);
                 SELECT {CHAT} FROM chats WHERE id={id}"
            ))
            .await?;
        read_chat(r[1].first().with_context(|| no_chat(id))?)
    }

    /// Gives a chat a session that Claude Code does not know yet.
    pub async fn new_session(&self, chat_id: i64, session_id: &str) -> Result<()> {
        self.write(&format!(
            "UPDATE chats SET session_id={}, started=0 WHERE id={chat_id}",
            lit(session_id)
        ))
        .await?;
        Ok(())
    }

    /// Stores the reply: the session is usable now, and `note` goes to Claude next time.
    pub async fn add_reply(
        &self,
        chat_id: i64,
        session_id: &str,
        text: &str,
        saved: &[String],
        save_error: Option<&str>,
        note: &str,
    ) -> Result<()> {
        self.write(&format!(
            "INSERT INTO messages (chat_id, role, text, saved, save_error)
             VALUES ({chat_id},'assistant',{},{},{});
             UPDATE chats SET session_id={}, started=1, pending_note={}, updated_at={}
             WHERE id={chat_id}",
            lit(text),
            lit(&serde_json::to_string(saved)?),
            save_error.map_or("NULL".into(), lit),
            lit(session_id),
            lit(note),
            lit(&now())
        ))
        .await?;
        Ok(())
    }

    pub async fn messages(&self, chat_id: i64) -> Result<Vec<Message>> {
        read(&self.batch(&messages_sql(chat_id)).await?[0], message_row)
    }

    pub async fn delete_chat(&self, id: i64) -> Result<()> {
        self.write(&format!(
            "DELETE FROM messages WHERE chat_id={id}; DELETE FROM chats WHERE id={id}"
        ))
        .await?;
        Ok(())
    }

    // ----- Data given to Claude -------------------------------------------

    /// Everything about one lesson, so Claude never has to look anything up. For a review
    /// (`review_chat`), only the questions and words that this review asks: see `review_plan`.
    pub async fn lesson_context(&self, id: i64, review_chat: Option<i64>) -> Result<String> {
        use std::fmt::Write;
        let sql = format!(
            "{}; {}; {};
             SELECT no FROM questions WHERE lesson_id={id} AND {RECHECK_QUESTION};
             SELECT id FROM vocab WHERE lesson_id={id} AND {RECHECK_WORD}",
            lesson_sql(id),
            vocab_sql(&format!(
                "lesson_id IS NULL AND {RECHECK_WORD} ORDER BY last_asked, id LIMIT 5"
            )),
            weak_sql("lesson_id IS NULL AND status='open' ORDER BY id")
        );
        let r = self.batch(&sql).await?;
        let mut l = read_lesson(id, &r)?;
        let extra = read(&r[6], vocab_row)?;
        let general = read(&r[7], weak_row)?;
        let mut s = String::new();
        writeln!(s, "## Lesson {id}: {}", l.row.title)?;
        writeln!(
            s,
            "Learned on: {}. Notes: {}",
            l.row.date_learned, l.row.notes
        )?;
        writeln!(s, "\n### Text\n{}", l.original)?;
        writeln!(s, "\n### Reference translation\n{}", l.translation)?;

        let mut heading = "";
        if let Some(chat) = review_chat {
            let recheck_q: Vec<i64> = read(&r[8], |r| r.get(0))?;
            let recheck_v: Vec<i64> = read(&r[9], |r| r.get(0))?;
            let open_weak = l.weak_items.iter().any(|w| w.status == "open");
            heading = " to ask in this review";
            writeln!(s, "\n### This review")?;
            if recheck_q.is_empty() && recheck_v.is_empty() && !open_weak {
                writeln!(
                    s,
                    "Nothing went wrong last time, so the app picked these questions and words at random."
                )?;
                l.questions.sort_by_key(|q| shuffle_key(chat, q.no));
                l.questions.truncate(RANDOM_QUESTIONS);
                l.questions.sort_by_key(|q| q.no);
                // Words never asked first, so every word comes up in time.
                l.vocab
                    .sort_by_key(|v| (!v.last_asked.is_empty(), shuffle_key(chat, v.id)));
                l.vocab.truncate(RANDOM_WORDS);
            } else {
                writeln!(
                    s,
                    "Only what went wrong last time (also when it was then retyped correctly). \
                     Everything else was right, so do not ask it."
                )?;
                l.questions.retain(|q| recheck_q.contains(&q.no));
                l.vocab.retain(|v| recheck_v.contains(&v.id));
            }
        }

        writeln!(
            s,
            "\n### Questions{heading} (no | question | model answer | status | times wrong | note)"
        )?;
        for q in &l.questions {
            writeln!(
                s,
                "{} | {} | {} | {} | {} | {}",
                q.no, q.question, q.model_answer, q.status, q.times_wrong, q.note
            )?;
        }
        if l.questions.is_empty() {
            writeln!(s, "(none)")?;
        }
        writeln!(
            s,
            "\n### Vocabulary{heading} (word | meaning | status | times wrong | last asked | note)"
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
        if l.vocab.is_empty() {
            writeln!(s, "(none)")?;
        }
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
        write_weak(&mut s, general.iter())?;
        Ok(s)
    }

    /// Short overview: past lessons, weak words, weak points.
    pub async fn learner_context(&self) -> Result<String> {
        use std::fmt::Write;
        let sql = format!(
            "SELECT id, title, date_learned FROM lessons ORDER BY id DESC; {}; {}",
            vocab_sql("status='weak' ORDER BY times_wrong DESC, id DESC LIMIT 80"),
            weak_sql("status='open' ORDER BY times_wrong DESC, id DESC LIMIT 60")
        );
        let r = self.batch(&sql).await?;
        let mut s = String::from("### Past lessons\n");
        for l in &r[0] {
            let (id, title, date): (i64, String, String) = (l.get(0)?, l.get(1)?, l.get(2)?);
            writeln!(s, "{id}. {title} ({date})")?;
        }
        writeln!(s, "\n### Weak words (word | meaning | times wrong | note)")?;
        for v in read(&r[1], vocab_row)? {
            writeln!(
                s,
                "{} | {} | {} | {}",
                v.word, v.meaning, v.times_wrong, v.note
            )?;
        }
        writeln!(s, "\n### Open weak points")?;
        write_weak(&mut s, read(&r[2], weak_row)?.iter())?;
        Ok(s)
    }
}

// ----- Statements and their rows -------------------------------------------

/// A question or word the next review asks again: wrong, or right only after retyping it.
const RECHECK_QUESTION: &str = "(status<>'ok' OR wrong_chat IS NOT NULL)";
const RECHECK_WORD: &str = "(status='weak' OR wrong_chat IS NOT NULL)";

/// A random order that stays the same for one chat, so a chat that Claude has to start again
/// asks the same things.
fn shuffle_key(chat: i64, item: i64) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut h = DefaultHasher::new();
    (chat, item).hash(&mut h);
    h.finish()
}

const CHAT: &str = "id, kind, lesson_id, title, updated_at,
    review_n, source_text, session_id, started, pending_note";

/// Two statements: the lessons (newest first) and their reviews.
fn lessons_sql(id: Option<i64>) -> String {
    lessons_where(&id.map_or("IS NOT NULL".into(), |id| format!("={id}")))
}

fn lessons_where(id: &str) -> String {
    format!(
        "SELECT l.id, title, date_learned, notes,
            (SELECT count(*) FROM questions WHERE lesson_id=l.id
                AND (status='retype_needed' OR wrong_chat IS NOT NULL))
          + (SELECT count(*) FROM vocab WHERE lesson_id=l.id AND {RECHECK_WORD})
          + (SELECT count(*) FROM weak_items WHERE lesson_id=l.id AND status='open')
         FROM lessons l WHERE l.id {id} ORDER BY l.id DESC;
         SELECT lesson_id, n, due, status FROM reviews WHERE lesson_id {id} ORDER BY n"
    )
}

/// Six statements, read by `read_lesson`.
fn lesson_sql(id: i64) -> String {
    format!(
        "{}; SELECT original, translation FROM lessons WHERE id={id};
         SELECT no, question, model_answer, status, times_wrong, last_asked, note
         FROM questions WHERE lesson_id={id} ORDER BY no; {}; {}",
        lessons_sql(Some(id)),
        vocab_sql(&format!("lesson_id={id} ORDER BY id")),
        weak_sql(&format!("lesson_id={id} ORDER BY id"))
    )
}

fn vocab_sql(cond: &str) -> String {
    format!(
        "SELECT id, word, meaning, lesson_id, status, times_wrong, last_asked, note
         FROM vocab WHERE {cond}"
    )
}

fn weak_sql(cond: &str) -> String {
    format!(
        "SELECT id, kind, lesson_id, item, correct_form, status, date_added, times_wrong
         FROM weak_items WHERE {cond}"
    )
}

fn messages_sql(chat_id: i64) -> String {
    format!(
        "SELECT id, role, text, saved, save_error FROM messages WHERE chat_id={chat_id} ORDER BY id"
    )
}

fn no_chat(id: i64) -> String {
    format!("there is no chat {id}")
}

fn read<T>(rows: &[Row], f: impl Fn(&Row) -> Result<T>) -> Result<Vec<T>> {
    rows.iter().map(f).collect()
}

fn read_lessons(lessons: &[Row], reviews: &[Row]) -> Result<Vec<LessonRow>> {
    let mut lessons = read(lessons, |r| {
        Ok(LessonRow {
            id: r.get(0)?,
            title: r.get(1)?,
            date_learned: r.get(2)?,
            notes: r.get(3)?,
            weak: r.get(4)?,
            reviews: vec![],
            due: None,
        })
    })?;
    for r in reviews {
        let lesson_id: i64 = r.get(0)?;
        if let Some(l) = lessons.iter_mut().find(|l| l.id == lesson_id) {
            l.reviews.push(Review {
                n: r.get(1)?,
                due: r.get(2)?,
                status: r.get(3)?,
            });
        }
    }
    let today = today().to_string();
    for l in &mut lessons {
        l.due = l
            .reviews
            .iter()
            .find(|r| r.status != "done" && r.due <= today)
            .cloned();
    }
    Ok(lessons)
}

fn one_lesson(id: i64, r: &[Vec<Row>]) -> Result<LessonRow> {
    read_lessons(&r[0], &r[1])?
        .pop()
        .with_context(|| format!("there is no lesson {id}"))
}

fn read_lesson(id: i64, r: &[Vec<Row>]) -> Result<LessonDetail> {
    let row = one_lesson(id, r)?;
    let text = r[2].first().context("the lesson text")?;
    Ok(LessonDetail {
        row,
        original: text.get(0)?,
        translation: text.get(1)?,
        questions: read(&r[3], |r| {
            Ok(Question {
                no: r.get(0)?,
                question: r.get(1)?,
                model_answer: r.get(2)?,
                status: r.get(3)?,
                times_wrong: r.get(4)?,
                last_asked: r.get(5)?,
                note: r.get(6)?,
            })
        })?,
        vocab: read(&r[4], vocab_row)?,
        weak_items: read(&r[5], weak_row)?,
    })
}

fn vocab_row(r: &Row) -> Result<Vocab> {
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
}

fn weak_row(r: &Row) -> Result<WeakItem> {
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
}

fn message_row(r: &Row) -> Result<Message> {
    Ok(Message {
        id: r.get(0)?,
        role: r.get(1)?,
        text: r.get(2)?,
        saved: serde_json::from_str(&r.get::<String>(3)?).unwrap_or_default(),
        save_error: r.get(4)?,
    })
}

fn read_chat(r: &Row) -> Result<Chat> {
    Ok(Chat {
        row: chat_row(r)?,
        review_n: r.get(5)?,
        source_text: r.get(6)?,
        session_id: r.get(7)?,
        started: r.get::<i64>(8)? != 0,
        pending_note: r.get(9)?,
    })
}

fn chat_row(r: &Row) -> Result<ChatRow> {
    Ok(ChatRow {
        id: r.get(0)?,
        kind: ChatKind::parse(&r.get::<String>(1)?),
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
