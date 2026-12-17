//! Calls the local server. Errors are always one readable sentence.

use english_core::*;
use gloo_net::http::{Request, Response};
use serde::Serialize;
use serde::de::DeserializeOwned;

type Res<T> = Result<T, String>;

const OFFLINE: &str = "Cannot reach the server. Check that english-teacher is still running.";

async fn read<T: DeserializeOwned>(res: Result<Response, gloo_net::Error>) -> Res<T> {
    let res = res.map_err(|_| OFFLINE.to_string())?;
    if !res.ok() {
        return Err(res.text().await.unwrap_or_else(|e| e.to_string()));
    }
    res.json().await.map_err(|e| e.to_string())
}

async fn get<T: DeserializeOwned>(path: &str) -> Res<T> {
    read(Request::get(path).send().await).await
}

async fn post<T: DeserializeOwned>(path: &str, body: &impl Serialize) -> Res<T> {
    let req = Request::post(path).json(body).map_err(|e| e.to_string())?;
    read(req.send().await).await
}

pub async fn overview() -> Res<Overview> {
    get("/api/overview").await
}

pub async fn vocab() -> Res<Vec<Vocab>> {
    get("/api/vocab").await
}

pub async fn lesson(id: i64) -> Res<LessonDetail> {
    get(&format!("/api/lessons/{id}")).await
}

pub async fn delete_lesson(id: i64) -> Res<()> {
    read(Request::delete(&format!("/api/lessons/{id}")).send().await).await
}

pub async fn chat(id: i64) -> Res<ChatDetail> {
    get(&format!("/api/chats/{id}")).await
}

pub async fn new_chat(req: NewChat) -> Res<i64> {
    post("/api/chats", &req).await
}

pub async fn delete_chat(id: i64) -> Res<()> {
    read(Request::delete(&format!("/api/chats/{id}")).send().await).await
}

pub async fn send(id: i64, text: String) -> Res<()> {
    post(&format!("/api/chats/{id}/messages"), &SendMessage { text }).await
}

pub async fn retry(id: i64) -> Res<()> {
    post(&format!("/api/chats/{id}/retry"), &()).await
}

pub async fn review_done(id: i64) -> Res<()> {
    post(&format!("/api/chats/{id}/review-done"), &()).await
}
