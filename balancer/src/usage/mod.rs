pub mod antigravity;
pub mod claude;
pub mod kiro;

use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};

pub const DAY: i64 = 86_400;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LimitKind {
    /// Applies at the same time as the agent's other limits.
    Shared,
    /// Spent one after another with the agent's other pools.
    Pool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Limit {
    pub name: String,
    pub kind: LimitKind,
    /// From 0 to 1.
    pub remaining: f64,
    /// Size in credits; only used to add pools together.
    pub capacity: f64,
    pub resets_at: Timestamp,
    pub window_seconds: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Reading {
    pub taken_at: Timestamp,
    pub limits: Vec<Limit>,
}

impl Reading {
    /// A limit that has reset since the reading makes its numbers wrong.
    pub fn is_usable(&self, now: Timestamp, max_age: SignedDuration) -> bool {
        let age = now.duration_since(self.taken_at);
        !age.is_negative() && age < max_age && self.limits.iter().all(|l| l.resets_at > now)
    }
}
