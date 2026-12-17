//! Runs the chats: keeps Claude processes, runs each turn, pushes live state.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use anyhow::{Context, Result, bail};
use english_core::{ChatKind, Live, NewChat, Phase};
use tokio::sync::{Mutex as AsyncMutex, watch};
use uuid::Uuid;

use crate::claude::{Config, Proc, Session};
use crate::db::{Chat, Db};
use crate::save;

/// How many Claude processes to keep for recently used chats.
const KEEP_WARM: usize = 3;

pub struct Runtime {
    pub live: watch::Sender<Live>,
    proc: AsyncMutex<Option<Proc>>,
    last_used: Mutex<Instant>,
}

/// A process started ahead of time for the next chat.
struct Spare {
    system_prompt: String,
    session_id: String,
    proc: Proc,
}

pub struct App {
    pub db: Mutex<Db>,
    pub cfg: Config,
    chats: Mutex<HashMap<i64, Arc<Runtime>>>,
    spare: Mutex<Option<Spare>>,
}

impl App {
    pub fn new(db: Db, cfg: Config) -> Arc<Self> {
        Arc::new(Self {
            db: Mutex::new(db),
            cfg,
            chats: Mutex::default(),
            spare: Mutex::default(),
        })
    }

    pub fn with_db<T>(&self, f: impl FnOnce(&mut Db) -> Result<T>) -> Result<T> {
        f(&mut self.db.lock().unwrap())
    }

    pub fn runtime(&self, chat_id: i64) -> Arc<Runtime> {
        self.chats
            .lock()
            .unwrap()
            .entry(chat_id)
            .or_insert_with(|| {
                Arc::new(Runtime {
                    live: watch::Sender::new(Live::default()),
                    proc: AsyncMutex::default(),
                    last_used: Mutex::new(Instant::now()),
                })
            })
            .clone()
    }

    pub fn fill_spare(&self) {
        let mut spare = self.spare.lock().unwrap();
        let made = self.cfg.system_prompt().and_then(|system_prompt| {
            if spare
                .as_ref()
                .is_some_and(|s| s.system_prompt == system_prompt)
            {
                return Ok(None);
            }
            let session_id = Uuid::new_v4().to_string();
            let proc = Proc::spawn(&self.cfg, &system_prompt, Session::New(&session_id))?;
            Ok(Some(Spare {
                system_prompt,
                session_id,
                proc,
            }))
        });
        match made {
            Ok(Some(s)) => *spare = Some(s),
            Ok(None) => {}
            Err(e) => eprintln!("Could not start Claude Code ahead of time: {e:#}"),
        }
    }

    /// Creates a chat and starts its first turn.
    pub fn start_chat(self: &Arc<Self>, req: NewChat) -> Result<i64> {
        let text = req.text.trim();
        if text.is_empty() && req.kind != ChatKind::Review {
            bail!("the message is empty");
        }
        // Replace the spare process if the teaching prompt has changed.
        self.fill_spare();
        let spare = self.spare.lock().unwrap().take();
        let session_id = spare
            .as_ref()
            .map_or_else(|| Uuid::new_v4().to_string(), |s| s.session_id.clone());

        let (id, shown) = self.with_db(|db| {
            let (title, source, shown) = match req.kind {
                ChatKind::Lesson => {
                    let translation = match req.translation.trim() {
                        "" => "(not translated)",
                        t => t,
                    };
                    (
                        format!("New lesson: {}", shorten(text)),
                        text,
                        format!("**Text**\n\n{text}\n\n**My translation**\n\n{translation}"),
                    )
                }
                ChatKind::Review => {
                    let l = db.lesson_row(req.lesson_id.context("no lesson chosen to review")?)?;
                    let title = match &l.due {
                        Some(r) => format!("Review lesson {}, round {}: {}", l.id, r.n, l.title),
                        None => format!("Extra review of lesson {}: {}", l.id, l.title),
                    };
                    (title.clone(), "", title)
                }
                ChatKind::Ask => (shorten(text), "", text.to_string()),
            };
            let chat = db.create_chat(req.kind, req.lesson_id, &title, source, &session_id)?;
            Ok((chat.row.id, shown))
        })?;
        if let Some(s) = spare {
            *self.runtime(id).proc.try_lock()? = Some(s.proc);
        }
        self.send(id, Some(&shown))?;
        let app = self.clone();
        tokio::spawn(async move { app.fill_spare() });
        Ok(id)
    }

