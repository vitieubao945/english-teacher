mod chat;
mod claude;
mod db;
mod save;
mod sql;

use std::collections::HashMap;
use std::convert::Infallible;
use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, anyhow, bail};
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

    let local = data.join("english.db");
    let url = env.get("TURSO_DATABASE_URL", "");
    let token = env.get("TURSO_AUTH_TOKEN", "");
    let db = match (url.is_empty(), token.is_empty()) {
        (true, true) => Db::open_local(&local).await?,
        (false, false) => Db::open_cloud(&url, &token).await?,
        _ => bail!("set both TURSO_DATABASE_URL and TURSO_AUTH_TOKEN in .env, or neither"),
    };

    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        [] => {}
        ["upload"] => return upload(&local, &db, &url).await,
        ["upload", file] => return upload(FsPath::new(file), &db, &url).await,
        _ => bail!("usage: english-teacher [upload [file.db]]"),
    }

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
    let backups = app.clone();
    tokio::spawn(async move {
        if let Err(e) = backups.db.backup(&data.join("backups")).await {
            eprintln!("Today's backup failed: {e:#}");
        }
    });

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

/// Fills a new Turso database from a file on this machine (the old local data or a backup).
async fn upload(file: &FsPath, db: &Db, url: &str) -> Result<()> {
    if url.is_empty() {
        bail!("set TURSO_DATABASE_URL and TURSO_AUTH_TOKEN in .env first");
    }
    if !file.exists() {
        bail!("there is no file {}", file.display());
    }
    let rows = Db::open_local(file).await?.copy_to(db).await?;
    println!("Uploaded {rows} rows from {} to {url}", file.display());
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
    Ok(Json(app.db.overview().await?))
}

async fn vocab(State(app): AppState) -> Api<Vec<Vocab>> {
    Ok(Json(app.db.vocab().await?))
}

async fn lesson(State(app): AppState, Path(id): Path<i64>) -> Api<LessonDetail> {
    Ok(Json(app.db.lesson(id).await?))
}

async fn delete_lesson(State(app): AppState, Path(id): Path<i64>) -> Api<()> {
    Ok(Json(app.db.delete_lesson(id).await?))
}

async fn new_chat(State(app): AppState, Json(req): Json<NewChat>) -> Api<i64> {
    Ok(Json(app.start_chat(req).await?))
}

async fn chat_detail(State(app): AppState, Path(id): Path<i64>) -> Api<ChatDetail> {
    let (chat, detail) = app.db.chat_detail(id).await?;
    app.warm(&chat);
    Ok(Json(detail))
}

async fn delete_chat(State(app): AppState, Path(id): Path<i64>) -> Api<()> {
    Ok(Json(app.delete_chat(id).await?))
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
    Ok(Json(app.send(id, Some(&req.text)).await?))
}

async fn retry(State(app): AppState, Path(id): Path<i64>) -> Api<()> {
    Ok(Json(app.send(id, None).await?))
}

/// The learner marks the review as done (when the teacher has not).
async fn review_done(State(app): AppState, Path(id): Path<i64>) -> Api<()> {
    let chat = app.db.chat(id).await?;
    let (Some(lesson), Some(n)) = (chat.row.lesson_id, chat.review_n) else {
        return Err(anyhow!("this chat is not a scheduled review").into());
    };
    app.db.mark_review(lesson, n, "done").await?;
    Ok(Json(()))
}
