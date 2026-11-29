//! Builds the base snapshot (deno_webidl, deno_web and the chispa bootstrap)
//! as `CHISPA_SNAPSHOT.bin` in `OUT_DIR`, plus `residual_lazy.rs`: the
//! sources of `lazy_loaded_*` files that the snapshot did not consume and
//! that a runtime created from it must still be able to load.

use std::fmt::Write as _;
use std::path::PathBuf;

use deno_core::ExtensionFileSourceCode;
use deno_core::snapshot::CreateSnapshotOptions;
use deno_core::snapshot::create_snapshot;

// Only the ops and JS matter here; the host-side types go unused.
#[allow(dead_code)]
#[path = "src/extension.rs"]
mod extension;

fn main() {
    let out_dir = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));

    let extensions = extension::extensions();
    let mut lazy_js = Vec::new();
    let mut lazy_esm = Vec::new();
    for ext in &extensions {
        lazy_js.extend(ext.lazy_loaded_js_files.iter().map(lazy_source));
        lazy_esm.extend(ext.lazy_loaded_esm_files.iter().map(lazy_source));
    }

    let output = create_snapshot(
        CreateSnapshotOptions {
            cargo_manifest_dir: env!("CARGO_MANIFEST_DIR"),
            startup_snapshot: None,
            skip_op_registration: false,
            extensions,
            extension_transpiler: None,
            with_runtime_cb: None,
        },
        None,
    )
    .expect("create chispa snapshot");

    std::fs::write(out_dir.join("CHISPA_SNAPSHOT.bin"), &output.output)
        .expect("write CHISPA_SNAPSHOT.bin");

    let consumed = &output.consumed_lazy_specifiers;
    let mut table = String::new();
    for (name, sources) in [
        ("RESIDUAL_LAZY_JS", &mut lazy_js),
        ("RESIDUAL_LAZY_ESM", &mut lazy_esm),
    ] {
        // deno_core looks residual sources up by binary search.
        sources.retain(|(specifier, _)| !consumed.iter().any(|c| c == specifier));
        sources.sort();
        writeln!(table, "pub static {name}: &[(&str, &str)] = &[").unwrap();
        for (specifier, path) in sources.iter() {
            writeln!(table, "    ({specifier:?}, include_str!({path:?})),").unwrap();
        }
        writeln!(table, "];").unwrap();
    }
    std::fs::write(out_dir.join("residual_lazy.rs"), table).expect("write residual_lazy.rs");

    for path in &output.files_loaded_during_snapshot {
        println!("cargo:rerun-if-changed={}", path.display());
    }
    println!("cargo:rerun-if-changed=src/extension.rs");
}

/// Specifier and on-disk path of a `lazy_loaded_*` file.
fn lazy_source(file: &deno_core::ExtensionFileSource) -> (String, String) {
    let ExtensionFileSourceCode::LoadedFromFsDuringSnapshot(path) = &file.code else {
        panic!("{} is not loaded from disk", file.specifier);
    };
    (file.specifier.to_string(), path.to_string())
}
