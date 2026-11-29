//! chispa: a multi-tenant edge functions runtime. This crate holds the
//! isolate tier: V8 isolates on deno_core, created from a base snapshot and
//! bound to one function version each, the blank and warm pools that keep
//! them, the per-invocation limits that terminate them, the worker threads
//! that own them, the version store, the project secrets and the redaction
//! of logs, the custom routes and scheduled functions of each project, and
//! the public and admin HTTP servers, the OTLP export and threshold
//! alerts of every invocation, outbound `fetch`, JWT verification,
//! `Chispa.pg`, the local Storage and Realtime of `chispa services`, the
//! DevTools inspector and `chispa logs`. The microvm tier runs the same
//! functions in Firecracker microVMs: their rootfs, the agent inside them
//! and the host side that boots them and relays invocations over vsock.

pub mod alerts;
pub mod auth;
pub mod client;
pub mod config;
pub mod extension;
pub mod fetch;
pub mod guest;
pub mod image;
pub mod inspector;
pub mod isolate;
pub mod limits;
pub mod loader;
pub mod logs;
pub mod microvm;
pub mod pg;
pub mod pool;
pub mod redact;
pub mod routes;
pub mod schedule;
pub mod secrets;
pub mod server;
pub mod services;
pub mod store;
pub mod telemetry;
pub mod worker;
