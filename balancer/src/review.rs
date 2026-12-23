use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use crate::config::{Agent, Level, Risk};

pub const MAX_REJECTIONS: u32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Verdict {
    Approve,
    Reject,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Blocking,
    Minor,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Finding {
    pub severity: Severity,
    pub file: String,
    pub line: usize,
    pub problem: String,
    /// Proof: what to do, what should happen, and what happens instead.
    #[serde(default)]
    pub input: String,
    #[serde(default)]
    pub expected: String,
    #[serde(default)]
    pub actual: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Review {
    pub verdict: Verdict,
    #[serde(default)]
    pub findings: Vec<Finding>,
}

impl Review {
    /// `lines` holds the changed files and how many lines each has.
    pub fn parse(json: &str, lines: &BTreeMap<String, usize>) -> Result<Self> {
        let review: Self = serde_json::from_str(json).context("the review cannot be read")?;
        for finding in &review.findings {
            let place = format!("{}:{}", finding.file, finding.line);
            let count = lines
                .get(&finding.file)
                .with_context(|| format!("{place}: the file was not changed"))?;
            ensure!(
                (1..=*count).contains(&finding.line),
                "{place}: there is no such line"
            );
            ensure!(
                !finding.problem.trim().is_empty(),
                "{place}: no problem given"
            );
            if finding.severity == Severity::Blocking {
                let proof = [&finding.input, &finding.expected, &finding.actual];
                ensure!(
                    proof.iter().all(|p| !p.trim().is_empty()),
                    "{place}: a blocking finding needs proof"
                );
                ensure!(
                    finding.expected.trim() != finding.actual.trim(),
                    "{place}: the proof shows no difference"
                );
            }
        }
        let blocking = review
            .findings
            .iter()
            .any(|f| f.severity == Severity::Blocking);
        match review.verdict {
            Verdict::Approve => ensure!(!blocking, "approved despite a blocking finding"),
            Verdict::Reject => ensure!(blocking, "rejected without a blocking finding"),
        }
        Ok(review)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Person {
    pub name: String,
    pub family: Option<String>,
    pub model: Option<String>,
    pub level: Level,
}

impl Person {
    pub fn new(name: &str, agent: &Agent) -> Self {
        Self {
            name: name.to_string(),
            family: agent.family.clone(),
            model: agent.model.clone(),
            level: agent.level,
        }
    }

    /// Both families are known and differ.
    fn is_independent_of(&self, other: &Self) -> bool {
        matches!((&self.family, &other.family), (Some(a), Some(b)) if a != b)
    }
}

/// Something that happened to a task, in order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    Submitted {
        change: String,
        risk: Risk,
        reviewers: Vec<String>,
    },
    /// A check or rule that no AI can overrule.
    NotAccepted {
        why: String,
    },
    Approved {
        by: String,
        findings: Vec<Finding>,
    },
    Rejected {
        by: String,
        findings: Vec<Finding>,
    },
    Disputed {
        reason: String,
    },
    Ruled {
        by: String,
        upheld: bool,
        reason: String,
    },
    /// An agent failed, and another took over its part.
    Replaced {
        agent: String,
        why: String,
    },
}

/// Who stands behind an approved change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Approval {
    /// Identifies the exact files that were approved.
    pub change: String,
    pub risk: Risk,
    pub approved_by: Vec<Person>,
    pub overruled: Vec<Overruled>,
}

/// A rejection that a judge set aside.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Overruled {
    pub reviewer: String,
    pub judge: Person,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    /// The author must hand in a change, or may dispute a rejection.
    Author,
    Review(Vec<String>),
    Judge,
    /// Stopped until the user decides.
    Stuck(String),
    /// Every reviewer approved. The user still has the final say.
    Approved,
}

struct Rejection {
    by: String,
    findings: Vec<Finding>,
    ruled: bool,
}

