# English Teacher

A chat app for learning English that runs on this machine: it checks translations, runs reviews
after 1, 3 and 7 days, and answers questions. Written in Rust. Replies come from the local Claude
Code (using the account that is logged in), and the learning data is one SQLite file.

The teacher, the UI and the code are in English. The teacher switches to Vietnamese only when the
learner asks for it.

## Run

```sh
~/Projects/english-teacher/target/release/english-teacher
```

Open http://localhost:4321. Stop with Ctrl+C.

Rebuild after changing the code:

```sh
cargo build --release                                                         # server
cd crates/web && npm ci && trunk build --release --cargo-profile wasm-release # web UI → dist/
```

## Change things

| To change | Edit |
|---|---|
| Teaching style, language, level, review steps | `prompts/teacher.md` (no rebuild; applies to new chats, and to old chats after a server restart) |
| Model, thinking effort, port | `.env` (template: `.env.example`), then restart the server |
| Review days | `REVIEW_DAYS` in `crates/server/src/db.rs` |

A higher `CLAUDE_EFFORT` means a longer wait before the first words appear.

## Data

| Path | Contents |
|---|---|
| `data/english.db` | Lessons, questions, vocabulary, weak points, review schedule, chats |
| `data/backups/` | One backup per day, made when the server starts, last 14 kept |
| `data/sheet-import.json` | Data taken from the old Google Sheet on 2026-12-17 |

`data/` is not committed. To restore: stop the server, delete `english.db-wal` and
`english.db-shm`, then copy a file from `backups/` over `english.db`.

## Why it is fast

- Each chat keeps one Claude Code process running, with tools, MCP and plugins off. One more
  process is always waiting for the next chat.
- The server reads the lesson from SQLite and sends it with the first message, so Claude never has
  to look anything up.
- Claude writes the part for the learner first, then a hidden `<save>` block. The server cuts the
  block out and stores it in SQLite (`crates/server/src/save.rs`, format in `save_protocol.md`).
  If the block is wrong, nothing is saved and Claude is asked once to send it again.

## Layout

| Path | Contents |
|---|---|
| `crates/core` | Types shared through the API |
| `crates/server` | axum + SQLite; `claude.rs` (Claude process), `chat.rs` (turns), `save.rs` (saving results) |
| `crates/web` | Leptos + Rust/UI |

The server listens on 127.0.0.1 only and rejects requests from other websites.
