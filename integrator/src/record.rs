//! The balancer's run record, as far as this program needs it.

use anyhow::{Context, Result, ensure};
use serde::Deserialize;

/// The only version of the file this program understands.
pub const VERSION: u32 = 1;

#[derive(Debug, Deserialize)]
pub struct RunRecord {
    pub version: u32,
    /// The commit the run started from.
    pub base: String,
    /// Git's id for the project's files with all approved work.
    pub content: Option<String>,
    pub tasks: Vec<TaskRecord>,
}

#[derive(Debug, Deserialize)]
pub struct TaskRecord {
    pub id: Option<String>,
    pub title: String,
    pub author: Option<Person>,
    pub approval: Option<Landed>,
    pub stopped: Option<String>,
    #[serde(default)]
    pub history: Vec<Event>,
}

#[derive(Debug, Deserialize)]
pub struct Person {
    pub name: String,
    pub family: Option<String>,
    pub level: String,
}

#[derive(Debug, Deserialize)]
pub struct Landed {
    pub risk: String,
    pub approved_by: Vec<Person>,
    pub overruled: Vec<Overruled>,
    /// Git's id for the files after adding this work to other tasks' work.
    pub content: String,
    pub concerns: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub struct Overruled {
    pub reviewer: String,
    pub judge: Person,
}

#[derive(Debug, Deserialize)]
pub struct Event {
    pub event: String,
}

impl RunRecord {
    pub fn parse(text: &str) -> Result<Self> {
        let record: Self = serde_json::from_str(text).context("not a run record")?;
        ensure!(
            record.version == VERSION,
            "the run record is version {}, but only version {VERSION} is understood",
            record.version
        );
        Ok(record)
    }

    pub fn landed(&self) -> impl Iterator<Item = (&TaskRecord, &Landed)> {
        self.tasks
            .iter()
            .filter_map(|t| t.approval.as_ref().map(|a| (t, a)))
    }

    /// Git's id for the approved files, once the record shows that someone stands behind each
    /// part of them.
    pub fn approved_content(&self) -> Result<&str> {
        let content = self
            .content
            .as_deref()
            .context("the run approved nothing")?;
        ensure!(self.landed().next().is_some(), "no task was approved");
        for (task, landed) in self.landed() {
            let author = task.author.as_ref();
            let author = author.with_context(|| format!("{:?} has no author", task.title))?;
            ensure!(
                !landed.approved_by.is_empty() || !landed.overruled.is_empty(),
                "nobody approved {:?}",
                task.title
            );
            ensure!(
                landed.approved_by.iter().all(|p| p.name != author.name),
                "the author of {:?} approved it",
                task.title
            );
        }
        // The last landed task's result holds all others, since each is added to the ones before.
        ensure!(
            self.landed().any(|(_, l)| l.content == content),
            "the run's result is not the result of any approved task"
        );
        Ok(content)
    }
}
