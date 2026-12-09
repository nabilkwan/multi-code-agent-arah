use std::collections::BTreeMap;

use jiff::Timestamp;

use crate::config::{Agent, Config, Level, Risk, Role};
use crate::usage::{Limit, LimitKind, Reading};

/// Stops a reset that is minutes away from producing a huge score.
const MIN_TIME_LEFT: f64 = 0.05;

pub fn pace(limit: &Limit, now: Timestamp) -> f64 {
    let seconds = limit.resets_at.as_second() - now.as_second();
    let time_left = seconds as f64 / limit.window_seconds as f64;
    limit.remaining / time_left.clamp(MIN_TIME_LEFT, 1.0)
}

/// Pace over all limits: the tightest shared limit, and the pool most at risk of expiring unused.
pub fn score(reading: &Reading, weight: f64, now: Timestamp) -> f64 {
    let paces = |kind| {
        reading
            .limits
            .iter()
            .filter(move |l| l.kind == kind)
            .map(|l| pace(l, now))
    };
    let shared = paces(LimitKind::Shared).reduce(f64::min);
    let pools = paces(LimitKind::Pool).reduce(f64::max);
    let lowest = [shared, pools].into_iter().flatten().reduce(f64::min);
    lowest.unwrap_or(0.0) * weight
}

/// What can still be spent, from 0 to 1.
pub fn remaining(reading: &Reading) -> f64 {
    let of = |kind| reading.limits.iter().filter(move |l| l.kind == kind);
    let shared = of(LimitKind::Shared).map(|l| l.remaining).reduce(f64::min);
    let capacity: f64 = of(LimitKind::Pool).map(|l| l.capacity).sum();
    let left: f64 = of(LimitKind::Pool).map(|l| l.remaining * l.capacity).sum();
    let pools = (capacity > 0.0).then(|| left / capacity);
    let lowest = [shared, pools].into_iter().flatten().reduce(f64::min);
    lowest.unwrap_or(0.0)
}

#[derive(Debug, Clone)]
pub struct Candidate {
    pub name: String,
    pub score: f64,
    pub remaining: f64,
    pub level: Level,
    /// The agent's family is known and differs from the author's.
    pub independent: bool,
}

#[derive(Debug)]
pub struct Pick {
    /// Two for a high-risk review, otherwise one.
    pub agents: Vec<Candidate>,
    /// Set for coding work, so a task never starts without its reviewers.
    pub reviewers: Vec<Candidate>,
}

pub struct Selector<'a> {
    pub config: &'a Config,
    pub readings: &'a BTreeMap<String, Reading>,
    pub last_picked: &'a BTreeMap<String, Timestamp>,
    pub now: Timestamp,
    pub risk: Risk,
}

