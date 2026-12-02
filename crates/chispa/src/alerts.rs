//! Threshold alerts (vault/CONTRACT.md §9 and D27): every second each rule
//! of the configuration is evaluated, per function, over the invocations
//! that ended within its window. A rule fires once when its value goes
//! above the threshold with at least `min_invocations` in the window, and
//! resolves once it no longer does; each change is a line of
//! `<data>/logs/alerts.jsonl`, written through the `Redactor`.

use std::collections::HashMap;
use std::collections::HashSet;
use std::collections::VecDeque;
use std::path::Path;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;
use std::time::Instant;
use std::time::SystemTime;

use serde::Deserialize;
use serde_json::json;

use crate::redact::JsonlLog;
use crate::redact::Redactor;

#[derive(Debug, Clone, Deserialize)]
pub struct AlertRule {
    pub name: String,
    pub kind: AlertKind,
    pub threshold: f64,
    pub window_ms: u64,
    pub min_invocations: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
pub enum AlertKind {
    /// Share of invocations whose outcome is not `ok`.
    #[serde(rename = "error_rate")]
    ErrorRate,
    /// 95th percentile (nearest rank) of the durations, in ms.
    #[serde(rename = "p95_latency_ms")]
    P95LatencyMs,
}

/// An ended invocation, as the evaluator sees it.
struct Sample {
    at_ms: u64,
    duration_ms: f64,
    error: bool,
}

/// A rule that started or stopped firing for a function.
#[derive(Debug, PartialEq)]
pub struct Transition {
    pub rule: String,
    pub project: String,
    pub function: String,
    pub state: &'static str,
    pub value: f64,
}

type FunctionKey = (String, String);

/// The windows and firing rules of every function, on a clock in ms that
/// the caller supplies.
pub struct Evaluator {
    rules: Vec<AlertRule>,
    samples: HashMap<FunctionKey, VecDeque<Sample>>,
    /// (rule index, function) pairs currently firing.
    firing: HashSet<(usize, FunctionKey)>,
}

impl Evaluator {
    pub fn new(rules: Vec<AlertRule>) -> Evaluator {
        Evaluator {
            rules,
            samples: HashMap::new(),
            firing: HashSet::new(),
        }
    }

    pub fn observe(
        &mut self,
        project: &str,
        function: &str,
        at_ms: u64,
        duration_ms: f64,
        error: bool,
    ) {
        self.samples
            .entry((project.to_string(), function.to_string()))
            .or_default()
            .push_back(Sample {
                at_ms,
                duration_ms,
                error,
            });
    }

    /// Evaluates every rule of every function at `now_ms` and returns the
    /// changes since the previous evaluation.
    pub fn evaluate(&mut self, now_ms: u64) -> Vec<Transition> {
        let longest = self.rules.iter().map(|r| r.window_ms).max().unwrap_or(0);
        let mut transitions = Vec::new();
        for (key, samples) in &mut self.samples {
            while samples.front().is_some_and(|s| s.at_ms + longest < now_ms) {
                samples.pop_front();
            }
            for (index, rule) in self.rules.iter().enumerate() {
                let window: Vec<&Sample> = samples
                    .iter()
                    .filter(|s| s.at_ms + rule.window_ms >= now_ms)
                    .collect();
                let value = rule_value(rule.kind, &window);
                let crossed = window.len() >= rule.min_invocations && value > rule.threshold;
                let id = (index, key.clone());
                let state = match (crossed, self.firing.contains(&id)) {
                    (true, false) => {
                        self.firing.insert(id);
                        "firing"
                    }
                    (false, true) => {
                        self.firing.remove(&id);
                        "resolved"
                    }
                    _ => continue,
                };
                transitions.push(Transition {
                    rule: rule.name.clone(),
                    project: key.0.clone(),
                    function: key.1.clone(),
                    state,
                    value,
                });
            }
        }
        let firing = &self.firing;
        self.samples
            .retain(|key, samples| !samples.is_empty() || firing.iter().any(|(_, k)| k == key));
        transitions
    }
}

fn rule_value(kind: AlertKind, window: &[&Sample]) -> f64 {
    if window.is_empty() {
        return 0.0;
    }
    match kind {
        AlertKind::ErrorRate => {
            window.iter().filter(|s| s.error).count() as f64 / window.len() as f64
        }
        AlertKind::P95LatencyMs => {
            let mut durations: Vec<f64> = window.iter().map(|s| s.duration_ms).collect();
            durations.sort_by(f64::total_cmp);
            let rank = (0.95 * durations.len() as f64).ceil() as usize;
            durations[rank.max(1) - 1]
        }
    }
}

/// The evaluator of a running server and its `alerts.jsonl`.
pub struct Alerts {
    evaluator: Mutex<Evaluator>,
    log: JsonlLog,
    started: Instant,
}

impl Alerts {
    /// Opens `alerts.jsonl` under `logs` and starts the once-per-second
    /// evaluation. Must run inside a tokio runtime.
    pub fn start(
        rules: Vec<AlertRule>,
        logs: &Path,
        redactor: Arc<Redactor>,
    ) -> std::io::Result<Arc<Alerts>> {
        let alerts = Arc::new(Alerts {
            evaluator: Mutex::new(Evaluator::new(rules)),
            log: JsonlLog::open(&logs.join("alerts.jsonl"), redactor)?,
            started: Instant::now(),
        });
        let evaluating = alerts.clone();
        tokio::spawn(async move {
            let mut every = tokio::time::interval(Duration::from_secs(1));
            loop {
                every.tick().await;
                evaluating.evaluate();
            }
        });
        Ok(alerts)
    }

