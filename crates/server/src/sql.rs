//! Runs SQL on a SQLite file or on a Turso database (its HTTP API, "Hrana over HTTP").
//! Both take several statements at once, because each trip to Turso takes about 0.1 s.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result};
use serde_json::{Value, json};

/// Give up when Turso does not answer.
const WAIT: Duration = Duration::from_secs(15);

/// The database failed (and not the data that Claude sent).
#[derive(Debug)]
pub struct DbError(String);

impl std::fmt::Display for DbError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "database: {}", self.0)
    }
}

impl std::error::Error for DbError {}

fn failed(e: impl std::fmt::Display) -> DbError {
    DbError(e.to_string())
}

/// One row: column names and JSON values (null, number or text).
pub struct Row {
    columns: Arc<Vec<String>>,
    values: Vec<Value>,
}

impl Row {
    pub fn get<T: serde::de::DeserializeOwned>(&self, i: usize) -> Result<T> {
        let value = self.values.get(i).context("missing column")?;
        serde_json::from_value(value.clone()).with_context(|| format!("column {}", self.columns[i]))
    }

    pub fn columns(&self) -> &[String] {
        &self.columns
    }

    /// The row as `(1,'text',NULL)`.
    pub fn literal(&self) -> String {
        let values: Vec<String> = self
            .values
            .iter()
            .map(|v| match v {
                Value::Null => "NULL".into(),
                Value::String(s) => lit(s),
                v => v.to_string(),
            })
            .collect();
        format!("({})", values.join(","))
    }
}

/// Text as an SQL literal.
pub fn lit(text: &str) -> String {
    format!("'{}'", text.replace('\0', "").replace('\'', "''"))
}

/// A number as an SQL literal.
pub fn num(n: Option<i64>) -> String {
    n.map_or("NULL".into(), |n| n.to_string())
}

/// Splits at every `;` outside quotes.
fn split(sql: &str) -> Vec<&str> {
    let mut quoted = false;
    sql.split(|c| {
        quoted ^= c == '\'';
        c == ';' && !quoted
    })
    .map(str::trim)
    .filter(|s| !s.is_empty())
    .collect()
}

pub enum Database {
    File(PathBuf),
    Turso(Turso),
}

/// An open transaction.
pub enum Session {
    File(Mutex<rusqlite::Connection>),
    /// The "baton" names the transaction in the next request.
    Turso(Mutex<Option<String>>),
}

impl Database {
    /// Runs statements in one trip. Returns the rows of each statement.
    pub async fn run(&self, sql: &str) -> Result<Vec<Vec<Row>>> {
        Ok(match self {
            Self::File(path) => run_file(&open(path)?, sql)?,
            Self::Turso(t) => t.send(&split(sql), None, true).await?.0?,
        })
    }

    pub async fn begin(&self) -> Result<Session> {
        const BEGIN: &str = "BEGIN IMMEDIATE";
        Ok(match self {
            Self::File(path) => {
                let conn = open(path)?;
                run_file(&conn, BEGIN)?;
                Session::File(Mutex::new(conn))
            }
            Self::Turso(t) => {
                let (result, baton) = t.send(&[BEGIN], None, false).await?;
                result?;
                Session::Turso(Mutex::new(baton))
            }
        })
    }

    /// Like `run`, inside a transaction. `last`: these statements end it.
    pub async fn run_in(&self, session: &Session, sql: &str, last: bool) -> Result<Vec<Vec<Row>>> {
        Ok(match (self, session) {
            (Self::Turso(t), Session::Turso(baton)) => {
                let current = baton.lock().unwrap().take();
                let current = current.ok_or_else(|| failed("the transaction is over"))?;
                let (result, next) = t.send(&split(sql), Some(current), last).await?;
                *baton.lock().unwrap() = next;
                result?
            }
            (_, Session::File(conn)) => run_file(&conn.lock().unwrap(), sql)?,
            _ => unreachable!("a session belongs to its database"),
        })
    }
}

