use std::io::Read;

use anyhow::{Context, Result, ensure};
use serde::de::DeserializeOwned;
use serde_json::Value;

const SEARCHED: usize = 200_000;

/// Removes colours and control characters, which could rewrite what the terminal shows.
pub fn clean(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            if chars.next_if_eq(&'[').is_some() {
                for c in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            }
        } else if !c.is_control() || matches!(c, '\n' | '\t') {
            out.push(c);
        }
    }
    out
}

/// The last `count` characters.
pub fn tail(text: &str, count: usize) -> &str {
    match text.char_indices().rev().nth(count.saturating_sub(1)) {
        Some((start, _)) => &text[start..],
        None => text,
    }
}

/// An id that an author cannot guess, so code under review cannot contain a fake answer.
pub fn secret_id() -> Result<String> {
    let mut bytes = [0; 16];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// Finds the one JSON answer carrying the id in whatever else an agent printed.
pub fn find_answer<T: DeserializeOwned>(text: &str, id: &str) -> Result<T> {
    let text = tail(text, SEARCHED);
    let mut answers = search(text, id);
    if answers.is_empty() {
        // Some agents wrap long lines, which breaks JSON strings.
        answers = search(&text.replace('\n', " "), id);
    }
    answers.dedup();
    ensure!(answers.len() <= 1, "more than one answer");
    let answer = answers
        .pop()
        .with_context(|| format!("no answer, only: {:?}", tail(text.trim(), 300)))?;
    serde_json::from_value(answer).context("the answer cannot be read")
}

fn search(text: &str, id: &str) -> Vec<Value> {
    text.match_indices('{')
        .filter_map(|(start, _)| {
            let mut values = serde_json::Deserializer::from_str(&text[start..]).into_iter();
            let value: Value = values.next()?.ok()?;
            (value.get("id")?.as_str()? == id).then_some(value)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleaning_removes_colours_and_controls() {
        assert_eq!(clean("\x1b[32mok\x1b[0m\r\x07\n\tend"), "ok\n\tend");
        assert_eq!(tail("héllo", 4), "éllo");
        assert_eq!(tail("hi", 10), "hi");
    }

    #[test]
    fn only_the_answer_with_the_id_counts() {
        let find = |text: &str| find_answer::<Value>(text, "abc");
        let good = r#"{"id":"abc","ok":true}"#;
        assert!(find(&format!("Sure {{x}}! ```json\n{good}\n``` bye")).is_ok());
        assert!(find(&format!("{good} again {good}")).is_ok());
        assert!(find("{\"id\":\"abc\",\"why\":\"a\nb\"}").is_ok());
        for bad in ["", r#"{"ok":true}"#, r#"{"id":"abd","ok":true}"#] {
            assert!(find(bad).is_err(), "{bad}");
        }
        assert!(find(&format!(r#"{good} {{"id":"abc","ok":false}}"#)).is_err());
    }

    #[test]
    fn ids_differ() {
        assert_eq!(secret_id().unwrap().len(), 32);
        assert_ne!(secret_id().unwrap(), secret_id().unwrap());
    }
}
