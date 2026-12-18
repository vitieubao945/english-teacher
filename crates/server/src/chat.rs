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
use crate::save::{self, Turn};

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
    proc: Proc,
}

pub struct App {
    pub db: Db,
    pub cfg: Config,
    chats: Mutex<HashMap<i64, Arc<Runtime>>>,
    spare: Mutex<Option<Spare>>,
}

impl App {
    pub fn new(db: Db, cfg: Config) -> Arc<Self> {
        Arc::new(Self {
            db,
            cfg,
            chats: Mutex::default(),
            spare: Mutex::default(),
        })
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
    pub async fn start_chat(self: &Arc<Self>, req: NewChat) -> Result<i64> {
        let text = req.text.trim();
        if text.is_empty() && req.kind != ChatKind::Review {
            bail!("the message is empty");
        }
        // Replace the spare process if the teaching prompt has changed.
        self.fill_spare();
        let spare = self.spare.lock().unwrap().take();
        let session_id = spare
            .as_ref()
            .map_or_else(|| Uuid::new_v4().to_string(), |s| s.proc.session_id.clone());

        let mut review_n = None;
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
                let id = req.lesson_id.context("no lesson chosen to review")?;
                let l = self.db.lesson_row(id).await?;
                review_n = l.due.as_ref().map(|r| r.n);
                let title = match review_n {
                    Some(n) => format!("Review lesson {}, round {n}: {}", l.id, l.title),
                    None => format!("Extra review of lesson {}: {}", l.id, l.title),
                };
                (title.clone(), "", title)
            }
            ChatKind::Ask => (shorten(text), "", text.to_string()),
        };
        let chat = self
            .db
            .create_chat(
                req.kind,
                req.lesson_id,
                review_n,
                &title,
                source,
                &session_id,
                &shown,
            )
            .await?;
        let id = chat.row.id;
        if let Some(s) = spare {
            *self.runtime(id).proc.try_lock()? = Some(s.proc);
        }
        let rt = self.start_turn(id)?;
        self.spawn_turn(rt, chat, shown);
        let app = self.clone();
        tokio::spawn(async move { app.fill_spare() });
        Ok(id)
    }

    /// Sends a new message, or resends the last unanswered one (`text = None`).
    pub async fn send(self: &Arc<Self>, chat_id: i64, text: Option<&str>) -> Result<()> {
        let text = match text.map(str::trim) {
            Some("") => bail!("the message is empty"),
            Some(t) => t.to_string(),
            None => match self.db.messages(chat_id).await?.pop() {
                Some(m) if m.role == "user" => m.text,
                _ => bail!("there is no message to resend"),
            },
        };
        let rt = self.start_turn(chat_id)?;
        // In its own task: the turn must go on even if the browser goes away.
        let app = self.clone();
        tokio::spawn(async move {
            match app.db.add_question(chat_id, &text).await {
                Ok(chat) => {
                    app.spawn_turn(rt, chat, text);
                    Ok(())
                }
                Err(e) => {
                    rt.live.send_modify(|l| l.phase = Phase::Idle);
                    Err(e)
                }
            }
        })
        .await?
    }

    /// Reserves the chat for one turn.
    fn start_turn(&self, chat_id: i64) -> Result<Arc<Runtime>> {
        let rt = self.runtime(chat_id);
        let started = rt.live.send_if_modified(|l| {
            if l.phase != Phase::Idle {
                return false;
            }
            *l = Live {
                phase: Phase::Waiting,
                rev: l.rev,
                ..Live::default()
            };
            true
        });
        if !started {
            bail!("still answering the previous message, please wait");
        }
        Ok(rt)
    }

    /// Answers a message that is already stored.
    fn spawn_turn(self: &Arc<Self>, rt: Arc<Runtime>, chat: Chat, text: String) {
        rt.live.send_modify(|l| l.rev += 1);
        let app = self.clone();
        tokio::spawn(async move {
            let id = chat.row.id;
            let error = app.run_turn(chat, &rt, &text).await.err();
            if let Some(e) = &error {
                eprintln!("Chat {id}: {e:#}");
            }
            rt.live.send_modify(|l| {
                *l = Live {
                    rev: l.rev + 1,
                    error: error.map(|e| format!("{e:#}")),
                    ..Live::default()
                }
            });
        });
    }

    async fn run_turn(&self, chat: Chat, rt: &Runtime, text: &str) -> Result<()> {
        let chat_id = chat.row.id;
        let mut slot = rt.proc.lock().await;
        *rt.last_used.lock().unwrap() = Instant::now();
        self.drop_idle(chat_id);

        let full = match self.ask(&chat, rt, &mut slot, text).await {
            Ok(t) => t,
            Err(e) => {
                // The process may be in the middle of something: drop it, the next turn opens a new one.
                *slot = None;
                return Err(e);
            }
        };

        rt.live.send_modify(|l| l.phase = Phase::Saving);
        let session_id = slot.as_ref().context("no process")?.session_id.clone();
        let (shown, _) = save::visible(&full);
        let turn = Turn {
            chat_id,
            session_id: &session_id,
            shown,
        };
        let mut block = save::block(&full).map(str::to_string);

        // A new lesson without a save block: remind Claude once.
        if block.is_none()
            && chat.row.kind == ChatKind::Lesson
            && chat.row.lesson_id.is_none()
            && self.db.messages(chat_id).await?.len() == 1
        {
            let why = "your last reply has no <save> block with `lesson`";
            block = self.fix_block(&mut slot, why).await;
        }

        let Err(mut e) = save::store(&self.db, &turn, block.as_deref(), None).await else {
            return Ok(());
        };
        if save::is_block_error(&e) {
            eprintln!("Chat {chat_id}: bad save block ({e:#}), asking Claude to fix it");
            let why = format!("the data could not be saved ({e:#})");
            if let Some(json) = self.fix_block(&mut slot, &why).await {
                match save::store(&self.db, &turn, Some(&json), None).await {
                    Ok(()) => return Ok(()),
                    Err(again) => e = again,
                }
            }
        }
        if !save::is_block_error(&e) {
            return Err(e.context("the reply could not be saved"));
        }
        save::store(&self.db, &turn, None, Some(&format!("{e:#}"))).await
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
        chat: &Chat,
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

        if slot
            .as_ref()
            .is_none_or(|p| p.session_id != chat.session_id)
        {
            *slot = Some(self.open(chat)?);
        }
        let prompt = self.prompt(chat, text).await?;
        let first = slot.as_mut().unwrap().turn(&prompt, &mut on_text).await;
        let e = match first {
            Ok(t) => return Ok(t),
            Err(e) => e,
        };

        let msg = format!("{e:#}");
        let lost = msg.contains("No conversation found") || msg.contains("has stopped");
        // A session id that was partly used cannot be created again, so always pick a new one.
        if chat.started && (got_text.load(Relaxed) || !lost) {
            return Err(e);
        }
        let session_id = Uuid::new_v4().to_string();
        self.db.new_session(chat.row.id, &session_id).await?;
        if got_text.load(Relaxed) || !lost {
            return Err(e);
        }
        let chat = Chat {
            session_id,
            started: false,
            ..chat.clone()
        };
        *slot = Some(self.open(&chat)?);
        let prompt = self.prompt(&chat, text).await?;
        slot.as_mut().unwrap().turn(&prompt, &mut on_text).await
    }

    fn open(&self, chat: &Chat) -> Result<Proc> {
        let session = if chat.started {
            Session::Resume(&chat.session_id)
        } else {
            Session::New(&chat.session_id)
        };
        Proc::spawn(&self.cfg, &self.cfg.system_prompt()?, session)
    }

    /// A new session gets the learning data from the database; a running one gets only the message.
    async fn prompt(&self, chat: &Chat, text: &str) -> Result<String> {
        if chat.started {
            return Ok(match chat.pending_note.as_str() {
                "" => text.to_string(),
                note => format!("[App: {note}]\n\n{text}"),
            });
        }
        let mode = match chat.row.kind {
            ChatKind::Lesson => "New lesson",
            ChatKind::Review => "Review",
            ChatKind::Ask => "Q&A",
        };
        let mut p = format!("# Mode: {mode}\n\n# Learning data\n\n");
        p.push_str(&match chat.row.lesson_id {
            Some(id) => {
                let review = (chat.row.kind == ChatKind::Review).then_some(chat.row.id);
                self.db.lesson_context(id, review).await?
            }
            None => self.db.learner_context().await?,
        });
        let mut history = self.db.messages(chat.row.id).await?;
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
    }

    /// Opens the process early when the learner returns to an old chat.
    pub fn warm(self: &Arc<Self>, chat: &Chat) {
        let rt = self.runtime(chat.row.id);
        let Ok(mut slot) = rt.proc.try_lock() else {
            return;
        };
        let current = slot
            .as_ref()
            .is_some_and(|p| p.session_id == chat.session_id);
        if chat.started && !current {
            *rt.last_used.lock().unwrap() = Instant::now();
            self.drop_idle(chat.row.id);
            *slot = self.open(chat).ok();
        }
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

    pub async fn delete_chat(&self, chat_id: i64) -> Result<()> {
        if self.runtime(chat_id).live.borrow().phase != Phase::Idle {
            bail!("this chat is still answering, delete it afterwards");
        }
        self.db.delete_chat(chat_id).await?;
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
