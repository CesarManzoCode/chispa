//! Version store on disk (vault/CONTRACT.md §7 and §14): every deploy is an
//! immutable directory `versions/<n>/`, `current` holds the live number, and
//! each function has an atomic pointer to its live version.
//!
//! A version counts its invocations in flight. Once replaced it admits no
//! more, and when its count reaches zero it is drained: its isolates are
//! destroyed (vault/CONTRACT.md §7).

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::io;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::RwLock;

use arc_swap::ArcSwap;
use serde::Deserialize;
use tokio::sync::Semaphore;

use crate::limits::Limits;

/// One immutable deployed version of a function.
#[derive(Debug)]
pub struct Version {
    pub project: String,
    pub function: String,
    pub number: u64,
    /// Canonical path of `versions/<n>/`.
    pub dir: PathBuf,
    pub entrypoint: String,
    pub env: HashMap<String, String>,
    pub limits: Limits,
    /// `schedule.interval_ms` of `function.json`, if scheduled.
    pub schedule_ms: Option<u64>,
    /// Requests need a valid JWT (src/auth.rs).
    pub verify_jwt: bool,
    /// `host:port` destinations that `fetch` may reach.
    pub egress: Arc<[String]>,
    pub tier: Tier,
    drain: Mutex<Drain>,
}

/// `tier` of `function.json`: where the function runs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tier {
    #[default]
    Isolate,
    /// Inside a Firecracker microVM (src/microvm.rs).
    Microvm,
}

/// Invocations in flight of a version and whether it was replaced.
#[derive(Debug, Default)]
struct Drain {
    in_flight: usize,
    replaced: bool,
}

/// `(project, function, version)`: the triple an isolate is bound to.
pub type VersionKey = (String, String, u64);

impl Version {
    pub fn key(&self) -> VersionKey {
        (self.project.clone(), self.function.clone(), self.number)
    }

    /// Admits one invocation; false once the version was replaced.
    pub fn enter(&self) -> bool {
        let mut drain = self.drain.lock().unwrap();
        if drain.replaced {
            return false;
        }
        drain.in_flight += 1;
        true
    }

    /// Ends one admitted invocation; true if it was the last one of a
    /// replaced version, which is drained from now on.
    pub fn leave(&self) -> bool {
        let mut drain = self.drain.lock().unwrap();
        drain.in_flight -= 1;
        drain.replaced && drain.in_flight == 0
    }

    /// Replaced, with nothing in flight: its isolates must not be kept.
    pub fn drained(&self) -> bool {
        let drain = self.drain.lock().unwrap();
        drain.replaced && drain.in_flight == 0
    }

    /// Marks the version as replaced; true if nothing is in flight, so it
    /// is drained already.
    fn retire(&self) -> bool {
        let mut drain = self.drain.lock().unwrap();
        drain.replaced = true;
        drain.in_flight == 0
    }
}

/// The fields of `function.json` used so far.
#[derive(Deserialize)]
struct Manifest {
    entrypoint: String,
    #[serde(default)]
    env: HashMap<String, String>,
    #[serde(default)]
    limits: Limits,
    #[serde(default)]
    schedule: Option<Schedule>,
    #[serde(default)]
    verify_jwt: bool,
    #[serde(default)]
    egress: Vec<String>,
    #[serde(default)]
    tier: Tier,
}

/// `schedule` of `function.json`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Schedule {
    interval_ms: u64,
}

/// Shortest `schedule.interval_ms` accepted (vault/CONTRACT.md §2).
pub const MIN_INTERVAL_MS: u64 = 100;

/// A deployed function: its live version and the permits that cap how many
/// of its invocations run at once (`max_isolates_per_function`); the rest
/// wait in FIFO order.
pub struct Function {
    pub current: ArcSwap<Version>,
    pub permits: Arc<Semaphore>,
}

pub struct Store {
    data: PathBuf,
    max_isolates: usize,
    functions: RwLock<HashMap<(String, String), Arc<Function>>>,
    deploys: tokio::sync::Mutex<()>,
}

