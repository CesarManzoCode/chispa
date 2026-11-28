//! chispa: a multi-tenant edge functions runtime. This crate holds the
//! isolate tier: V8 isolates on deno_core, created from a base snapshot and
//! bound to one function version each, the per-invocation limits that
//! terminate them, the worker threads that own them, the version store and
//! the public and admin HTTP servers.

pub mod client;
pub mod config;
pub mod extension;
pub mod isolate;
pub mod limits;
pub mod loader;
pub mod server;
pub mod store;
pub mod worker;
