//! Secret redaction (vault/CONTRACT.md §5): before anything is written to a
//! log, metric, trace or alert, every literal occurrence of a secret value
//! of the project is replaced by `[REDACTED]`.
//!
//! `Redactor` is the single entry point: `JsonlLog`, the only writer of
//! `invocations.jsonl` and `console.jsonl`, passes every line through it,
//! and the OTLP exporter and the alerts must do the same with
//! `Redactor::redact_value`.

use std::fs::File;
use std::io;
use std::io::Write as _;
use std::path::Path;
use std::sync::Arc;
use std::sync::Mutex;

use crate::secrets::Secrets;

pub const REDACTED: &str = "[REDACTED]";

pub struct Redactor {
    secrets: Arc<Secrets>,
}

impl Redactor {
    pub fn new(secrets: Arc<Secrets>) -> Redactor {
        Redactor { secrets }
    }

    /// `text` with the secret values of `project` replaced.
    pub fn redact(&self, project: &str, text: &str) -> String {
        let secrets = self.secrets.get(project);
        redact(text, secrets.values.values().map(String::as_str))
    }

    /// Redacts, in place, every string (and object key) inside `value`.
    /// Redacting the values before serializing also catches secrets whose
    /// JSON escaping would differ from their literal text.
    pub fn redact_value(&self, project: &str, value: &mut serde_json::Value) {
        let secrets = self.secrets.get(project);
        let values: Vec<&str> = secrets.values.values().map(String::as_str).collect();
        if values.iter().any(|v| !v.is_empty()) {
            redact_json(value, &values);
        }
    }
}

fn redact_json(value: &mut serde_json::Value, secrets: &[&str]) {
    match value {
        serde_json::Value::String(text) => *text = redact(text, secrets.iter().copied()),
        serde_json::Value::Array(items) => {
            for item in items {
                redact_json(item, secrets);
            }
        }
        serde_json::Value::Object(map) => {
            let entries = std::mem::take(map);
            for (key, mut item) in entries {
                redact_json(&mut item, secrets);
                map.insert(redact(&key, secrets.iter().copied()), item);
            }
        }
        _ => {}
    }
}

/// Replaces every occurrence of each non-empty secret in `text` by
/// `[REDACTED]`. Occurrences that overlap or touch, of the same secret or
/// of different ones, become a single `[REDACTED]`, so no part of any
/// secret survives.
pub fn redact<'a>(text: &str, secrets: impl IntoIterator<Item = &'a str>) -> String {
    let mut spans: Vec<(usize, usize)> = Vec::new();
    for secret in secrets {
        let Some(first) = secret.chars().next() else {
            continue;
        };
        let mut from = 0;
        while let Some(found) = text[from..].find(secret) {
            let start = from + found;
            spans.push((start, start + secret.len()));
            // Next search one character later, to find overlapping matches.
            from = start + first.len_utf8();
        }
    }
    if spans.is_empty() {
        return text.to_string();
    }
    spans.sort_unstable();
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    let mut current = spans[0];
    for &(start, end) in &spans[1..] {
        if start <= current.1 {
            current.1 = current.1.max(end);
        } else {
            out.push_str(&text[copied..current.0]);
            out.push_str(REDACTED);
            copied = current.1;
            current = (start, end);
        }
    }
    out.push_str(&text[copied..current.0]);
    out.push_str(REDACTED);
    out.push_str(&text[current.1..]);
    out
}

/// An append-only JSON Lines log whose every line goes through the
/// `Redactor` with the secrets of the project it belongs to.
pub struct JsonlLog {
    file: Mutex<File>,
    redactor: Arc<Redactor>,
}

impl JsonlLog {
    pub fn open(path: &Path, redactor: Arc<Redactor>) -> io::Result<JsonlLog> {
        let file = File::options().create(true).append(true).open(path)?;
        Ok(JsonlLog {
            file: Mutex::new(file),
            redactor,
        })
    }

    /// Appends `line`, redacted with the secrets of `project`, in a single
    /// write so a reader never sees half of it.
    pub fn append(&self, project: &str, mut line: serde_json::Value) {
        self.redactor.redact_value(project, &mut line);
        let text = format!("{line}\n");
        let mut file = self.file.lock().unwrap();
        if let Err(error) = file.write_all(text.as_bytes()) {
            eprintln!("chispa: write log: {error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::redact;

    #[test]
    fn replaces_the_whole_value() {
        assert_eq!(redact("token=s3cr3t;", ["s3cr3t"]), "token=[REDACTED];");
        assert_eq!(redact("nothing here", ["s3cr3t"]), "nothing here");
        assert_eq!(redact("empty", [""]), "empty");
    }

    #[test]
    fn replaces_every_occurrence() {
        assert_eq!(
            redact("abc-x-abc-abc", ["abc"]),
            "[REDACTED]-x-[REDACTED]-[REDACTED]"
        );
        assert_eq!(redact("aaaa", ["aa"]), "[REDACTED]");
        assert_eq!(redact("ñ-ñ", ["ñ"]), "[REDACTED]-[REDACTED]");
    }

    #[test]
    fn overlapping_secrets_leave_no_fragment() {
        // "abcdef" and "defghi" overlap in "abcdefghi".
        assert_eq!(redact("<abcdefghi>", ["abcdef", "defghi"]), "<[REDACTED]>");
        // One secret inside another.
        assert_eq!(
            redact("xlongsecretx", ["secret", "longsecret"]),
            "x[REDACTED]x"
        );
        // Adjacent occurrences of different secrets.
        assert_eq!(redact("onetwo three", ["one", "two"]), "[REDACTED] three");
    }
}