/// One task's path through review. Nothing here depends on an agent following instructions.
pub struct Case {
    author: Person,
    change: String,
    risk: Risk,
    reviewers: Vec<Person>,
    overruled: Vec<Overruled>,
    history: Vec<Event>,
    approved: BTreeSet<String>,
    rejection: Option<Rejection>,
    rejected_changes: BTreeSet<String>,
    rejections: u32,
    status: Status,
}

impl Case {
    pub fn new(author: Person) -> Self {
        Self {
            author,
            change: String::new(),
            risk: Risk::default(),
            reviewers: Vec::new(),
            overruled: Vec::new(),
            history: Vec::new(),
            approved: BTreeSet::new(),
            rejection: None,
            rejected_changes: BTreeSet::new(),
            rejections: 0,
            status: Status::Author,
        }
    }

    pub fn author(&self) -> &Person {
        &self.author
    }

    pub fn history(&self) -> &[Event] {
        &self.history
    }

    /// Everyone who gave a verdict, once each.
    pub fn voices(&self) -> Vec<String> {
        let mut names = Vec::new();
        for event in &self.history {
            if let Event::Approved { by, .. } | Event::Rejected { by, .. } | Event::Ruled { by, .. } =
                event
                && !names.contains(by)
            {
                names.push(by.clone());
            }
        }
        names
    }

    pub fn approval(&self) -> Option<Approval> {
        let was_overruled = |p: &Person| self.overruled.iter().any(|o| o.reviewer == p.name);
        let approvers = self.reviewers.iter().filter(|p| !was_overruled(p));
        (self.status == Status::Approved).then(|| Approval {
            change: self.change.clone(),
            risk: self.risk,
            approved_by: approvers.cloned().collect(),
            overruled: self.overruled.clone(),
        })
    }

    /// Notes that a check or rule turned the author's work down.
    pub fn not_accepted(&mut self, why: &str) {
        self.history.push(Event::NotAccepted {
            why: why.to_string(),
        });
    }

    pub fn status(&self) -> &Status {
        &self.status
    }

    /// What the author has to fix or dispute.
    pub fn findings(&self) -> &[Finding] {
        self.rejection.as_ref().map_or(&[], |r| &r.findings)
    }

    pub fn may_dispute(&self) -> bool {
        self.status == Status::Author && self.rejection.as_ref().is_some_and(|r| !r.ruled)
    }

    pub fn was_rejected(&self, change: &str) -> bool {
        self.rejected_changes.contains(change)
    }

    pub fn is_reviewer(&self, name: &str) -> bool {
        self.reviewers.iter().any(|r| r.name == name)
    }

    /// Starts a review of a change that passed the checks. Earlier approvals no longer count.
    pub fn submit(&mut self, change: &str, risk: Risk, reviewers: Vec<Person>) -> Result<()> {
        ensure!(self.status == Status::Author, "no change is expected now");
        ensure!(!change.is_empty(), "the change has no id");
        ensure!(
            !self.rejected_changes.contains(change),
            "this exact change was already rejected"
        );
        self.check_reviewers(risk, &reviewers)?;
        self.history.push(Event::Submitted {
            change: change.to_string(),
            risk,
            reviewers: reviewers.iter().map(|r| r.name.clone()).collect(),
        });
        self.risk = risk;
        self.change = change.to_string();
        self.reviewers = reviewers;
        self.approved.clear();
        self.overruled.clear();
        self.rejection = None;
        self.next_review();
        Ok(())
    }

    /// Notes that an agent failed and another one took over its part.
    pub fn replaced(&mut self, agent: &str, why: &str) {
        self.history.push(Event::Replaced {
            agent: agent.to_string(),
            why: why.to_string(),
        });
    }

    /// A reviewer who failed hands its review to another. The same rules apply as when the change
    /// was submitted, and approvals already given still count.
    pub fn replace_reviewer(&mut self, gone: &str, by: Person, why: &str) -> Result<()> {
        let Status::Review(waiting) = &self.status else {
            bail!("no review is expected now");
        };
        ensure!(
            waiting.iter().any(|w| w == gone),
            "{gone} is not a waiting reviewer"
        );
        let mut reviewers = self.reviewers.clone();
        reviewers.retain(|r| r.name != gone);
        reviewers.push(by);
        self.check_reviewers(self.risk, &reviewers)?;
        self.history.push(Event::Replaced {
            agent: gone.to_string(),
            why: why.to_string(),
        });
        self.reviewers = reviewers;
        self.next_review();
        Ok(())
    }

