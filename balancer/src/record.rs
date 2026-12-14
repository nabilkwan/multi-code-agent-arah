//! What a run leaves behind: who wrote, reviewed and approved what. Other programs read it.

use std::collections::BTreeMap;
use std::path::PathBuf;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::review::{Approval, Event, Person};

/// Its name in the run's folder.
pub const FILE: &str = "run.json";
/// Goes up when a reader of the file would have to change.
pub const VERSION: u32 = 1;

#[derive(Debug, Serialize)]
pub struct RunRecord<'a> {
    pub version: u32,
    pub started: Timestamp,
    /// Missing while the run is going, and after it was killed.
    pub ended: Option<Timestamp>,
    pub project: PathBuf,
    /// The commit the run started from.
    pub base: &'a str,
    /// Git's id for the project's files with all approved work, if any.
    pub content: Option<String>,
    /// Whether the approved work is in the user's project.
    pub applied: bool,
    pub usage: &'a Usage,
    pub tasks: &'a [TaskRecord],
}

/// Share of credits each agent had left, from 0 to 1. Agents that work side by side cannot be
/// told apart, so this is for the whole run.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Usage {
    pub before: BTreeMap<String, f64>,
    pub after: BTreeMap<String, f64>,
    /// How often an agent was asked something.
    pub calls: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct TaskRecord {
    pub id: Option<String>,
    pub title: String,
    pub author: Option<Person>,
    /// Only approved work has this.
    pub approval: Option<Landed>,
    pub stopped: Option<String>,
    pub history: Vec<Event>,
}

/// Approved work that was added to the run's result.
#[derive(Debug, Clone, Serialize)]
pub struct Landed {
    #[serde(flatten)]
    pub approval: Approval,
    /// Git's id for the files the author started from.
    pub base: String,
    /// Git's id for the files after adding this work to other tasks' work.
    pub content: String,
    /// What the user should look at closely.
    pub concerns: Vec<String>,
}

impl TaskRecord {
    /// A task whose author just started.
    pub fn begun(id: Option<&str>, title: &str, author: Person) -> Self {
        Self {
            id: id.map(String::from),
            title: title.to_string(),
            author: Some(author),
            approval: None,
            stopped: None,
            history: Vec::new(),
        }
    }

    /// A task that nobody worked on.
    pub fn stopped(id: &str, title: &str, why: &str) -> Self {
        Self {
            id: Some(id.to_string()),
            title: title.to_string(),
            author: None,
            approval: None,
            stopped: Some(why.to_string()),
            history: Vec::new(),
        }
    }
}