// ----- SQLite file ----------------------------------------------------------

fn open(path: &PathBuf) -> Result<rusqlite::Connection, DbError> {
    let conn = rusqlite::Connection::open(path).map_err(failed)?;
    conn.busy_timeout(Duration::from_secs(5)).map_err(failed)?;
    Ok(conn)
}

fn run_file(conn: &rusqlite::Connection, sql: &str) -> Result<Vec<Vec<Row>>, DbError> {
    split(sql)
        .into_iter()
        .map(|s| read_file(conn, s))
        .collect::<rusqlite::Result<_>>()
        .map_err(failed)
}

fn read_file(conn: &rusqlite::Connection, sql: &str) -> rusqlite::Result<Vec<Row>> {
    use rusqlite::types::ValueRef;
    let mut stmt = conn.prepare(sql)?;
    let columns = Arc::new(stmt.column_names().into_iter().map(String::from).collect());
    let mut rows = stmt.query([])?;
    let mut out = vec![];
    while let Some(row) = rows.next()? {
        let values = (0..Vec::len(&columns))
            .map(|i| {
                Ok(match row.get_ref(i)? {
                    ValueRef::Null => Value::Null,
                    ValueRef::Integer(n) => n.into(),
                    ValueRef::Real(n) => n.into(),
                    ValueRef::Text(b) | ValueRef::Blob(b) => String::from_utf8_lossy(b).into(),
                })
            })
            .collect::<rusqlite::Result<_>>()?;
        out.push(Row {
            columns: columns.clone(),
            values,
        });
    }
    Ok(out)
}

// ----- Turso ----------------------------------------------------------------

pub struct Turso {
    url: String,
    token: String,
    client: Mutex<Client>,
}

struct Client {
    http: reqwest::Client,
    since: (Instant, SystemTime),
}

impl Client {
    fn new() -> Result<Self, DbError> {
        Ok(Self {
            http: reqwest::Client::builder()
                .timeout(WAIT)
                .build()
                .map_err(failed)?,
            since: (Instant::now(), SystemTime::now()),
        })
    }

    /// `Instant` stops while the machine sleeps, `SystemTime` does not. After a sleep the
    /// network connection is dead, but using it would only fail after a long wait.
    fn slept(&self) -> bool {
        let wall = self.since.1.elapsed().unwrap_or_default();
        wall.saturating_sub(self.since.0.elapsed()) > Duration::from_secs(5)
    }
}

impl Turso {
    pub fn new(url: &str, token: &str) -> Result<Self> {
        let host = url
            .trim_end_matches('/')
            .replacen("libsql://", "https://", 1);
        Ok(Self {
            url: format!("{host}/v2/pipeline"),
            token: token.into(),
            client: Mutex::new(Client::new()?),
        })
    }

    /// Runs statements until one fails. Returns their rows or the SQL error, and the baton: the
    /// transaction stays open after an SQL error.
    #[allow(clippy::type_complexity)]
    async fn send(
        &self,
        statements: &[&str],
        baton: Option<String>,
        close: bool,
    ) -> Result<(Result<Vec<Vec<Row>>, DbError>, Option<String>), DbError> {
        let steps: Vec<Value> = statements
            .iter()
            .enumerate()
            .map(|(i, sql)| {
                let mut step = json!({"stmt": {"sql": sql, "want_rows": true}});
                if i > 0 {
                    step["condition"] = json!({"type": "ok", "step": i - 1});
                }
                step
            })
            .collect();
        let mut requests = vec![json!({"type": "batch", "batch": {"steps": steps}})];
        if close {
            // Also rolls back a transaction that did not reach its COMMIT.
            requests.push(json!({"type": "close"}));
        }
        let http = {
            let mut client = self.client.lock().unwrap();
            if client.slept() {
                *client = Client::new()?;
            }
            client.http.clone()
        };
        let answer = self
            .post(http, &json!({"baton": baton, "requests": requests}))
            .await;
        if answer.is_err() {
            // The next request starts with a fresh network connection.
            *self.client.lock().unwrap() = Client::new()?;
        }
        let mut answer = answer?;
        let rows = read_batch(&mut answer["results"][0], statements.len());
        Ok((rows, answer["baton"].as_str().map(String::from)))
    }