impl Selector<'_> {
    /// Why the agent cannot take the role, or its candidacy.
    pub fn check(&self, name: &str, role: Role, author: Option<&str>) -> Result<Candidate, String> {
        let Some(agent) = self.config.agents.get(name) else {
            return Err("is not in the config".into());
        };
        if !agent.enabled {
            return Err("turned off in the config".into());
        }
        if !agent.roles.contains(&role) {
            return Err("does not have this role".into());
        }
        let needed = role.min_level(self.risk);
        if agent.level < needed {
            return Err(format!("skill level {:?} is below {needed:?}", agent.level));
        }
        if role.excludes_author() && author == Some(name) {
            return Err("is the author".into());
        }
        let Some(reading) = self.readings.get(name) else {
            return Err("usage is unknown".into());
        };
        let left = remaining(reading);
        if left <= 0.0 {
            return Err("out of credits".into());
        }
        if !role.may_use_reserve() && left * 100.0 < self.config.reserve_percent {
            return Err(format!(
                "{:.0}% left is below the {:.0}% reserve",
                left * 100.0,
                self.config.reserve_percent
            ));
        }
        Ok(Candidate {
            name: name.to_string(),
            score: score(reading, agent.weight, self.now),
            remaining: left,
            level: agent.level,
            independent: author
                .and_then(|a| self.config.agents.get(a))
                .is_some_and(|a| independent(a, agent)),
        })
    }

    /// Best first. Reviewers from a different family come before the rest.
    pub fn rank(&self, role: Role, author: Option<&str>) -> Vec<Candidate> {
        let mut list: Vec<_> = self
            .config
            .agents
            .keys()
            .filter_map(|name| self.check(name, role, author).ok())
            .collect();
        list.sort_by(|a, b| {
            let family = if role == Role::Review {
                b.independent.cmp(&a.independent)
            } else {
                std::cmp::Ordering::Equal
            };
            let rounded = |c: &Candidate| (c.score * 100.0).round() as i64;
            family
                .then(rounded(b).cmp(&rounded(a)))
                .then_with(|| {
                    self.last_picked
                        .get(&a.name)
                        .cmp(&self.last_picked.get(&b.name))
                })
                .then_with(|| a.name.cmp(&b.name))
        });
        list
    }

    /// At least one reviewer is from a different family than the author.
    /// A high-risk change needs two reviewers, at least one of them highly skilled. If the author is
    /// the only highly skilled agent available, the two best others review.
    pub fn reviewers(&self, author: &str) -> Option<Vec<Candidate>> {
        let mut ranked = self.rank(Role::Review, Some(author));
        if self.risk != Risk::High {
            ranked.truncate(1);
            return ranked.iter().any(|c| c.independent).then_some(ranked);
        }
        let lead = match ranked.iter().position(|c| c.level == Level::High) {
            Some(lead) => lead,
            None if self.config.agents.get(author)?.level == Level::High => 0,
            None => return None,
        };
        if ranked.len() < 2 {
            return None;
        }
        let lead = ranked.remove(lead);
        let second = ranked.into_iter().next()?;
        (lead.independent || second.independent).then(|| vec![lead, second])
    }

    pub fn pick(&self, role: Role, author: Option<&str>) -> Option<Pick> {
        if role == Role::Review {
            let agents = self.reviewers(author?)?;
            return Some(Pick {
                agents,
                reviewers: Vec::new(),
            });
        }
        self.rank(role, author).into_iter().find_map(|agent| {
            let reviewers = match role {
                Role::Code => self.reviewers(&agent.name)?,
                _ => Vec::new(),
            };
            Some(Pick {
                agents: vec![agent],
                reviewers,
            })
        })
    }
}

