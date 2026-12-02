//! OTLP/HTTP JSON export (vault/CONTRACT.md §9), written by hand without
//! the OpenTelemetry crates (D08): every invocation becomes one `invoke`
//! span (kind SERVER) and one point of the `chispa.invocation` gauge, both
//! with the eight `chispa.*` attributes and the resource
//! `service.name=chispa`.
//!
//! `Exporter::record` only queues; a task sends the queue every second as
//! one `POST {endpoint}/v1/traces` and one `POST {endpoint}/v1/metrics`,
//! and `Exporter::flush` sends what is left when the server stops. Each
//! span and point goes through the `Redactor` with the secrets of its
//! project before it is queued.

use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;
use std::time::SystemTime;

use serde_json::Value;
use serde_json::json;

use crate::redact::Redactor;

/// `SPAN_KIND_SERVER` of the OTLP protobuf enum.
const SPAN_KIND_SERVER: u8 = 2;
/// `STATUS_CODE_OK` and `STATUS_CODE_ERROR`.
const STATUS_OK: u8 = 1;
const STATUS_ERROR: u8 = 2;

/// What is exported of an ended invocation.
pub struct InvocationRecord {
    pub project: String,
    pub function: String,
    pub version: u64,
    pub invocation_id: String,
    pub duration_ms: f64,
    pub cpu_ms: f64,
    pub memory_bytes: u64,
    pub outcome: &'static str,
    pub start: SystemTime,
    pub end: SystemTime,
}

pub struct Exporter {
    endpoint: String,
    redactor: Arc<Redactor>,
    /// Spans and points queued since the last send.
    pending: Mutex<(Vec<Value>, Vec<Value>)>,
    /// Held during a send, so the final flush waits for one in flight.
    sending: tokio::sync::Mutex<()>,
}

impl Exporter {
    /// Starts the exporter and its once-per-second send task. Must run
    /// inside a tokio runtime.
    pub fn start(endpoint: &str, redactor: Arc<Redactor>) -> Arc<Exporter> {
        let exporter = Arc::new(Exporter {
            endpoint: endpoint.trim_end_matches('/').to_string(),
            redactor,
            pending: Mutex::default(),
            sending: tokio::sync::Mutex::new(()),
        });
        let sender = exporter.clone();
        tokio::spawn(async move {
            let mut every = tokio::time::interval(Duration::from_secs(1));
            every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                every.tick().await;
                sender.flush().await;
            }
        });
        exporter
    }

    /// Queues the span and the point of an ended invocation; never blocks
    /// on the network.
    pub fn record(&self, record: &InvocationRecord) {
        let mut span = span_json(record);
        let mut point = point_json(record);
        self.redactor.redact_value(&record.project, &mut span);
        self.redactor.redact_value(&record.project, &mut point);
        let mut pending = self.pending.lock().unwrap();
        pending.0.push(span);
        pending.1.push(point);
    }

    /// Sends everything queued so far.
    pub async fn flush(&self) {
        let _sending = self.sending.lock().await;
        let (spans, points) = std::mem::take(&mut *self.pending.lock().unwrap());
        if spans.is_empty() {
            return;
        }
        let posts = [
            (
                format!("{}/v1/traces", self.endpoint),
                traces_payload(spans),
            ),
            (
                format!("{}/v1/metrics", self.endpoint),
                metrics_payload(points),
            ),
        ];
        let sent = tokio::task::spawn_blocking(move || {
            for (url, payload) in posts {
                match crate::client::request("POST", &url, payload.to_string().as_bytes()) {
                    Ok(response) if response.status == 200 => {}
                    Ok(response) => eprintln!("chispa: otlp {url}: status {}", response.status),
                    Err(error) => eprintln!("chispa: otlp {url}: {error}"),
                }
            }
        })
        .await;
        if let Err(error) = sent {
            eprintln!("chispa: otlp send: {error}");
        }
    }
}

/// The eight `chispa.*` attributes, as OTLP `KeyValue`s: strings as
/// `stringValue`, 64-bit integers as `intValue` strings and the
/// milliseconds as `doubleValue`.
fn attributes(record: &InvocationRecord) -> Value {
    json!([
        string_attribute("chispa.project", &record.project),
        string_attribute("chispa.function", &record.function),
        {"key": "chispa.version", "value": {"intValue": record.version.to_string()}},
        string_attribute("chispa.invocation_id", &record.invocation_id),
        {"key": "chispa.duration_ms", "value": {"doubleValue": record.duration_ms}},
        {"key": "chispa.cpu_ms", "value": {"doubleValue": record.cpu_ms}},
        {"key": "chispa.memory_bytes", "value": {"intValue": record.memory_bytes.to_string()}},
        string_attribute("chispa.outcome", record.outcome),
    ])
}

fn string_attribute(key: &str, value: &str) -> Value {
    json!({"key": key, "value": {"stringValue": value}})
}

/// Nanoseconds since the Unix epoch, as the string OTLP JSON uses for
/// 64-bit integers.
fn unix_nanos(time: SystemTime) -> String {
    time.duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
        .to_string()
}