    fn now_ms(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    /// Adds an ended invocation to the window of its function.
    pub fn observe(&self, project: &str, function: &str, duration_ms: f64, outcome: &str) {
        let now = self.now_ms();
        self.evaluator.lock().unwrap().observe(
            project,
            function,
            now,
            duration_ms,
            outcome != "ok",
        );
    }

    fn evaluate(&self) {
        let transitions = self.evaluator.lock().unwrap().evaluate(self.now_ms());
        for t in transitions {
            let line = json!({
                "ts": crate::server::rfc3339(SystemTime::now()),
                "rule": t.rule,
                "project": t.project,
                "function": t.function,
                "state": t.state,
                "value": t.value,
            });
            self.log.append(&t.project, line);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(kind: AlertKind, threshold: f64) -> AlertRule {
        AlertRule {
            name: "r".into(),
            kind,
            threshold,
            window_ms: 5000,
            min_invocations: 4,
        }
    }

    fn states(transitions: Vec<Transition>) -> Vec<&'static str> {
        transitions.into_iter().map(|t| t.state).collect()
    }

    #[test]
    fn error_rate_fires_once_then_resolves() {
        let mut evaluator = Evaluator::new(vec![rule(AlertKind::ErrorRate, 0.5)]);
        for at in 0..3 {
            evaluator.observe("p", "f", at, 1.0, true);
        }
        // Below min_invocations nothing fires.
        assert!(evaluator.evaluate(100).is_empty());
        evaluator.observe("p", "f", 100, 1.0, true);
        let fired = evaluator.evaluate(1000);
        assert_eq!(states(fired), ["firing"]);
        evaluator.observe("p", "f", 1500, 1.0, true);
        // Still above: not repeated.
        assert!(evaluator.evaluate(2000).is_empty());
        // The errors leave the window.
        let resolved = evaluator.evaluate(7000);
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].state, "resolved");
        assert_eq!(resolved[0].function, "f");
        assert!(evaluator.evaluate(8000).is_empty());
    }

    #[test]
    fn p95_latency_fires_on_slow_invocations() {
        let mut evaluator = Evaluator::new(vec![rule(AlertKind::P95LatencyMs, 300.0)]);
        for at in 0..4 {
            evaluator.observe("p", "f", at, 500.0, false);
        }
        let fired = evaluator.evaluate(10);
        assert_eq!(states(fired), ["firing"]);
        for at in 20..120 {
            evaluator.observe("p", "f", at, 5.0, false);
        }
        let resolved = evaluator.evaluate(200);
        assert_eq!(states(resolved), ["resolved"]);
    }
}
