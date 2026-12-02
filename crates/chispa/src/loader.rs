//! Module loader of a function: it only resolves relative specifiers that
//! stay inside the directory of the bound function version, and transpiles
//! TypeScript with deno_ast. Any other specifier fails.
//!
//! Modules are named by a stable URL, `file:///<project>/<function>/<path>`,
//! not by their path on disk: the same for every version, so a DevTools
//! breakpoint set by URL (`Debugger.setBreakpointByUrl`) holds across
//! isolates, and stack traces do not show the data directory. The loader
//! maps that URL back to the version directory.
//!
//! Static imports and dynamic `import()` both go through `resolve` (deno_core
//! passes `ResolutionKind::DynamicImport` for the latter), so a rejected
//! `import()` rejects its promise with the same `TypeError`. `ext:`
//! specifiers never reach a user module: deno_core refuses them unless the
//! referrer is internal.

use std::borrow::Cow;
use std::cell::RefCell;
use std::path::Path;
use std::path::PathBuf;

use deno_ast::MediaType;
use deno_ast::ParseParams;
use deno_core::ModuleLoadOptions;
use deno_core::ModuleLoadReferrer;
use deno_core::ModuleLoadResponse;
use deno_core::ModuleLoader;
use deno_core::ModuleResolveResponse;
use deno_core::ModuleSource;
use deno_core::ModuleSourceCode;
use deno_core::ModuleSpecifier;
use deno_core::ModuleType;
use deno_core::RequestedModuleType;
use deno_core::ResolutionKind;
use deno_core::error::ModuleLoaderError;
use deno_error::JsErrorBox;

/// Loader shared by a runtime and its isolate. It starts unbound (isolates
/// are created before they are bound to a function) and is bound once.
#[derive(Default)]
pub struct FunctionLoader {
    bound: RefCell<Option<Bound>>,
}

#[derive(Clone)]
struct Bound {
    /// Canonical directory of the function version.
    root: PathBuf,
    /// `/<project>/<function>`: path of the module URLs.
    base: PathBuf,
}

/// URL of the module at `path` of function `project/function`.
pub fn module_url(project: &str, function: &str, path: &str) -> String {
    format!("file:///{project}/{function}/{path}")
}

impl FunctionLoader {
    /// Binds the loader to the canonical directory of a version of
    /// `project/function`.
    pub fn bind(&self, root: PathBuf, project: &str, function: &str) {
        let base = PathBuf::from(format!("/{project}/{function}"));
        *self.bound.borrow_mut() = Some(Bound { root, base });
    }

    fn bound(&self) -> Result<Bound, ModuleLoaderError> {
        self.bound
            .borrow()
            .clone()
            .ok_or_else(|| JsErrorBox::generic("isolate is not bound to a function"))
    }

    /// Returns the URL path of `specifier` if it is a `file:` URL inside
    /// `root`, comparing lexically normalized paths.
    fn path_inside(root: &Path, specifier: &ModuleSpecifier) -> Option<PathBuf> {
        let path = specifier.to_file_path().ok()?;
        let path = deno_core::normalize_path(Cow::Owned(path)).into_owned();
        path.starts_with(root).then_some(path)
    }
}

fn denied(specifier: &str) -> ModuleLoaderError {
    JsErrorBox::type_error(format!(
        "Import of \"{specifier}\" is not allowed: only relative imports inside the function are"
    ))
}

impl ModuleLoader for FunctionLoader {
    fn resolve(
        &self,
        specifier: &str,
        referrer: &str,
        kind: ResolutionKind,
    ) -> ModuleResolveResponse {
        let base = self.bound()?.base;
        let resolved = if kind == ResolutionKind::MainModule {
            ModuleSpecifier::parse(specifier).map_err(|_| denied(specifier))?
        } else {
            let relative = specifier.starts_with("./") || specifier.starts_with("../");
            let referrer = ModuleSpecifier::parse(referrer).map_err(|_| denied(specifier))?;
            if !relative || Self::path_inside(&base, &referrer).is_none() {
                return Err(denied(specifier));
            }
            referrer.join(specifier).map_err(|_| denied(specifier))?
        };
        match Self::path_inside(&base, &resolved) {
            Some(path) => ModuleSpecifier::from_file_path(path).map_err(|_| denied(specifier)),
            None => Err(denied(specifier)),
        }
    }

    fn load(
        &self,
        specifier: &ModuleSpecifier,
        _referrer: Option<&ModuleLoadReferrer>,
        options: ModuleLoadOptions,
    ) -> ModuleLoadResponse {
        let text = options.requested_module_type == RequestedModuleType::Text;
        ModuleLoadResponse::Sync(self.load_sync(specifier, text))
    }
}

impl FunctionLoader {
    fn load_sync(
        &self,
        specifier: &ModuleSpecifier,
        text: bool,
    ) -> Result<ModuleSource, ModuleLoaderError> {
        let Bound { root, base } = self.bound()?;
        let path = Self::path_inside(&base, specifier).ok_or_else(|| denied(specifier.as_str()))?;
        let relative = path
            .strip_prefix(&base)
            .expect("path_inside checked the prefix");
        // Symlinks must not lead out of the function directory either.
        let real = root
            .join(relative)
            .canonicalize()
            .map_err(JsErrorBox::from_err)?;
        if !real.starts_with(&root) {
            return Err(denied(specifier.as_str()));
        }
        let code = std::fs::read_to_string(&real).map_err(JsErrorBox::from_err)?;

        let media_type = MediaType::from_path(&path);
        let (module_type, code) = match media_type {
            _ if text => (ModuleType::Text, code),
            MediaType::JavaScript | MediaType::Mjs => (ModuleType::JavaScript, code),
            MediaType::TypeScript | MediaType::Mts => (
                ModuleType::JavaScript,
                transpile(specifier, code, media_type)?,
            ),
            MediaType::Json => (ModuleType::Json, code),
            _ => {
                return Err(JsErrorBox::type_error(format!(
                    "Unsupported module type: {specifier}"
                )));
            }
        };
        Ok(ModuleSource::new(
            module_type,
            ModuleSourceCode::String(code.into()),
            specifier,
            None,
        ))
    }
}

fn transpile(
    specifier: &ModuleSpecifier,
    code: String,
    media_type: MediaType,
) -> Result<String, ModuleLoaderError> {
    let parsed = deno_ast::parse_module(ParseParams {
        specifier: specifier.clone(),
        text: code.into(),
        media_type,
        capture_tokens: false,
        scope_analysis: false,
        maybe_syntax: None,
    })
    .map_err(JsErrorBox::from_err)?;
    let emitted = parsed
        .transpile(
            &deno_ast::TranspileOptions {
                imports_not_used_as_values: deno_ast::ImportsNotUsedAsValues::Remove,
                ..Default::default()
            },
            &deno_ast::TranspileModuleOptions::default(),
            &deno_ast::EmitOptions {
                source_map: deno_ast::SourceMapOption::Inline,
                inline_sources: true,
                ..Default::default()
            },
        )
        .map_err(JsErrorBox::from_err)?;
    Ok(emitted.into_source().text)
}