    fn check_reviewers(&self, risk: Risk, reviewers: &[Person]) -> Result<()> {
        let names: BTreeSet<_> = reviewers.iter().map(|r| &r.name).collect();
        ensure!(names.len() == reviewers.len(), "a reviewer is listed twice");
        ensure!(
            !names.contains(&self.author.name),
            "the author cannot review"
        );
        ensure!(
            reviewers.iter().all(|r| r.level >= Level::Medium),
            "a reviewer's skill level is too low"
        );
        ensure!(
            reviewers.iter().any(|r| r.is_independent_of(&self.author)),
            "a change needs a reviewer from a different model family"
        );
        if risk == Risk::High {
            ensure!(
                reviewers.len() >= 2,
                "a high-risk change needs two reviewers"
            );
            ensure!(
                self.author.level == Level::High
                    || reviewers.iter().any(|r| r.level == Level::High),
                "a high-risk change needs a highly skilled reviewer or author"
            );
        }
        Ok(())
    }

    pub fn review(&mut self, by: &str, change: &str, review: Review) -> Result<()> {
        let Status::Review(waiting) = &self.status else {
            bail!("no review is expected now");
        };
        ensure!(
            waiting.iter().any(|w| w == by),
            "{by} is not a waiting reviewer"
        );
        ensure!(
            change == self.change,
            "the review is for a different change"
        );
        match review.verdict {
            Verdict::Approve => {
                self.history.push(Event::Approved {
                    by: by.to_string(),
                    findings: review.findings,
                });
                self.approved.insert(by.to_string());
                self.next_review();
            }
            Verdict::Reject => {
                self.history.push(Event::Rejected {
                    by: by.to_string(),
                    findings: review.findings.clone(),
                });
                self.rejections += 1;
                self.rejection = Some(Rejection {
                    by: by.to_string(),
                    findings: review.findings,
                    ruled: false,
                });
                self.status = if self.rejections >= MAX_REJECTIONS {
                    Status::Stuck(format!("rejected {MAX_REJECTIONS} times"))
                } else {
                    Status::Author
                };
                self.rejected_changes.insert(self.change.clone());
            }
        }
        Ok(())
    }

    /// The author disagrees with a rejection. Each one can be disputed once.
    pub fn dispute(&mut self, reason: &str) -> Result<()> {
        ensure!(self.status == Status::Author, "nothing can be disputed now");
        let rejection = self.rejection.as_ref().context("nothing was rejected")?;
        ensure!(!rejection.ruled, "this rejection was already upheld");
        self.history.push(Event::Disputed {
            reason: reason.to_string(),
        });
        self.status = Status::Judge;
        Ok(())
    }

    /// A judge is highly skilled, from another model family than the author, and not one of this
    /// change's reviewers. Siding with the author can set aside the only independent reviewer.
    pub fn may_judge(&self, judge: &Person) -> bool {
        judge.level == Level::High
            && judge.is_independent_of(&self.author)
            && self.reviewers.iter().all(|r| r.name != judge.name)
    }

    /// A strong third agent settles a dispute.
    pub fn judge(&mut self, judge: &Person, uphold: bool, reason: &str) -> Result<()> {
        ensure!(self.status == Status::Judge, "there is no dispute");
        ensure!(
            self.may_judge(judge),
            "{} may not judge this change",
            judge.name
        );
        let mut rejection = self.rejection.take().context("nothing was rejected")?;
        self.history.push(Event::Ruled {
            by: judge.name.clone(),
            upheld: uphold,
            reason: reason.to_string(),
        });
        if uphold {
            rejection.ruled = true;
            self.rejection = Some(rejection);
            self.status = Status::Author;
        } else {
            self.rejected_changes.remove(&self.change);
            self.overruled.push(Overruled {
                reviewer: rejection.by.clone(),
                judge: judge.clone(),
            });
            self.approved.insert(rejection.by);
            self.next_review();
        }
        Ok(())
    }