fn independent(author: &Agent, reviewer: &Agent) -> bool {
    matches!((&author.family, &reviewer.family), (Some(a), Some(b)) if a != b)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usage::DAY;
    use jiff::SignedDuration;

    const NOW: Timestamp = Timestamp::UNIX_EPOCH;

    fn limit(kind: LimitKind, remaining: f64, time_left: f64, capacity: f64) -> Limit {
        let window = 100 * DAY;
        Limit {
            name: "test".into(),
            kind,
            remaining,
            capacity,
            resets_at: NOW + SignedDuration::from_secs((window as f64 * time_left) as i64),
            window_seconds: window,
        }
    }
    fn shared(remaining: f64, time_left: f64) -> Limit {
        limit(LimitKind::Shared, remaining, time_left, 1.0)
    }
    fn pool(remaining: f64, time_left: f64, capacity: f64) -> Limit {
        limit(LimitKind::Pool, remaining, time_left, capacity)
    }
    fn reading(limits: Vec<Limit>) -> Reading {
        Reading {
            taken_at: NOW,
            limits,
        }
    }
    fn near(a: f64, b: f64) {
        assert!((a - b).abs() < 1e-6, "{a} != {b}");
    }

    /// Agents as (name, family, remaining, time left); an empty family is unknown.
    fn select<T>(agents: &[(&str, &str, f64, f64)], f: impl Fn(&mut Selector) -> T) -> T {
        let mut text = String::new();
        for (name, family, ..) in agents {
            text += &format!("[agents.{name}]\nreader = \"claude\"\nlevel = \"high\"\n");
            text += "roles = [\"plan\", \"code\", \"review\", \"test\", \"fix\"]\n";
            if !family.is_empty() {
                text += &format!("family = \"{family}\"\n");
            }
        }
        let config = Config::parse(&text).unwrap();
        let readings = agents
            .iter()
            .map(|(n, _, r, t)| (n.to_string(), reading(vec![shared(*r, *t)])))
            .collect();
        f(&mut Selector {
            config: &config,
            readings: &readings,
            last_picked: &BTreeMap::new(),
            now: NOW,
            risk: Risk::Normal,
        })
    }
    fn picked(
        agents: &[(&str, &str, f64, f64)],
        role: Role,
        author: Option<&str>,
    ) -> Option<String> {
        select(agents, |s| {
            s.pick(role, author).map(|p| p.agents[0].name.clone())
        })
    }

    #[test]
    fn pace_matches_the_plan() {
        near(pace(&shared(0.6, 0.3), NOW), 2.0);
        near(pace(&shared(0.5, 0.5), NOW), 1.0);
        near(pace(&shared(0.5, 0.001), NOW), 10.0);
        near(pace(&shared(0.5, 2.0), NOW), 0.5);
    }

    #[test]
    fn several_limits() {
        let both = reading(vec![shared(0.9, 0.5), shared(0.2, 0.5)]);
        near(score(&both, 1.0, NOW), 0.4);
        near(score(&both, 1.5, NOW), 0.6);
        near(remaining(&both), 0.2);

        let pools = reading(vec![pool(0.0, 0.5, 1000.0), pool(1.0, 0.8, 3000.0)]);
        near(score(&pools, 1.0, NOW), 1.25);
        near(remaining(&pools), 0.75);

        near(score(&reading(vec![]), 1.0, NOW), 0.0);
        near(remaining(&reading(vec![])), 0.0);
    }

    #[test]
    fn best_pace_wins() {
        let agents = [
            ("a", "x", 0.5, 0.5),
            ("b", "y", 0.6, 0.3),
            ("c", "z", 0.2, 0.6),
        ];
        assert_eq!(picked(&agents, Role::Plan, None).as_deref(), Some("b"));
    }

    #[test]
    fn reserve_is_kept_for_reviews_and_fixes() {
        let agents = [("a", "x", 0.14, 0.1)];
        assert_eq!(picked(&agents, Role::Plan, None), None);
        assert_eq!(
            picked(&[agents[0], ("b", "y", 0.5, 0.5)], Role::Review, Some("b")).as_deref(),
            Some("a")
        );
        assert_eq!(picked(&agents, Role::Fix, Some("a")).as_deref(), Some("a"));
        assert_eq!(
            picked(&[("a", "x", 0.15, 1.0)], Role::Plan, None).as_deref(),
            Some("a")
        );
    }

    #[test]
    fn no_credits_means_no_work() {
        assert_eq!(picked(&[("a", "x", 0.0, 0.5)], Role::Fix, None), None);
    }

    #[test]
    fn reviewer_is_never_the_author() {
        let agents = [("a", "x", 1.0, 0.1), ("b", "y", 0.2, 1.0)];
        assert_eq!(
            picked(&agents, Role::Review, Some("a")).as_deref(),
            Some("b")
        );
        assert_eq!(picked(&agents[..1], Role::Review, Some("a")), None);
    }

    #[test]
    fn a_reviewer_from_another_family_is_required() {
        let agents = [
            ("a", "x", 1.0, 1.0),
            ("same", "x", 1.0, 0.1),
            ("unknown", "", 1.0, 0.1),
            ("other", "y", 0.3, 1.0),
        ];
        assert_eq!(
            picked(&agents, Role::Review, Some("a")).as_deref(),
            Some("other")
        );
        assert_eq!(picked(&agents[..3], Role::Review, Some("a")), None);
        assert_eq!(picked(&agents, Role::Review, Some("unknown")), None);

        let high = |agents| {
            select(agents, |s| {
                s.risk = Risk::High;
                s.pick(Role::Review, Some("a")).map(|p| p.agents.len())
            })
        };
        assert_eq!(high(&agents), Some(2));
        assert_eq!(high(&agents[..3]), None);
    }

    #[test]
    fn code_needs_a_reviewer() {
        let agents = [("a", "x", 1.0, 0.5), ("b", "y", 0.1, 1.0)];
        let pick = select(&agents, |s| s.pick(Role::Code, None).unwrap());
        assert_eq!(pick.agents[0].name, "a");
        assert_eq!(pick.reviewers[0].name, "b");
        assert_eq!(picked(&agents[..1], Role::Code, None), None);
    }

    #[test]
    fn unknown_agent_is_refused() {
        let agents = [("a", "x", 1.0, 0.5)];
        assert!(select(&agents, |s| s.check("gone", Role::Plan, None)).is_err());
    }

    #[test]
    fn ties_go_to_the_least_recently_picked() {
        let agents = [("a", "x", 0.5, 0.5), ("b", "y", 0.501, 0.5)];
        let used = BTreeMap::from([("a".to_string(), NOW)]);
        let order = |last: &BTreeMap<String, Timestamp>| {
            select(&agents, |s| {
                let s = Selector {
                    last_picked: last,
                    ..*s
                };
                s.rank(Role::Plan, None)[0].name.clone()
            })
        };
        assert_eq!(order(&used), "b");
        assert_eq!(order(&BTreeMap::from([("b".to_string(), NOW)])), "a");
    }

    const TEAM: &str = r#"
        [agents.strong]
        family = "strong"
        reader = "claude"
        level = "high"
        roles = ["plan", "code", "review", "test", "fix"]
        [agents.mid]
        family = "mid"
        reader = "claude"
        level = "medium"
        roles = ["plan", "code", "review", "test", "fix"]
        [agents.mid2]
        family = "mid2"
        reader = "claude"
        level = "medium"
        roles = ["plan", "code", "review", "test", "fix"]
        [agents.weak]
        family = "weak"
        reader = "claude"
        roles = ["plan", "code", "review", "test", "fix"]
    "#;

    /// `weak` has by far the most credits to spare.
    fn team(risk: Risk, role: Role, author: Option<&str>) -> Option<(Vec<String>, Vec<String>)> {
        let config = Config::parse(TEAM).unwrap();
        let readings = [("strong", 0.4), ("mid", 0.5), ("mid2", 0.3), ("weak", 1.0)]
            .map(|(n, r)| (n.to_string(), reading(vec![shared(r, 0.5)])))
            .into();
        let names = |list: Vec<Candidate>| list.into_iter().map(|c| c.name).collect();
        Selector {
            config: &config,
            readings: &readings,
            last_picked: &BTreeMap::new(),
            now: NOW,
            risk,
        }
        .pick(role, author)
        .map(|p| (names(p.agents), names(p.reviewers)))
    }
    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn credits_never_beat_skill() {
        for role in [Role::Plan, Role::Code, Role::Test, Role::Fix] {
            let (agents, _) = team(Risk::Normal, role, None).unwrap();
            assert_eq!(agents, names(&["mid"]));
        }
        let (agents, reviewers) = team(Risk::Low, Role::Code, None).unwrap();
        assert_eq!(agents, names(&["weak"]));
        assert_eq!(reviewers, names(&["mid"]));
        let (agents, _) = team(Risk::Low, Role::Review, Some("mid")).unwrap();
        assert_eq!(agents, names(&["strong"]));
    }

    #[test]
    fn high_risk_needs_two_reviewers_and_one_strong() {
        let (agents, reviewers) = team(Risk::High, Role::Code, None).unwrap();
        assert_eq!(agents, names(&["mid"]));
        assert_eq!(reviewers, names(&["strong", "mid2"]));
        let (agents, _) = team(Risk::High, Role::Review, Some("mid2")).unwrap();
        assert_eq!(agents, names(&["strong", "mid"]));
    }

    #[test]
    fn the_best_others_review_the_only_strong_author() {
        let (agents, _) = team(Risk::High, Role::Review, Some("strong")).unwrap();
        assert_eq!(agents, names(&["mid", "mid2"]));
    }
}
