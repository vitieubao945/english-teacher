# English Teacher

A chat app for learning English that runs on this machine: it checks translations, runs reviews
after 1, 3 and 7 days, and answers questions. Written in Rust. Replies come from the local Claude
Code (using the account that is logged in). The learning data is one SQLite file on this machine,
or a Turso database when you study on more than one machine.

A review asks again only what went wrong last time, also when it was then retyped correctly. When
nothing went wrong, it asks a few questions and words of the lesson picked at random.

The teacher, the UI and the code are in English. The teacher is written for a Vietnamese learner at
level A2 who prepares for IELTS, and switches to Vietnamese only when the learner asks for it. For
another language or level, edit `prompts/teacher.md`.

## Set up

You need [Claude Code](https://claude.com/claude-code) (logged in), [rustup](https://rustup.rs),
Node.js and [Trunk](https://trunkrs.dev). In the project folder:

```sh
cargo build --release                                                           # server
(cd crates/web && npm ci && trunk build --release --cargo-profile wasm-release) # web UI → dist/
cp -n .env.example .env                                                         # optional settings
```

Build again after changing the code.

## Run

```sh
./target/release/english-teacher
```

Open http://localhost:4321. Stop with Ctrl+C.

## Study on two machines (Turso)

The app runs on each machine, and both use one Turso database. Claude Code must be logged in on
both. A chat can continue on the other machine: Claude gets the stored history again.

Once, on the machine that has the data:

```sh
brew install tursodatabase/tap/turso
turso auth signup                                        # or: turso auth login
turso group create english --location aws-ap-northeast-1 # Tokyo
turso db create english-teacher --group english          # without --tursodb
turso db show english-teacher --url                      # → TURSO_DATABASE_URL in .env
turso db tokens create english-teacher                   # → TURSO_AUTH_TOKEN in .env
./target/release/english-teacher upload                  # copies data/english.db to Turso
```

`upload` refuses to run when the Turso database already has data. `data/english.db` stays as it
was, and is not used any more while the two values are set.

On the other machine: clone the repository, build (see Set up), copy the same `.env`, start. Do not
run `upload` there.

- The sidebar shows where the data is: "Data shared through Turso" or "Data on this machine".
- The app needs the network. Data from the other machine appears when you open a page or come back
  to the tab.
- A free database is archived after 10 days without use. Wake it up with
  `turso group unarchive english`.

## Change things

| To change | Edit |
|---|---|
| Teaching style, language, level, review steps | `prompts/teacher.md` (no rebuild; applies to new chats, and to old chats after a server restart) |
| Model, thinking effort, port | `.env` (template: `.env.example`), then restart the server |
| Review days | `REVIEW_DAYS` in `crates/server/src/db.rs` |
| How many questions and words a review picks at random | `RANDOM_QUESTIONS`, `RANDOM_WORDS` in `crates/server/src/db.rs` |

A higher `CLAUDE_EFFORT` means a longer wait before the first words appear.

## Data

| Path | Contents |
|---|---|
| `data/english.db` | Lessons, questions, vocabulary, weak points, review schedule, chats (not used with Turso) |
| `data/backups/` | One backup per day (of Turso too), made when the server starts, last 14 kept |

`data/` and `.env` are never committed. To restore: stop the server, delete `english.db-wal` and
`english.db-shm`, then copy a file from `backups/` over `english.db`. With Turso: create a new
database, put its URL and token in `.env`, then run `english-teacher upload data/backups/<file>`.

## Why it is fast

- Each chat keeps one Claude Code process running, with tools, MCP and plugins off. One more
  process is always waiting for the next chat.
- The server reads the lesson from the database and sends it with the first message, so Claude never has
  to look anything up.
- Claude writes the part for the learner first, then a hidden `<save>` block. The server cuts the
  block out and stores it (`crates/server/src/save.rs`, format in `save_protocol.md`).
  If the block is wrong, nothing is saved and Claude is asked once to send it again.
- With Turso, each page and each message needs one trip to the cloud (about 0.1 s to Tokyo):
  statements that belong together are sent together (`crates/server/src/db.rs`).

## Layout

| Path | Contents |
|---|---|
| `crates/core` | Types shared through the API |
| `crates/server` | axum; `sql.rs` (SQLite file or Turso HTTP API), `db.rs` (data), `claude.rs` (Claude process), `chat.rs` (turns), `save.rs` (saving results) |
| `crates/web` | Leptos + Rust/UI |

The server listens on 127.0.0.1 only and rejects requests from other websites. It has no login, so do
not put it on a public address.

The components in `crates/web/src/components/ui` come from [Rust/UI](https://github.com/rust-ui/ui)
(MIT, see the `LICENSE` file there).
