mod chat;
mod claude;
mod db;
mod import;
mod save;

use std::collections::HashMap;
use std::convert::Infallible;
use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use axum::extract::{Path, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use english_core::*;
use futures_util::{Stream, StreamExt};
use tokio_stream::wrappers::WatchStream;
use tower_http::services::ServeDir;

use crate::chat::App;
use crate::db::Db;

/// An error for the web UI: always one readable sentence.
struct ApiError(anyhow::Error);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (StatusCode::BAD_REQUEST, format!("{:#}", self.0)).into_response()
    }
}

impl<E: Into<anyhow::Error>> From<E> for ApiError {
    fn from(e: E) -> Self {
        Self(e.into())
    }
}

type Api<T> = Result<Json<T>, ApiError>;
type AppState = State<Arc<App>>;

/// Settings from `.env`, then the environment, then the default.
struct Settings(HashMap<String, String>);

impl Settings {
    fn load(file: &FsPath) -> Result<Self> {
        if !file.exists() {
            return Ok(Self(HashMap::new()));
        }
        let vars = dotenvy::from_path_iter(file)?
            .collect::<Result<_, _>>()
            .with_context(|| format!("read {}", file.display()))?;
        Ok(Self(vars))
    }

    /// Only from `.env`: Claude Code sets a variable with the same name (CLAUDE_EFFORT) for its children.
    fn file(&self, key: &str, default: &str) -> String {
        match self.0.get(key).map(|v| v.trim()) {
            None | Some("") => default.to_string(),
            Some(v) => v.to_string(),
        }
    }

    fn get(&self, key: &str, default: &str) -> String {
        self.file(key, &std::env::var(key).unwrap_or_else(|_| default.into()))
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    // The app always uses this project folder, wherever it is started from.
    let root = FsPath::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .context("project folder")?;
    let env = Settings::load(&root.join(".env"))?;
    let data = PathBuf::from(env.get("DATA_DIR", &root.join("data").to_string_lossy()));
    let cwd = data.join("claude");
    std::fs::create_dir_all(&cwd)?;
    let mut db = Db::open(&data.join("english.db"))?;

    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        [] => {}
        ["import", file] => {
            println!("{}", import::run(&mut db, &PathBuf::from(file))?);
            return Ok(());
        }
        _ => bail!("usage: english-teacher [import <file.json>]"),
    }

    db.backup(&data.join("backups"))?;
    let app = App::new(
        db,
        claude::Config {
            bin: env.get("CLAUDE_BIN", "claude"),
            model: env.file("CLAUDE_MODEL", "sonnet"),
            effort: env.file("CLAUDE_EFFORT", "low"),
            cwd,
            teacher: root.join("prompts/teacher.md"),
        },
    );
    app.fill_spare();

    let port: u16 = env.get("PORT", "4321").parse().context("PORT")?;
    let router = Router::new()
        .route("/api/overview", get(overview))
        .route("/api/vocab", get(vocab))
        .route("/api/lessons/{id}", get(lesson).delete(delete_lesson))
        .route("/api/chats", post(new_chat))
        .route("/api/chats/{id}", get(chat_detail).delete(delete_chat))
        .route("/api/chats/{id}/live", get(live))
        .route("/api/chats/{id}/messages", post(send))
        .route("/api/chats/{id}/retry", post(retry))
        .route("/api/chats/{id}/review-done", post(review_done))
        .fallback_service(ServeDir::new(root.join("dist")))
        .layer(middleware::from_fn(move |req, next| {
            local_only(port, req, next)
        }))
        .with_state(app);
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .with_context(|| format!("port {port} is busy (change PORT in .env)"))?;
    println!("English Teacher: http://localhost:{port}");
    axum::serve(listener, router).await?;
    Ok(())
}

fn is_local(port: u16, headers: &HeaderMap) -> bool {
    let known = |host: &str| {
        host.strip_suffix(&format!(":{port}"))
            .is_some_and(|h| h == "localhost" || h == "127.0.0.1")
    };
    let get = |name| headers.get(name).map(|v| v.to_str().unwrap_or_default());
    get(header::HOST).is_some_and(known)
        && get(header::ORIGIN).is_none_or(|o| o.strip_prefix("http://").is_some_and(known))
}

/// Stops other websites in the browser from calling this server.
async fn local_only(port: u16, req: Request, next: Next) -> Response {
    if is_local(port, req.headers()) {
        next.run(req).await
    } else {
        StatusCode::FORBIDDEN.into_response()
    }
}

async fn overview(State(app): AppState) -> Api<Overview> {
    Ok(Json(app.with_db(|db| db.overview())?))
}

async fn vocab(State(app): AppState) -> Api<Vec<Vocab>> {
    Ok(Json(app.with_db(|db| db.vocab())?))
}

async fn lesson(State(app): AppState, Path(id): Path<i64>) -> Api<LessonDetail> {
    Ok(Json(app.with_db(|db| db.lesson(id))?))
}

async fn delete_lesson(State(app): AppState, Path(id): Path<i64>) -> Api<()> {
    Ok(Json(app.with_db(|db| db.delete_lesson(id))?))
}

async fn new_chat(State(app): AppState, Json(req): Json<NewChat>) -> Api<i64> {
    Ok(Json(app.start_chat(req)?))
}

async fn chat_detail(State(app): AppState, Path(id): Path<i64>) -> Api<ChatDetail> {
    let detail = app.with_db(|db| {
        let chat = db.chat(id)?;
        let (review_n, chat) = (chat.review_n, chat.row);
        Ok(ChatDetail {
            review_n,
            messages: db.messages(id)?,
            lesson: chat.lesson_id.map(|l| db.lesson_row(l)).transpose()?,
            chat,
        })
    })?;
    app.warm(id);
    Ok(Json(detail))
}

async fn delete_chat(State(app): AppState, Path(id): Path<i64>) -> Api<()> {
    Ok(Json(app.delete_chat(id)?))
}

async fn live(
    State(app): AppState,
    Path(id): Path<i64>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let stream = WatchStream::new(app.runtime(id).live.subscribe())
        .map(|l| Ok(Event::default().json_data(l).unwrap_or_default()));
    Sse::new(stream).keep_alive(KeepAlive::default())
}

async fn send(State(app): AppState, Path(id): Path<i64>, Json(req): Json<SendMessage>) -> Api<()> {
    Ok(Json(app.send(id, Some(&req.text))?))
}

async fn retry(State(app): AppState, Path(id): Path<i64>) -> Api<()> {
    Ok(Json(app.send(id, None)?))
}

/// The learner marks the review as done (when the teacher has not).
async fn review_done(State(app): AppState, Path(id): Path<i64>) -> Api<()> {
    app.with_db(|db| {
        let chat = db.chat(id)?;
        let (Some(lesson), Some(n)) = (chat.row.lesson_id, chat.review_n) else {
            bail!("this chat is not a scheduled review");
        };
        db.mark_review(lesson, n, "done")
    })?;
    Ok(Json(()))
}
