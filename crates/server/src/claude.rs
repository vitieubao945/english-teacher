//! One long-running Claude Code process per chat (stream-json over stdin/stdout).
//! Tools, MCP, plugins and settings are all off, so it starts fast and only answers.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

/// Silence longer than this counts as a hang.
const SILENCE: Duration = Duration::from_secs(180);

#[derive(Clone)]
pub struct Config {
    pub bin: String,
    pub model: String,
    pub effort: String,
    /// Working directory for Claude Code (sessions are stored per directory).
    pub cwd: PathBuf,
    pub teacher: PathBuf,
}

impl Config {
    /// How to teach (user-editable) + how to save data (fixed by the code).
    pub fn system_prompt(&self) -> Result<String> {
        let teacher = std::fs::read_to_string(&self.teacher)
            .with_context(|| format!("read {}", self.teacher.display()))?;
        Ok(format!("{teacher}\n\n{}", include_str!("save_protocol.md")))
    }
}

pub enum Session<'a> {
    New(&'a str),
    Resume(&'a str),
}

pub struct Proc {
    /// Another machine may move the chat to a new session: then this process is out of date.
    pub session_id: String,
    _child: Child,
    stdin: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
}

impl Proc {
    pub fn spawn(cfg: &Config, system_prompt: &str, session: Session) -> Result<Self> {
        let mut cmd = Command::new(&cfg.bin);
        cmd.current_dir::<&Path>(&cfg.cwd)
            .args(["-p", "--verbose", "--include-partial-messages"])
            .args(["--input-format", "stream-json"])
            .args(["--output-format", "stream-json"])
            .args([
                "--tools",
                "",
                "--strict-mcp-config",
                "--setting-sources",
                "",
            ])
            .arg("--disable-slash-commands")
            .args(["--model", &cfg.model, "--effort", &cfg.effort])
            // Old chats pick up edits to the teaching prompt when they are resumed.
            .args(["--system-prompt-snapshot", "off"])
            .args(["--system-prompt", system_prompt]);
        let session_id = match session {
            Session::New(id) => {
                cmd.args(["--session-id", id]);
                id
            }
            Session::Resume(id) => {
                cmd.args(["--resume", id]);
                id
            }
        };
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("could not run the command `{}`", cfg.bin))?;
        let stdin = child.stdin.take().context("stdin")?;
        let stdout = child.stdout.take().context("stdout")?;
        Ok(Self {
            session_id: session_id.to_string(),
            _child: child,
            stdin,
            lines: BufReader::new(stdout).lines(),
        })
    }

    /// Sends one message and reads until the reply ends. `on_text` receives all text so far.
    pub async fn turn(&mut self, prompt: &str, mut on_text: impl FnMut(&str)) -> Result<String> {
        let msg = json!({"type": "user", "message": {"role": "user", "content": prompt}});
        self.stdin
            .write_all(format!("{msg}\n").as_bytes())
            .await
            .context("Claude Code has stopped")?;
        self.stdin.flush().await?;

        let mut text = String::new();
        loop {
            let line = tokio::time::timeout(SILENCE, self.lines.next_line())
                .await
                .context("Claude Code is not responding")??
                .context("Claude Code has stopped")?;
            let Ok(v) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            match v["type"].as_str() {
                Some("stream_event") => {
                    if let Some(t) = v["event"]["delta"]["text"].as_str() {
                        text.push_str(t);
                        on_text(&text);
                    }
                }
                Some("result") => {
                    if v["is_error"].as_bool() == Some(true) {
                        let detail = v["result"]
                            .as_str()
                            .map(str::to_string)
                            .unwrap_or_else(|| v["errors"].to_string());
                        bail!("Claude Code reported an error: {detail}");
                    }
                    if text.is_empty() {
                        text = v["result"].as_str().unwrap_or_default().to_string();
                    }
                    return Ok(text);
                }
                _ => {}
            }
        }
    }
}
