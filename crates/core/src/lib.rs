//! Types that cross the API between server and web UI. Dates are always `YYYY-MM-DD` strings.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChatKind {
    /// New lesson: check the translation, ask questions.
    Lesson,
    /// Review one lesson.
    Review,
    /// Free questions (optionally about one lesson).
    Ask,
}

impl ChatKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Lesson => "lesson",
            Self::Review => "review",
            Self::Ask => "ask",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "lesson" => Self::Lesson,
            "review" => Self::Review,
            _ => Self::Ask,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Review {
    pub n: i64,
    pub due: String,
    /// pending / partial / done
    pub status: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LessonRow {
    pub id: i64,
    pub title: String,
    pub date_learned: String,
    pub notes: String,
    pub reviews: Vec<Review>,
    /// The earliest review round that is due and not done, if any.
    pub due: Option<Review>,
    /// Questions and words the next review asks again + open weak points of this lesson.
    pub weak: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Question {
    pub no: i64,
    pub question: String,
    pub model_answer: String,
    /// new / retype_needed / ok
    pub status: String,
    pub times_wrong: i64,
    pub last_asked: String,
    pub note: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Vocab {
    pub id: i64,
    pub word: String,
    pub meaning: String,
    pub lesson_id: Option<i64>,
    /// new / weak / ok
    pub status: String,
    pub times_wrong: i64,
    pub last_asked: String,
    pub note: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WeakItem {
    pub id: i64,
    /// grammar / vocab / answer
    pub kind: String,
    /// None = applies to every lesson.
    pub lesson_id: Option<i64>,
    pub item: String,
    pub correct_form: String,
    /// open / resolved
    pub status: String,
    pub date_added: String,
    pub times_wrong: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LessonDetail {
    pub row: LessonRow,
    pub original: String,
    pub translation: String,
    pub questions: Vec<Question>,
    pub vocab: Vec<Vocab>,
    pub weak_items: Vec<WeakItem>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChatRow {
    pub id: i64,
    pub kind: ChatKind,
    pub lesson_id: Option<i64>,
    pub title: String,
    pub updated_at: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub id: i64,
    /// user / assistant
    pub role: String,
    pub text: String,
    /// What the server saved to the learning data after this reply.
    pub saved: Vec<String>,
    /// Why saving failed, if it did.
    pub save_error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChatDetail {
    pub chat: ChatRow,
    pub messages: Vec<Message>,
    /// The lesson this chat belongs to, with its current review schedule.
    pub lesson: Option<LessonRow>,
    /// The review round this chat completes.
    pub review_n: Option<i64>,
    /// The English text of the lesson.
    pub text: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Overview {
    pub today: String,
    /// Newest first.
    pub lessons: Vec<LessonRow>,
    /// Ids of lessons due for review, most overdue first.
    pub due: Vec<i64>,
    pub chats: Vec<ChatRow>,
    /// The data is shared through Turso (otherwise it is only on this machine).
    pub cloud: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NewChat {
    pub kind: ChatKind,
    pub lesson_id: Option<i64>,
    /// New lesson: the original text. Ask: the first question.
    pub text: String,
    /// New lesson: the learner's translation.
    pub translation: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SendMessage {
    pub text: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    #[default]
    Idle,
    /// Sent, no text yet.
    Waiting,
    /// The reply is being written.
    Writing,
    /// The reply is complete, the learning data is being saved.
    Saving,
}

/// Live state of a chat, pushed over SSE.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Live {
    pub phase: Phase,
    pub text: String,
    pub error: Option<String>,
    /// Increases whenever the stored message list changes.
    pub rev: u64,
}

pub fn status_label(status: &str) -> &'static str {
    match status {
        "pending" => "Not started",
        "partial" => "In progress",
        "done" => "Xong",
        "new" => "New",
        "retype_needed" => "Retype",
        "weak" => "Weak",
        "ok" => "Learned",
        "open" => "Weak",
        "resolved" => "Fixed",
        _ => "?",
    }
}