    /// An approved change does not work together with other approved changes.
    pub fn send_back(&mut self) -> Result<()> {
        ensure!(self.status == Status::Approved, "nothing was approved");
        self.status = Status::Author;
        self.approved.clear();
        Ok(())
    }

    /// Nobody is left to settle the dispute, so the user must. Takes the judges that failed, and why.
    pub fn no_judge(&mut self, failed: &[(String, String)]) -> Result<()> {
        ensure!(self.status == Status::Judge, "there is no dispute");
        let mut why = "a disputed rejection needs your decision".to_string();
        for (judge, reason) in failed {
            why += &format!("; {judge} could not judge it: {reason}");
        }
        self.status = Status::Stuck(why);
        Ok(())
    }

    fn next_review(&mut self) {
        let waiting: Vec<String> = self
            .reviewers
            .iter()
            .filter(|r| !self.approved.contains(&r.name))
            .map(|r| r.name.clone())
            .collect();
        self.status = if waiting.is_empty() {
            Status::Approved
        } else {
            Status::Review(waiting)
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn person(name: &str, level: Level) -> Person {
        Person {
            name: name.into(),
            family: Some(name.into()),
            model: None,
            level,
        }
    }
    fn mid(name: &str) -> Person {
        person(name, Level::Medium)
    }
    fn high(name: &str) -> Person {
        person(name, Level::High)
    }
    fn approve() -> Review {
        Review {
            verdict: Verdict::Approve,
            findings: vec![],
        }
    }
    fn reject() -> Review {
        Review {
            verdict: Verdict::Reject,
            findings: vec![],
        }
    }
    fn started(risk: Risk, reviewers: Vec<Person>) -> Case {
        let mut case = Case::new(mid("author"));
        case.submit("v1", risk, reviewers).unwrap();
        case
    }

    const REJECT: &str = r#"{"verdict":"reject","findings":[{"severity":"blocking","file":"a.rs","line":3,"problem":"p","input":"i","expected":"e","actual":"a"}]}"#;

    #[test]
    fn rejections_need_proof() {
        let lines = BTreeMap::from([("a.rs".to_string(), 5)]);
        assert!(Review::parse(REJECT, &lines).is_ok());
        assert!(Review::parse(r#"{"verdict":"approve"}"#, &lines).is_ok());
        for (from, to) in [
            ("\"input\":\"i\"", "\"input\":\" \""),
            (",\"actual\":\"a\"", ""),
            ("\"actual\":\"a\"", "\"actual\":\"e\""),
            ("\"line\":3", "\"line\":6"),
            ("\"line\":3", "\"line\":0"),
            ("a.rs", "b.rs"),
            ("blocking", "minor"),
            ("\"verdict\":\"reject\"", "\"verdict\":\"approve\""),
            ("\"problem\":\"p\"", "\"problem\":\"\""),
            ("{\"verdict\"", "Looks good! {\"verdict\""),
        ] {
            assert!(
                Review::parse(&REJECT.replace(from, to), &lines).is_err(),
                "{to}"
            );
        }
    }

    #[test]
    fn every_reviewer_must_approve() {
        let mut case = started(Risk::High, vec![high("a"), mid("b")]);
        case.review("a", "v1", approve()).unwrap();
        assert_eq!(*case.status(), Status::Review(vec!["b".into()]));
        assert!(case.review("a", "v1", approve()).is_err());
        case.review("b", "v1", approve()).unwrap();
        assert_eq!(*case.status(), Status::Approved);
    }

    #[test]
    fn only_chosen_reviewers_count_and_only_for_this_change() {
        let mut case = started(Risk::Normal, vec![mid("a")]);
        assert!(case.review("author", "v1", approve()).is_err());
        assert!(case.review("stranger", "v1", approve()).is_err());
        assert!(case.review("a", "v2", approve()).is_err());
        assert!(case.submit("v2", Risk::Normal, vec![mid("a")]).is_err());
    }

    #[test]
    fn weak_review_teams_are_refused() {
        for (risk, team) in [
            (Risk::Normal, vec![]),
            (Risk::Low, vec![person("a", Level::Low)]),
            (Risk::Normal, vec![mid("author")]),
            (Risk::High, vec![high("a")]),
            (Risk::High, vec![mid("a"), mid("b")]),
            (Risk::High, vec![high("a"), high("a")]),
            (Risk::High, vec![high("a"), person("b", Level::Low)]),
        ] {
            assert!(Case::new(mid("author")).submit("v1", risk, team).is_err());
        }
        for (team, fine) in [
            (vec![mid("a"), mid("b")], true),
            (vec![mid("a")], false),
            (vec![mid("a"), person("b", Level::Low)], false),
            (vec![mid("a"), high("author")], false),
        ] {
            let mut case = Case::new(high("author"));
            assert_eq!(case.submit("v1", Risk::High, team).is_ok(), fine);
        }
    }

    #[test]
    fn a_fix_clears_earlier_approvals() {
        let mut case = started(Risk::High, vec![high("a"), mid("b")]);
        case.review("a", "v1", approve()).unwrap();
        case.review("b", "v1", reject()).unwrap();
        let team = || vec![high("a"), mid("b")];
        assert!(case.submit("v1", Risk::High, team()).is_err());
        case.submit("v2", Risk::High, team()).unwrap();
        assert_eq!(*case.status(), Status::Review(vec!["a".into(), "b".into()]));
    }

    #[test]
    fn three_rejections_stop_the_task() {
        let mut case = started(Risk::Normal, vec![mid("a")]);
        for next in ["v2", "v3"] {
            let now = case.change.clone();
            case.review("a", &now, reject()).unwrap();
            case.submit(next, Risk::Normal, vec![mid("a")]).unwrap();
        }
        case.review("a", "v3", reject()).unwrap();
        assert!(matches!(case.status(), Status::Stuck(_)));
        assert!(case.submit("v4", Risk::Normal, vec![mid("a")]).is_err());
        assert!(case.dispute("r").is_err());
    }

    #[test]
    fn a_strong_outsider_settles_disputes() {
        let mut case = started(Risk::Normal, vec![mid("a")]);
        assert!(case.dispute("r").is_err());
        case.review("a", "v1", reject()).unwrap();
        case.dispute("r").unwrap();
        let twin = Person {
            family: Some("author".into()),
            ..high("twin")
        };
        let unknown = Person {
            family: None,
            ..high("unknown")
        };
        for judge in [mid("c"), high("author"), high("a"), twin, unknown] {
            assert!(case.judge(&judge, false, "r").is_err(), "{}", judge.name);
        }
        case.judge(&high("c"), false, "r").unwrap();
        assert_eq!(*case.status(), Status::Approved);
    }

    #[test]
    fn an_upheld_rejection_must_be_fixed() {
        let mut case = started(Risk::Normal, vec![mid("a")]);
        case.review("a", "v1", reject()).unwrap();
        case.dispute("r").unwrap();
        case.judge(&high("c"), true, "r").unwrap();
        assert!(case.dispute("r").is_err());
        assert!(case.submit("v1", Risk::Normal, vec![mid("a")]).is_err());
        assert!(case.submit("v2", Risk::Normal, vec![mid("a")]).is_ok());
    }

    #[test]
    fn overturning_does_not_replace_other_reviewers() {
        let mut case = started(Risk::High, vec![high("a"), mid("b")]);
        case.review("b", "v1", reject()).unwrap();
        case.dispute("r").unwrap();
        case.judge(&high("c"), false, "r").unwrap();
        assert_eq!(*case.status(), Status::Review(vec!["a".into()]));
    }

    #[test]
    fn someone_from_another_family_must_review() {
        let of = |name: &str, family: Option<&str>| Person {
            family: family.map(Into::into),
            ..high(name)
        };
        for (author, team, fine) in [
            (Some("x"), vec![of("a", Some("x"))], false),
            (Some("x"), vec![of("a", None)], false),
            (None, vec![of("a", Some("x"))], false),
            (Some("x"), vec![of("a", Some("y"))], true),
            (
                Some("x"),
                vec![of("a", Some("x")), of("b", Some("y"))],
                true,
            ),
        ] {
            let risk = if team.len() > 1 {
                Risk::High
            } else {
                Risk::Low
            };
            let mut case = Case::new(of("author", author));
            assert_eq!(case.submit("v1", risk, team).is_ok(), fine);
        }
    }

    #[test]
    fn an_approval_names_only_real_approvers() {
        let mut case = started(Risk::High, vec![high("a"), mid("b")]);
        assert_eq!(case.approval(), None);
        case.review("a", "v1", approve()).unwrap();
        case.review("b", "v1", reject()).unwrap();
        case.dispute("r").unwrap();
        assert_eq!(case.approval(), None);
        case.judge(&high("c"), false, "r").unwrap();
        let approval = case.approval().unwrap();
        assert_eq!(approval.change, "v1");
        assert_eq!(approval.approved_by, [high("a")]);
        assert_eq!(approval.overruled[0].reviewer, "b");
        assert_eq!(approval.overruled[0].judge, high("c"));
        assert_eq!(case.voices(), ["a", "b", "c"]);

        case.send_back().unwrap();
        assert_eq!(case.approval(), None);
        case.submit("v2", Risk::Normal, vec![mid("b")]).unwrap();
        case.review("b", "v2", approve()).unwrap();
        let approval = case.approval().unwrap();
        assert_eq!(
            (approval.approved_by, approval.risk),
            (vec![mid("b")], Risk::Normal)
        );
        assert!(approval.overruled.is_empty());
        assert_eq!(case.history().len(), 7);
    }

    #[test]
    fn without_a_judge_the_user_decides() {
        let mut case = started(Risk::Normal, vec![mid("a")]);
        case.review("a", "v1", reject()).unwrap();
        case.dispute("r").unwrap();
        case.no_judge(&[]).unwrap();
        assert!(matches!(case.status(), Status::Stuck(_)));
    }

    #[test]
    fn a_replacement_reviewer_must_follow_the_same_rules() {
        let mut case = started(Risk::Normal, vec![mid("b")]);
        let same_family = Person {
            family: Some("author".into()),
            ..mid("twin")
        };
        assert!(case.replace_reviewer("b", same_family, "crashed").is_err());
        assert!(
            case.replace_reviewer("b", person("weak", Level::Low), "crashed")
                .is_err()
        );
        assert!(
            case.replace_reviewer("b", mid("author"), "crashed")
                .is_err()
        );
        assert!(
            case.replace_reviewer("nobody", mid("c"), "crashed")
                .is_err()
        );
        assert_eq!(case.status(), &Status::Review(vec!["b".into()]));

        case.replace_reviewer("b", mid("c"), "crashed").unwrap();
        assert_eq!(case.status(), &Status::Review(vec!["c".into()]));
        case.review("c", "v1", approve()).unwrap();
        let approval = case.approval().unwrap();
        assert_eq!(approval.approved_by, vec![mid("c")]);
    }

    #[test]
    fn approvals_given_before_a_replacement_still_count() {
        let mut case = started(Risk::High, vec![high("b"), mid("c")]);
        case.review("b", "v1", approve()).unwrap();
        // A high-risk change still needs two reviewers, so c cannot just be dropped.
        case.replace_reviewer("c", mid("d"), "timed out").unwrap();
        assert_eq!(case.status(), &Status::Review(vec!["d".into()]));
        case.review("d", "v1", approve()).unwrap();
        let names: Vec<_> = case
            .approval()
            .unwrap()
            .approved_by
            .into_iter()
            .map(|p| p.name)
            .collect();
        assert_eq!(names, ["b", "d"]);
        assert!(case.replace_reviewer("d", mid("e"), "late").is_err());
    }
}
