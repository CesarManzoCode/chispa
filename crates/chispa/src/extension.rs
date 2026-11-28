//! The `chispa` deno_core extension: the ops behind `Deno.serve`,
//! `Deno.env.get` and `console`, the bootstrap JS, and the extension list shared by the
//! snapshot built in `build.rs` and every runtime created from it.
//!
//! `build.rs` includes this file with `#[path]`, so it may only depend on
//! crates that are also build-dependencies.

use std::collections::HashMap;
use std::sync::Arc;

use deno_core::Extension;
use deno_core::OpState;
use deno_core::op2;
use deno_core::v8;

/// Environment visible to `Deno.env.get`, handed over by the host when the
/// isolate is bound to a function.
#[derive(Default)]
pub struct FunctionEnv(pub HashMap<String, String>);

/// Handler registered by `Deno.serve`, plus how many times it was called.
#[derive(Default)]
pub struct ServeState {
    pub handler: Option<v8::Global<v8::Function>>,
    pub calls: u32,
}

/// Where `console` output goes: called with the level (`debug`, `log`,
/// `info`, `warn` or `error`) and the message. The worker installs one per
/// invocation; without it the output is dropped.
pub struct ConsoleSink(pub Box<ConsoleFn>);

/// Callback behind [`ConsoleSink`]: `(level, message)`.
pub type ConsoleFn = dyn Fn(&str, &str);

/// Names with this prefix are reserved for the host and never exposed.
pub const RESERVED_ENV_PREFIX: &str = "CHISPA_";

#[op2]
fn op_chispa_serve(state: &mut OpState, #[scoped] handler: v8::Global<v8::Function>) {
    let serve = state.borrow_mut::<ServeState>();
    serve.calls += 1;
    if serve.handler.is_none() {
        serve.handler = Some(handler);
    }
}

#[op2]
#[string]
fn op_chispa_env_get(state: &mut OpState, #[string] name: String) -> Option<String> {
    if name.starts_with(RESERVED_ENV_PREFIX) {
        return None;
    }
    state
        .try_borrow::<FunctionEnv>()
        .and_then(|env| env.0.get(&name).cloned())
}

#[op2(fast)]
fn op_chispa_console(state: &mut OpState, #[string] level: String, #[string] message: String) {
    if let Some(sink) = state.try_borrow::<ConsoleSink>() {
        (sink.0)(&level, message.strip_suffix('\n').unwrap_or(&message));
    }
}

deno_core::extension!(
    chispa,
    deps = [deno_webidl, deno_web],
    ops = [op_chispa_serve, op_chispa_env_get, op_chispa_console],
    esm_entry_point = "ext:chispa/bootstrap.js",
    esm = [dir "src/js", "bootstrap.js"],
    state = |state| {
        state.put(ServeState::default());
    },
);

/// Extensions of every chispa runtime, in snapshot order.
pub fn extensions() -> Vec<Extension> {
    vec![
        deno_webidl::deno_webidl::init(),
        deno_web::deno_web::init(
            Arc::new(deno_web::BlobStore::default()),
            None,
            false,
            deno_web::InMemoryBroadcastChannel::default(),
        ),
        chispa::init(),
    ]
}