    async fn post(&self, http: reqwest::Client, body: &Value) -> Result<Value, DbError> {
        let request = http.post(&self.url).bearer_auth(&self.token).json(body);
        let response = request.send().await.map_err(|e| {
            failed(if e.is_timeout() {
                "Turso does not answer"
            } else {
                "cannot reach Turso, check the network"
            })
        })?;
        let status = response.status();
        let text = response.text().await.map_err(failed)?;
        if !status.is_success() {
            let text: String = text.chars().take(300).collect();
            return Err(DbError(format!(
                "Turso refused the request ({status}) {text}"
            )));
        }
        serde_json::from_str(&text).map_err(failed)
    }
}

fn read_batch(result: &mut Value, expected: usize) -> Result<Vec<Vec<Row>>, DbError> {
    let errors = result["response"]["result"]["step_errors"].as_array();
    let error = errors.and_then(|list| list.iter().find(|e| !e.is_null()));
    if let Some(message) = error.unwrap_or(&result["error"])["message"].as_str() {
        return Err(failed(message));
    }
    let batch = &mut result["response"]["result"];
    let Value::Array(steps) = batch["step_results"].take() else {
        return Err(failed("Turso sent an answer the app does not understand"));
    };
    // Never mistake a missing result for "no rows".
    if steps.len() != expected || steps.iter().any(Value::is_null) {
        return Err(failed("Turso did not run every statement"));
    }
    steps.into_iter().map(read_step).collect()
}

fn read_step(mut step: Value) -> Result<Vec<Row>, DbError> {
    let names = step["cols"].as_array().into_iter().flatten();
    let columns: Arc<Vec<String>> = Arc::new(
        names
            .map(|c| c["name"].as_str().unwrap_or_default().to_string())
            .collect(),
    );
    let Value::Array(rows) = step["rows"].take() else {
        return Err(failed("Turso sent a result without rows"));
    };
    rows.into_iter()
        .map(|row| {
            let values = row.as_array().into_iter().flatten().map(read_value);
            Ok(Row {
                columns: columns.clone(),
                values: values.collect::<Result<_, _>>()?,
            })
        })
        .collect()
}

fn read_value(v: &Value) -> Result<Value, DbError> {
    match v["type"].as_str() {
        Some("null") => Ok(Value::Null),
        // Sent as text, to keep every digit.
        Some("integer") => {
            let n = v["value"].as_str().and_then(|s| s.parse::<i64>().ok());
            n.map(Value::from).ok_or_else(|| failed("bad number"))
        }
        Some("text" | "float") => Ok(v["value"].clone()),
        other => Err(failed(format!("unexpected value type {other:?}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_only_outside_quotes() {
        let sql = format!("SELECT {}; SELECT 2;\n", lit("it's; 'so' ;"));
        assert_eq!(split(&sql), ["SELECT 'it''s; ''so'' ;'", "SELECT 2"]);
    }

    #[test]
    fn reads_a_turso_answer() {
        let mut ok = json!({"type":"ok","response":{"result":{"step_errors":[null],"step_results":[
            {"cols":[{"name":"id"},{"name":"t"}],
             "rows":[[{"type":"integer","value":"7"},{"type":"null"}]]}]}}});
        let rows = read_batch(&mut ok.clone(), 1).unwrap();
        assert_eq!(rows[0][0].literal(), "(7,NULL)");
        assert!(read_batch(&mut ok, 2).is_err(), "a result is missing");
        let mut bad = json!({"type":"error","error":{"message":"no such table"}});
        let e = read_batch(&mut bad, 1).err().unwrap().to_string();
        assert!(e.contains("no such table"));
    }
}
