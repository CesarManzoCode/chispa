//! Project secrets (vault/CONTRACT.md §5): `<data>/projects/<p>/secrets.json`
//! with mode 0600, the only file that may hold their values. A `PUT` adds or
//! replaces the given names and keeps the others.
//!
//! Each change gets a new generation number, so a worker can tell whether an
//! isolate was bound with the secrets that are current now.

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::io;
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::RwLock;

/// Secrets of one project at one point in time.
#[derive(Debug, Default)]
pub struct ProjectSecrets {
    /// 0 for a project that never had secrets.
    pub generation: u64,
    pub values: BTreeMap<String, String>,
}

pub struct Secrets {
    data: PathBuf,
    projects: RwLock<HashMap<String, Arc<ProjectSecrets>>>,
    /// Serializes writers and holds the last generation handed out.
    last_generation: Mutex<u64>,
}

impl Secrets {
    /// Loads every `projects/*/secrets.json` under `data`.
    pub fn open(data: &Path) -> io::Result<Secrets> {
        let mut projects = HashMap::new();
        let mut generation = 0;
        let root = data.join("projects");
        if root.is_dir() {
            for entry in std::fs::read_dir(&root)? {
                let project = entry?.file_name().to_string_lossy().into_owned();
                let path = root.join(&project).join("secrets.json");
                let text = match std::fs::read_to_string(&path) {
                    Ok(text) => text,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                    Err(e) => return Err(e),
                };
                let values = serde_json::from_str(&text).map_err(|e| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("{}: {e}", path.display()),
                    )
                })?;
                generation += 1;
                projects.insert(project, Arc::new(ProjectSecrets { generation, values }));
            }
        }
        Ok(Secrets {
            data: data.to_path_buf(),
            projects: RwLock::new(projects),
            last_generation: Mutex::new(generation),
        })
    }

    /// Current secrets of `project` (empty, generation 0, if it has none).
    pub fn get(&self, project: &str) -> Arc<ProjectSecrets> {
        self.projects
            .read()
            .unwrap()
            .get(project)
            .cloned()
            .unwrap_or_default()
    }

    /// Adds or replaces `values` in the secrets of `project` and writes the
    /// file before making them current.
    pub fn set(&self, project: &str, values: BTreeMap<String, String>) -> Result<(), String> {
        for name in values.keys() {
            check_secret_name(name)?;
        }
        let mut last_generation = self.last_generation.lock().unwrap();
        let mut merged = self.get(project).values.clone();
        merged.extend(values);
        let dir = self.data.join("projects").join(project);
        write_private(&dir, &merged).map_err(|e| format!("write secrets: {e}"))?;
        *last_generation += 1;
        let secrets = ProjectSecrets {
            generation: *last_generation,
            values: merged,
        };
        self.projects
            .write()
            .unwrap()
            .insert(project.to_string(), Arc::new(secrets));
        Ok(())
    }
}

/// Writes `secrets.json` under `dir` through a temporary file created with
/// mode 0600, so the values never sit in a file readable by others.
fn write_private(dir: &Path, values: &BTreeMap<String, String>) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let staging = dir.join(".secrets.json.tmp");
    match std::fs::remove_file(&staging) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let mut file = std::fs::File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&staging)?;
    file.write_all(serde_json::to_string(values)?.as_bytes())?;
    file.sync_all()?;
    std::fs::rename(staging, dir.join("secrets.json"))
}

/// Secret names: 1 to 128 of `[A-Za-z0-9_]`, not starting with a digit.
fn check_secret_name(name: &str) -> Result<(), String> {
    let valid = !name.is_empty()
        && name.len() <= 128
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    if valid {
        Ok(())
    } else {
        Err(format!("invalid secret name {name:?}"))
    }
}
