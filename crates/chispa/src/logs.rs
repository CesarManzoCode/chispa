//! `chispa logs` (vault/CONTRACT.md §12): reads `<data>/logs/invocations.jsonl`
//! and `<data>/logs/console.jsonl`, merges them by `ts` and prints one line
//! per entry:
//!
//! ```text
//! <ts> <p>/<f> v<n> <status> <outcome> <duration_ms>ms id=<uuid>
//! <ts> <p>/<f> v<n> console.<level>: <message>
//! ```
//!
//! `ts` has a fixed width (src/server.rs `rfc3339`), so comparing it as
//! text orders by time; on a tie a `console` line goes first, since it was
//! written during the invocation whose line is written at the end. With
//! `follow`, both files are reread for new lines every 200 ms.

use std::fs::File;
use std::io;
use std::io::Read as _;
use std::io::Seek as _;
use std::io::SeekFrom;
use std::io::Write;
use std::path::Path;
use std::path::PathBuf;
use std::time::Duration;

use serde_json::Value;

/// Which entries to print: all of them, or those of one project and/or
/// function.
#[derive(Debug, Default)]
pub struct Filter {
    pub project: Option<String>,
    pub function: Option<String>,
}

impl Filter {
    fn matches(&self, entry: &Value) -> bool {
        let is = |key: &str, wanted: &Option<String>| {
            wanted.as_deref().is_none_or(|wanted| entry[key] == wanted)
        };
        is("project", &self.project) && is("function", &self.function)
    }
}

/// The printed line of an entry of either file; `None` if it lacks a field.
pub fn format_entry(entry: &Value) -> Option<String> {
    let ts = entry["ts"].as_str()?;
    let project = entry["project"].as_str()?;
    let function = entry["function"].as_str()?;
    let version = entry["version"].as_u64()?;
    let head = format!("{ts} {project}/{function} v{version}");
    if let Some(level) = entry["level"].as_str() {
        let message = entry["message"].as_str()?;
        return Some(format!("{head} console.{level}: {message}"));
    }
    let status = entry["status"].as_u64()?;
    let outcome = entry["outcome"].as_str()?;
    let duration_ms = entry["duration_ms"].as_f64()?.round() as u64;
    let id = entry["invocation_id"].as_str()?;
    Some(format!("{head} {status} {outcome} {duration_ms}ms id={id}"))
}

/// The lines of the entries in `console` and `invocations` (JSONL text)
/// that pass `filter`, merged by `ts`, keeping only the `last` ones if set.
pub fn merge(
    console: &str,
    invocations: &str,
    filter: &Filter,
    last: Option<usize>,
) -> Vec<String> {
    let mut entries: Vec<(String, String)> = console
        .lines()
        .chain(invocations.lines())
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|entry| filter.matches(entry))
        .filter_map(|entry| Some((entry["ts"].as_str()?.to_string(), format_entry(&entry)?)))
        .collect();
    // Stable: on a tie, `console` stays first.
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let skip = last.map_or(0, |last| entries.len().saturating_sub(last));
    entries
        .into_iter()
        .skip(skip)
        .map(|(_, line)| line)
        .collect()
}

/// Prints the merged lines of `data`, the `last` ones if set, and with
/// `follow` keeps printing the new ones until writing fails.
pub fn run(
    data: &Path,
    filter: &Filter,
    last: Option<usize>,
    follow: bool,
    out: &mut impl Write,
) -> io::Result<()> {
    let logs = data.join("logs");
    let mut console = Tail::new(logs.join("console.jsonl"));
    let mut invocations = Tail::new(logs.join("invocations.jsonl"));
    let mut last = last;
    loop {
        let lines = merge(&console.read()?, &invocations.read()?, filter, last.take());
        for line in lines {
            writeln!(out, "{line}")?;
        }
        out.flush()?;
        if !follow {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Reads the complete lines appended to a file since the last read.
struct Tail {
    path: PathBuf,
    offset: u64,
    /// Start of a line still being written.
    partial: Vec<u8>,
}

impl Tail {
    fn new(path: PathBuf) -> Tail {
        Tail {
            path,
            offset: 0,
            partial: Vec::new(),
        }
    }

    /// New complete lines; none while the file does not exist. A file that
    /// shrank was replaced, and is read again from the start.
    fn read(&mut self) -> io::Result<String> {
        let mut file = match File::open(&self.path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(String::new()),
            Err(error) => return Err(error),
        };
        if file.metadata()?.len() < self.offset {
            self.offset = 0;
            self.partial.clear();
        }
        file.seek(SeekFrom::Start(self.offset))?;
        self.offset += file.read_to_end(&mut self.partial)? as u64;
        let complete = self
            .partial
            .iter()
            .rposition(|&byte| byte == b'\n')
            .map_or(0, |end| end + 1);
        let rest = self.partial.split_off(complete);
        let lines = std::mem::replace(&mut self.partial, rest);
        Ok(String::from_utf8_lossy(&lines).into_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONSOLE: &str = r#"{"ts":"2026-11-28T10:00:00.100Z","project":"p","function":"f","version":2,"invocation_id":"11111111-1111-4111-8111-111111111111","level":"log","message":"hello"}
{"ts":"2026-11-28T10:00:00.300Z","project":"q","function":"g","version":1,"invocation_id":"22222222-2222-4222-8222-222222222222","level":"warn","message":"other"}"#;
    const INVOCATIONS: &str = r#"{"ts":"2026-11-28T10:00:00.200Z","project":"p","function":"f","version":2,"invocation_id":"11111111-1111-4111-8111-111111111111","status":200,"outcome":"ok","duration_ms":12.6,"cpu_ms":1.5,"memory_bytes":1024}
{"ts":"2026-11-28T10:00:00.400Z","project":"p","function":"h","version":3,"invocation_id":"33333333-3333-4333-8333-333333333333","status":546,"outcome":"cpu_time_exceeded","duration_ms":201.2,"cpu_ms":200.1,"memory_bytes":2048}"#;

    #[test]
    fn formats_and_merges_by_ts() {
        let lines = merge(CONSOLE, INVOCATIONS, &Filter::default(), None);
        assert_eq!(
            lines,
            [
                "2026-11-28T10:00:00.100Z p/f v2 console.log: hello",
                "2026-11-28T10:00:00.200Z p/f v2 200 ok 13ms id=11111111-1111-4111-8111-111111111111",
                "2026-11-28T10:00:00.300Z q/g v1 console.warn: other",
                "2026-11-28T10:00:00.400Z p/h v3 546 cpu_time_exceeded 201ms id=33333333-3333-4333-8333-333333333333",
            ]
        );
        assert_eq!(
            merge(CONSOLE, INVOCATIONS, &Filter::default(), Some(1)).len(),
            1
        );
    }

    #[test]
    fn filters_by_project_and_function() {
        let project = Filter {
            project: Some("p".into()),
            function: None,
        };
        assert_eq!(merge(CONSOLE, INVOCATIONS, &project, None).len(), 3);
        let function = Filter {
            project: Some("p".into()),
            function: Some("h".into()),
        };
        let lines = merge(CONSOLE, INVOCATIONS, &function, None);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains(" p/h v3 546 "), "{lines:?}");
    }
}