impl Store {
    /// Opens the store under `data` and loads every function that has a
    /// `current` version.
    pub fn open(data: &Path, max_isolates: usize) -> io::Result<Store> {
        let store = Store {
            data: data.to_path_buf(),
            max_isolates,
            functions: RwLock::default(),
            deploys: tokio::sync::Mutex::default(),
        };
        let projects = data.join("projects");
        if !projects.is_dir() {
            return Ok(store);
        }
        for project in std::fs::read_dir(&projects)? {
            let project = project?.file_name().to_string_lossy().into_owned();
            let functions = projects.join(&project).join("functions");
            if !functions.is_dir() {
                continue;
            }
            for function in std::fs::read_dir(&functions)? {
                let function = function?.file_name().to_string_lossy().into_owned();
                let dir = functions.join(&function);
                let current = match std::fs::read_to_string(dir.join("current")) {
                    Ok(text) => text,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                    Err(e) => return Err(e),
                };
                let number = current
                    .trim()
                    .parse::<u64>()
                    .map_err(|e| invalid(format!("{}/current: {e}", dir.display())))?;
                let version = load_version(&project, &function, number, &dir)?;
                store.install(version);
            }
        }
        Ok(store)
    }

    /// The function deployed at `project/function`, if any.
    pub fn get(&self, project: &str, function: &str) -> Option<Arc<Function>> {
        let functions = self.functions.read().unwrap();
        functions
            .get(&(project.to_string(), function.to_string()))
            .cloned()
    }

    /// `(project, function)` of every deployed function.
    pub fn names(&self) -> Vec<(String, String)> {
        self.functions.read().unwrap().keys().cloned().collect()
    }

    /// Writes `files` as version `n+1` of `project/function`, makes it the
    /// live version and returns `n+1`, plus the version it replaced if that
    /// one had nothing in flight and is drained already. Deploys run one at
    /// a time, so the numbers of a function are consecutive.
    pub async fn deploy(
        &self,
        project: &str,
        function: &str,
        files: BTreeMap<String, String>,
    ) -> Result<(u64, Option<Arc<Version>>), String> {
        check_name("project", project)?;
        check_name("function", function)?;
        for path in files.keys() {
            check_path(path)?;
        }
        let manifest = files
            .get("function.json")
            .ok_or("function.json is missing")?;
        let manifest: Manifest =
            serde_json::from_str(manifest).map_err(|e| format!("function.json: {e}"))?;
        check_path(&manifest.entrypoint).map_err(|e| format!("entrypoint: {e}"))?;
        manifest.limits.check()?;
        if manifest
            .schedule
            .as_ref()
            .is_some_and(|s| s.interval_ms < MIN_INTERVAL_MS)
        {
            return Err(format!(
                "schedule.interval_ms must be at least {MIN_INTERVAL_MS}"
            ));
        }
        for entry in &manifest.egress {
            check_egress(entry)?;
        }
        if !files.contains_key(&manifest.entrypoint) {
            return Err(format!("entrypoint {:?} is missing", manifest.entrypoint));
        }

        let _deploy = self.deploys.lock().await;
        let dir = self
            .data
            .join("projects")
            .join(project)
            .join("functions")
            .join(function);
        let number = write_version(&dir, &files).map_err(|e| format!("write version: {e}"))?;
        let version = load_version(project, function, number, &dir)
            .map_err(|e| format!("load version {number}: {e}"))?;
        let drained = self.install(version).filter(|old| old.retire());
        Ok((number, drained))
    }

    /// Makes `version` the live one of its function and returns the one it
    /// replaced, if any.
    fn install(&self, version: Version) -> Option<Arc<Version>> {
        let key = (version.project.clone(), version.function.clone());
        let mut functions = self.functions.write().unwrap();
        match functions.get(&key) {
            Some(function) => Some(function.current.swap(Arc::new(version))),
            None => {
                let function = Function {
                    current: ArcSwap::from_pointee(version),
                    permits: Arc::new(Semaphore::new(self.max_isolates)),
                };
                functions.insert(key, Arc::new(function));
                None
            }
        }
    }
}

