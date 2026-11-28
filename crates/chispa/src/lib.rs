//! chispa: a multi-tenant edge functions runtime. This crate holds the
//! isolate tier: V8 isolates on deno_core, created from a base snapshot and
//! bound to one function version each.

pub mod extension;
pub mod isolate;
pub mod loader;