    /// Sends a new message, or resends the last unanswered one (`text = None`).
    pub fn send(self: &Arc<Self>, chat_id: i64, text: Option<&str>) -> Result<()> {
        let rt = self.runtime(chat_id);
        let messages = self.with_db(|db| db.messages(chat_id))?;
        let text = match text.map(str::trim) {
            Some("") => bail!("the message is empty"),
            Some(t) => t.to_string(),
            None => match messages.last() {
                Some(m) if m.role == "user" => m.text.clone(),
                _ => bail!("there is no message to resend"),
            },
        };
        let is_new = !messages
            .last()
            .is_some_and(|m| m.role == "user" && m.text == text);

        let started = rt.live.send_if_modified(|l| {
            if l.phase != Phase::Idle {
                return false;
            }
            *l = Live {
                phase: Phase::Waiting,
                rev: l.rev + 1,
                ..Live::default()
            };
            true
        });
        if !started {
            bail!("still answering the previous message, please wait");
        }
        if is_new
            && let Err(e) = self.with_db(|db| db.add_message(chat_id, "user", &text, &[], None))
        {
            rt.live.send_modify(|l| l.phase = Phase::Idle);
            return Err(e);
        }
        rt.live.send_modify(|l| l.rev += 1);

        let app = self.clone();
        tokio::spawn(async move {
            let error = app.run_turn(chat_id, &rt, &text).await.err();
            if let Some(e) = &error {
                eprintln!("Chat {chat_id}: {e:#}");
            }
            rt.live.send_modify(|l| {
                *l = Live {
                    rev: l.rev + 1,
                    error: error.map(|e| format!("{e:#}")),
                    ..Live::default()
                }
            });
        });
        Ok(())
    }

    async fn run_turn(&self, chat_id: i64, rt: &Runtime, text: &str) -> Result<()> {
        let mut slot = rt.proc.lock().await;
        *rt.last_used.lock().unwrap() = Instant::now();
        self.drop_idle(chat_id);

        let full = match self.ask(chat_id, rt, &mut slot, text).await {
            Ok(t) => t,
            Err(e) => {
                // The process may be in the middle of something: drop it, the next turn opens a new one.
                *slot = None;
                return Err(e);
            }
        };

        let (shown, _) = save::visible(&full);
        let mut block = save::block(&full).map(str::to_string);
        let chat = self.with_db(|db| {
            db.set_pending_note(chat_id, "")?;
            db.chat(chat_id)
        })?;
        rt.live.send_modify(|l| l.phase = Phase::Saving);

        // A new lesson without a save block: remind Claude once.
        let first_lesson_turn = chat.row.kind == ChatKind::Lesson
            && chat.row.lesson_id.is_none()
            && self.with_db(|db| db.messages(chat_id))?.len() == 1;
        if block.is_none() && first_lesson_turn {
            block = self
                .fix_block(
                    &mut slot,
                    "your last reply has no <save> block with `lesson`",
                )
                .await;
        }

        let (mut saved, mut save_error) = (vec![], None);
        if let Some(json) = block {
            let mut result = self.with_db(|db| save::apply(db, chat_id, &json));
            if let Err(e) = &result {
                eprintln!("Chat {chat_id}: bad save block ({e:#}), asking Claude to fix it");
                let why = format!("the data could not be saved ({e:#})");
                if let Some(json) = self.fix_block(&mut slot, &why).await {
                    result = self.with_db(|db| save::apply(db, chat_id, &json));
                }
            }
            match result {
                Ok(done) => {
                    saved = done.summary;
                    self.with_db(|db| db.set_pending_note(chat_id, &done.note_for_claude))?;
                }
                Err(e) => save_error = Some(format!("{e:#}")),
            }
        }
        self.with_db(|db| {
            db.add_message(chat_id, "assistant", shown, &saved, save_error.as_deref())
        })
    }

    /// Asks Claude to resend only the save block. The learner never sees this.
    async fn fix_block(&self, slot: &mut Option<Proc>, why: &str) -> Option<String> {
        let prompt = format!(
            "[App: {why}. Resend only the complete <save> block in the correct format, with no other text.]"
        );
        match slot.as_mut()?.turn(&prompt, |_| {}).await {
            Ok(t) => save::block(&t).map(str::to_string),
            Err(_) => {
                *slot = None;
                None
            }
        }
    }