fn invalid(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// Writes the next version under `dir` (staged, then renamed into place),
/// points `current` at it and returns its number.
fn write_version(dir: &Path, files: &BTreeMap<String, String>) -> io::Result<u64> {
    let versions = dir.join("versions");
    std::fs::create_dir_all(&versions)?;
    let mut last = 0;
    for entry in std::fs::read_dir(&versions)? {
        if let Ok(n) = entry?.file_name().to_string_lossy().parse::<u64>() {
            last = last.max(n);
        }
    }
    let number = last + 1;

    let staging = versions.join(format!(".staging-{number}"));
    if staging.exists() {
        std::fs::remove_dir_all(&staging)?;
    }
    for (path, content) in files {
        let target = staging.join(path);
        std::fs::create_dir_all(target.parent().unwrap())?;
        std::fs::write(target, content)?;
    }
    std::fs::rename(&staging, versions.join(number.to_string()))?;

    let current = dir.join(".current.tmp");
    std::fs::write(&current, format!("{number}\n"))?;
    std::fs::rename(current, dir.join("current"))?;
    Ok(number)
}

fn load_version(project: &str, function: &str, number: u64, dir: &Path) -> io::Result<Version> {
    let version_dir = dir
        .join("versions")
        .join(number.to_string())
        .canonicalize()?;
    let manifest_path = version_dir.join("function.json");
    let manifest: Manifest = serde_json::from_str(&std::fs::read_to_string(&manifest_path)?)
        .map_err(|e| invalid(format!("{}: {e}", manifest_path.display())))?;
    Ok(Version {
        project: project.to_string(),
        function: function.to_string(),
        number,
        dir: version_dir,
        entrypoint: manifest.entrypoint,
        env: manifest.env,
        limits: manifest.limits,
        schedule_ms: manifest.schedule.map(|s| s.interval_ms),
        verify_jwt: manifest.verify_jwt,
        egress: manifest.egress.into(),
        tier: manifest.tier,
        drain: Mutex::default(),
    })
}

/// Every file under `root` as text, keyed by its `/`-separated path
/// relative to `root`: the `files` of a deploy.
pub fn read_files(root: &Path) -> Result<BTreeMap<String, String>, String> {
    let mut files = BTreeMap::new();
    collect_files(root, root, &mut files)?;
    Ok(files)
}

fn collect_files(
    root: &Path,
    dir: &Path,
    files: &mut BTreeMap<String, String>,
) -> Result<(), String> {
    let entries = std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    for entry in entries {
        let path = entry.map_err(|e| format!("{}: {e}", dir.display()))?.path();
        if path.is_dir() {
            collect_files(root, &path, files)?;
            continue;
        }
        let relative = path.strip_prefix(root).unwrap();
        let key = relative
            .components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/");
        let content =
            std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        files.insert(key, content);
    }
    Ok(())
}

/// Project and function names: 1 to 64 of `[A-Za-z0-9_-]`.
pub(crate) fn check_name(kind: &str, name: &str) -> Result<(), String> {
    let valid = !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    if valid {
        Ok(())
    } else {
        Err(format!("invalid {kind} name {name:?}"))
    }
}

/// `egress` entries: `host:port`, with a port from 1 to 65535.
fn check_egress(entry: &str) -> Result<(), String> {
    let valid = entry.rsplit_once(':').is_some_and(|(host, port)| {
        !host.is_empty()
            && !host.contains(['/', '@', ' '])
            && port.parse::<u16>().is_ok_and(|p| p > 0)
    });
    if valid {
        Ok(())
    } else {
        Err(format!(
            "invalid egress entry {entry:?}: expected host:port"
        ))
    }
}

/// File paths of a deploy: relative, `/`-separated, without empty, `.` or
/// `..` segments.
fn check_path(path: &str) -> Result<(), String> {
    let valid = !path.is_empty()
        && !path.contains(['\\', '\0'])
        && path
            .split('/')
            .all(|segment| !segment.is_empty() && segment != "." && segment != "..");
    if valid {
        Ok(())
    } else {
        Err(format!("invalid file path {path:?}"))
    }
}
