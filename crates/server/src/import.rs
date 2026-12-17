//! One-time import from the old Google Sheet: a JSON file `{tab name: [[cell, ...], ...]}`.

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result, bail};
use rusqlite::params;

use crate::db::Db;

pub fn run(db: &mut Db, file: &Path) -> Result<String> {
    let text = std::fs::read_to_string(file).with_context(|| format!("read {}", file.display()))?;
    let tabs: HashMap<String, Vec<Vec<String>>> = serde_json::from_str(&text)?;
    if !db.lesson_rows()?.is_empty() {
        bail!("there are lessons already, refusing to overwrite them");
    }
    let tx = db.conn.transaction()?;
    let rows = |tab: &str| tabs.get(tab).map(|r| &r[1..]).unwrap_or_default();
    let cell = |r: &[String], i: usize| r.get(i).map(|s| s.trim().to_string()).unwrap_or_default();
    let int = |s: String| s.parse::<i64>().unwrap_or(0);
    // "all" or empty = not tied to one lesson.
    let lesson = |s: String| s.parse::<i64>().ok();

    for r in rows("Lessons") {
        let id = lesson(cell(r, 0)).context("LessonID")?;
        tx.execute(
            "INSERT INTO lessons VALUES (?1,?2,?3,?4,?5,?6)",
            params![
                id,
                cell(r, 1),
                cell(r, 2),
                cell(r, 3),
                cell(r, 4),
                cell(r, 11)
            ],
        )?;
        for n in 0..3 {
            tx.execute(
                "INSERT INTO reviews VALUES (?1,?2,?3,?4)",
                params![id, n as i64 + 1, cell(r, 5 + n * 2), cell(r, 6 + n * 2)],
            )?;
        }
    }
    for r in rows("Questions") {
        let qid = cell(r, 0);
        let no = qid.split_once('.').and_then(|(_, n)| n.parse::<i64>().ok());
        tx.execute(
            "INSERT INTO questions VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
            params![
                lesson(cell(r, 1)),
                no.with_context(|| format!("QuestionID {qid}"))?,
                cell(r, 2),
                cell(r, 3),
                cell(r, 4),
                int(cell(r, 5)),
                cell(r, 6),
                cell(r, 7)
            ],
        )?;
    }
    for r in rows("Vocab") {
        tx.execute(
            "INSERT INTO vocab (word, meaning, lesson_id, status, times_wrong, last_asked, note)
             VALUES (?1,?2,?3,?4,?5,?6,?7)",
            params![
                cell(r, 0),
                cell(r, 1),
                lesson(cell(r, 2)),
                cell(r, 3),
                int(cell(r, 4)),
                cell(r, 5),
                cell(r, 6)
            ],
        )?;
    }
    for r in rows("WeakItems") {
        let id = cell(r, 0);
        let id = id
            .trim_start_matches('W')
            .parse::<i64>()
            .with_context(|| format!("ItemID {id}"))?;
        tx.execute(
            "INSERT INTO weak_items VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
            params![
                id,
                cell(r, 1),
                lesson(cell(r, 2)),
                cell(r, 3),
                cell(r, 4),
                cell(r, 5),
                cell(r, 6),
                int(cell(r, 7))
            ],
        )?;
    }
    tx.commit()?;
    Ok(format!(
        "Imported lessons: {}, questions: {}, words: {}, weak points: {}",
        rows("Lessons").len(),
        rows("Questions").len(),
        rows("Vocab").len(),
        rows("WeakItems").len()
    ))
}