    /// One turn. If the old session cannot be resumed, start a new one from the stored history.
    async fn ask(
        &self,
        chat_id: i64,
        rt: &Runtime,
        slot: &mut Option<Proc>,
        text: &str,
    ) -> Result<String> {
        let got_text = AtomicBool::new(false);
        let mut on_text = |t: &str| {
            got_text.store(true, Relaxed);
            let (shown, saving) = save::visible(t);
            rt.live.send_if_modified(|l| {
                let phase = if saving {
                    Phase::Saving
                } else {
                    Phase::Writing
                };
                if l.phase == phase && l.text == shown {
                    return false;
                }
                l.phase = phase;
                l.text = shown.to_string();
                true
            });
        };

        let chat = self.with_db(|db| db.chat(chat_id))?;
        if slot.is_none() {
            *slot = Some(self.open(&chat)?);
        }
        let prompt = self.prompt(&chat, text)?;
        let first = slot.as_mut().unwrap().turn(&prompt, &mut on_text).await;
        let e = match first {
            Ok(t) => {
                if !chat.started {
                    self.with_db(|db| db.set_session(chat_id, &chat.session_id, true))?;
                }
                return Ok(t);
            }
            Err(e) => e,
        };

        let msg = format!("{e:#}");
        let lost = msg.contains("No conversation found") || msg.contains("has stopped");
        // A session id that was partly used cannot be created again, so always pick a new one.
        if chat.started && (got_text.load(Relaxed) || !lost) {
            return Err(e);
        }
        let session_id = Uuid::new_v4().to_string();
        self.with_db(|db| db.set_session(chat_id, &session_id, false))?;
        if got_text.load(Relaxed) || !lost {
            return Err(e);
        }
        let chat = self.with_db(|db| db.chat(chat_id))?;
        *slot = Some(self.open(&chat)?);
        let prompt = self.prompt(&chat, text)?;
        let text = slot.as_mut().unwrap().turn(&prompt, &mut on_text).await?;
        self.with_db(|db| db.set_session(chat_id, &session_id, true))?;
        Ok(text)
    }

    fn open(&self, chat: &Chat) -> Result<Proc> {
        let session = if chat.started {
            Session::Resume(&chat.session_id)
        } else {
            Session::New(&chat.session_id)
        };
        Proc::spawn(&self.cfg, &self.cfg.system_prompt()?, session)
    }

    /// A new session gets the learning data from SQLite; a running one gets only the message.
    fn prompt(&self, chat: &Chat, text: &str) -> Result<String> {
        if chat.started {
            return Ok(match chat.pending_note.as_str() {
                "" => text.to_string(),
                note => format!("[App: {note}]\n\n{text}"),
            });
        }
        self.with_db(|db| {
            let mode = match chat.row.kind {
                ChatKind::Lesson => "New lesson",
                ChatKind::Review => "Review",
                ChatKind::Ask => "Q&A",
            };
            let mut p = format!("# Mode: {mode}\n\n# Learning data\n\n");
            p.push_str(&match chat.row.lesson_id {
                Some(id) => db.lesson_context(id)?,
                None => db.learner_context()?,
            });
            let mut history = db.messages(chat.row.id)?;
            history.pop(); // the message being sent
            if !history.is_empty() {
                p.push_str("\n# Chat so far (continue from here)\n");
                for m in history {
                    let who = if m.role == "user" {
                        "Learner"
                    } else {
                        "Teacher"
                    };
                    p.push_str(&format!("\n## {who}\n{}\n", m.text));
                }
            }
            p.push_str(&format!("\n# Message from the learner\n\n{text}"));
            Ok(p)
        })
    }

    /// Opens the process early when the learner returns to an old chat.
    pub fn warm(self: &Arc<Self>, chat_id: i64) {
        let rt = self.runtime(chat_id);
        let app = self.clone();
        tokio::spawn(async move {
            let Ok(mut slot) = rt.proc.try_lock() else {
                return;
            };
            if slot.is_some() {
                return;
            }
            *rt.last_used.lock().unwrap() = Instant::now();
            app.drop_idle(chat_id);
            let chat = app.with_db(|db| db.chat(chat_id));
            if let Ok(chat) = chat
                && chat.started
            {
                *slot = app.open(&chat).ok();
            }
        });
    }

    fn drop_idle(&self, keep: i64) {
        let chats = self.chats.lock().unwrap();
        let mut idle: Vec<_> = chats
            .iter()
            .filter(|(id, _)| **id != keep)
            .filter_map(|(_, rt)| {
                let slot = rt.proc.try_lock().ok().filter(|s| s.is_some())?;
                Some((*rt.last_used.lock().unwrap(), slot))
            })
            .collect();
        idle.sort_by_key(|(t, _)| std::cmp::Reverse(*t));
        for (_, mut slot) in idle.into_iter().skip(KEEP_WARM - 1) {
            *slot = None;
        }
    }

    pub fn delete_chat(&self, chat_id: i64) -> Result<()> {
        if self.runtime(chat_id).live.borrow().phase != Phase::Idle {
            bail!("this chat is still answering, delete it afterwards");
        }
        self.with_db(|db| db.delete_chat(chat_id))?;
        self.chats.lock().unwrap().remove(&chat_id);
        Ok(())
    }
}

fn shorten(s: &str) -> String {
    let line = s.lines().next().unwrap_or_default();
    let mut out: String = line.chars().take(60).collect();
    if line.chars().count() > 60 {
        out.push('…');
    }
    out
}