/// `count` random hex digits (at most 32), from a v4 UUID.
fn random_hex(count: usize) -> String {
    uuid::Uuid::new_v4().simple().to_string()[..count].to_string()
}

/// The `invoke` span of an invocation, with a random trace and span id.
pub fn span_json(record: &InvocationRecord) -> Value {
    let status = if record.outcome == "ok" {
        json!({"code": STATUS_OK})
    } else {
        json!({"code": STATUS_ERROR, "message": record.outcome})
    };
    json!({
        "traceId": random_hex(32),
        "spanId": random_hex(16),
        "name": "invoke",
        "kind": SPAN_KIND_SERVER,
        "startTimeUnixNano": unix_nanos(record.start),
        "endTimeUnixNano": unix_nanos(record.end),
        "attributes": attributes(record),
        "status": status,
    })
}

/// The `chispa.invocation` gauge point of an invocation: its duration.
pub fn point_json(record: &InvocationRecord) -> Value {
    json!({
        "startTimeUnixNano": unix_nanos(record.start),
        "timeUnixNano": unix_nanos(record.end),
        "asDouble": record.duration_ms,
        "attributes": attributes(record),
    })
}

fn resource() -> Value {
    json!({"attributes": [string_attribute("service.name", "chispa")]})
}

/// Body of `POST /v1/traces` (`ExportTraceServiceRequest`).
pub fn traces_payload(spans: Vec<Value>) -> Value {
    json!({"resourceSpans": [{
        "resource": resource(),
        "scopeSpans": [{"scope": {"name": "chispa"}, "spans": spans}],
    }]})
}

/// Body of `POST /v1/metrics` (`ExportMetricsServiceRequest`).
pub fn metrics_payload(points: Vec<Value>) -> Value {
    json!({"resourceMetrics": [{
        "resource": resource(),
        "scopeMetrics": [{"scope": {"name": "chispa"}, "metrics": [{
            "name": "chispa.invocation",
            "unit": "ms",
            "gauge": {"dataPoints": points},
        }]}],
    }]})
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEYS: [&str; 8] = [
        "chispa.project",
        "chispa.function",
        "chispa.version",
        "chispa.invocation_id",
        "chispa.duration_ms",
        "chispa.cpu_ms",
        "chispa.memory_bytes",
        "chispa.outcome",
    ];

    fn record() -> InvocationRecord {
        let start = SystemTime::UNIX_EPOCH + Duration::from_millis(1_700_000_000_000);
        InvocationRecord {
            project: "p".into(),
            function: "f".into(),
            version: 3,
            invocation_id: "id-1".into(),
            duration_ms: 12.5,
            cpu_ms: 1.25,
            memory_bytes: 4096,
            outcome: "cpu_time_exceeded",
            start,
            end: start + Duration::from_micros(12_500),
        }
    }

    fn keys(value: &Value) -> Vec<&str> {
        value["attributes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|kv| kv["key"].as_str().unwrap())
            .collect()
    }

    fn is_hex(text: &str, len: usize) -> bool {
        text.len() == len && text.bytes().all(|b| b.is_ascii_hexdigit())
    }

    #[test]
    fn span_has_the_otlp_shape_and_the_eight_attributes() {
        let payload = traces_payload(vec![span_json(&record())]);
        let resource = &payload["resourceSpans"][0]["resource"]["attributes"][0];
        assert_eq!(resource["key"], "service.name");
        assert_eq!(resource["value"]["stringValue"], "chispa");
        let span = &payload["resourceSpans"][0]["scopeSpans"][0]["spans"][0];
        assert_eq!(span["name"], "invoke");
        assert_eq!(span["kind"], 2);
        assert!(is_hex(span["traceId"].as_str().unwrap(), 32));
        assert!(is_hex(span["spanId"].as_str().unwrap(), 16));
        assert_eq!(span["startTimeUnixNano"], "1700000000000000000");
        assert_eq!(span["endTimeUnixNano"], "1700000000012500000");
        assert_eq!(keys(span), KEYS);
        assert_eq!(span["attributes"][2]["value"]["intValue"], "3");
        assert_eq!(
            span["attributes"][7]["value"]["stringValue"],
            "cpu_time_exceeded"
        );
        assert_eq!(span["status"]["code"], 2);
    }

    #[test]
    fn point_has_the_otlp_shape_and_the_eight_attributes() {
        let payload = metrics_payload(vec![point_json(&record())]);
        let metric = &payload["resourceMetrics"][0]["scopeMetrics"][0]["metrics"][0];
        assert_eq!(metric["name"], "chispa.invocation");
        assert_eq!(metric["unit"], "ms");
        let point = &metric["gauge"]["dataPoints"][0];
        assert_eq!(point["asDouble"], 12.5);
        assert_eq!(point["timeUnixNano"], "1700000000012500000");
        assert_eq!(keys(point), KEYS);
        assert_eq!(point["attributes"][6]["value"]["intValue"], "4096");
    }
}
