use std::collections::BTreeMap;
use std::path::Path;
use std::path::PathBuf;
use std::process::ExitCode;

use chispa::config::Config;
use chispa::config::InspectConfig;
use chispa::logs::Filter;
use clap::Parser;
use clap::Subcommand;
use tokio::signal::unix::SignalKind;
use tokio::signal::unix::signal;

/// Multi-tenant edge functions runtime on V8 isolates and Firecracker microVMs.
#[derive(Parser)]
#[command(name = "chispa", version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Runs the public server and the admin API.
    Serve {
        /// JSON configuration file; every key is optional.
        #[arg(long)]
        config: PathBuf,
        /// Data directory: deployed versions, logs.
        #[arg(long)]
        data: PathBuf,
        /// Address of the DevTools inspector, e.g. 127.0.0.1:9229.
        #[arg(long, requires = "inspect_function")]
        inspect: Option<String>,
        /// Function whose isolate the inspector sessions join, as
        /// <project>/<function>.
        #[arg(long, requires = "inspect")]
        inspect_function: Option<String>,
    },
    /// Uploads a directory as a new version of a function.
    Deploy {
        /// Admin API base URL, e.g. http://127.0.0.1:9701.
        #[arg(long)]
        admin: String,
        #[arg(long)]
        project: String,
        #[arg(long)]
        function: String,
        /// Function directory, with function.json.
        dir: PathBuf,
    },
    /// Manages project secrets.
    Secrets {
        #[command(subcommand)]
        command: SecretsCommand,
    },
    /// Prints the invocations and the console output of the functions.
    Logs {
        /// Data directory of `chispa serve`.
        #[arg(long)]
        data: PathBuf,
        #[arg(long)]
        project: Option<String>,
        #[arg(long)]
        function: Option<String>,
        /// Only the last N lines.
        #[arg(short = 'n', value_name = "N")]
        lines: Option<usize>,
        /// Keeps printing new lines as they are written.
        #[arg(long)]
        follow: bool,
    },
    /// Runs the local Storage and Realtime services.
    Services {
        /// Address to listen on, e.g. 127.0.0.1:9800.
        #[arg(long)]
        listen: String,
        /// Data directory: Storage objects live under <data>/storage/.
        #[arg(long)]
        data: PathBuf,
        /// Key that every Storage and broadcast call must send as
        /// `Authorization: Bearer <key>`.
        #[arg(long)]
        service_key: String,
    },
}

#[derive(Subcommand)]
enum SecretsCommand {
    /// Adds or replaces secrets of a project; prints their names, never
    /// their values.
    Set {
        /// Admin API base URL, e.g. http://127.0.0.1:9701.
        #[arg(long)]
        admin: String,
        #[arg(long)]
        project: String,
        /// One or more NAME=VALUE pairs.
        #[arg(required = true)]
        pairs: Vec<String>,
    },
}

fn main() -> ExitCode {
    let result = match Cli::parse().command {
        Command::Serve {
            config,
            data,
            inspect,
            inspect_function,
        } => serve(&config, &data, inspect.zip(inspect_function)),
        Command::Deploy {
            admin,
            project,
            function,
            dir,
        } => deploy(&admin, &project, &function, &dir),
        Command::Secrets {
            command:
                SecretsCommand::Set {
                    admin,
                    project,
                    pairs,
                },
        } => set_secrets(&admin, &project, &pairs),
        Command::Logs {
            data,
            project,
            function,
            lines,
            follow,
        } => logs(&data, Filter { project, function }, lines, follow),
        Command::Services {
            listen,
            data,
            service_key,
        } => services(&listen, &data, &service_key),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("chispa: {message}");
            ExitCode::FAILURE
        }
    }
}

/// `inspect` is the address of the inspector and its `<project>/<function>`.
fn serve(config: &Path, data: &Path, inspect: Option<(String, String)>) -> Result<(), String> {
    let mut config = Config::load(config)?;
    if let Some((listen, target)) = inspect {
        let (project, function) = target
            .split_once('/')
            .filter(|(p, f)| !p.is_empty() && !f.is_empty() && !f.contains('/'))
            .ok_or_else(|| {
                format!("--inspect-function {target:?}: expected <project>/<function>")
            })?;
        config.inspect = Some(InspectConfig {
            listen,
            project: project.to_string(),
            function: function.to_string(),
        });
    }
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("tokio runtime: {e}"))?;
    runtime.block_on(async {
        let running = chispa::server::start(&config, data)
            .await
            .map_err(|e| format!("serve: {e}"))?;
        let mut terminate =
            signal(SignalKind::terminate()).map_err(|e| format!("signal handler: {e}"))?;
        let mut interrupt =
            signal(SignalKind::interrupt()).map_err(|e| format!("signal handler: {e}"))?;
        let inspect = running
            .inspect
            .map(|addr| format!(" inspect={addr}"))
            .unwrap_or_default();
        println!(
            "chispa listening public={} admin={}{inspect} pid={}",
            running.public,
            running.admin,
            std::process::id()
        );
        // Serves until SIGTERM or SIGINT, then sends the pending OTLP batch.
        tokio::select! {
            _ = terminate.recv() => {}
            _ = interrupt.recv() => {}
        }
        running.shutdown().await;
        Ok::<(), String>(())
    })?;
    // In-flight invocations and their blocking tasks are abandoned.
    runtime.shutdown_background();
    Ok(())
}

fn services(listen: &str, data: &Path, service_key: &str) -> Result<(), String> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("tokio runtime: {e}"))?;
    runtime.block_on(async {
        let addr = chispa::services::start(listen, data, service_key)
            .await
            .map_err(|e| format!("services: {e}"))?;
        let mut terminate =
            signal(SignalKind::terminate()).map_err(|e| format!("signal handler: {e}"))?;
        let mut interrupt =
            signal(SignalKind::interrupt()).map_err(|e| format!("signal handler: {e}"))?;
        println!("chispa services listening {addr}");
        tokio::select! {
            _ = terminate.recv() => {}
            _ = interrupt.recv() => {}
        }
        Ok::<(), String>(())
    })?;
    runtime.shutdown_background();
    Ok(())
}

fn logs(data: &Path, filter: Filter, lines: Option<usize>, follow: bool) -> Result<(), String> {
    let mut out = std::io::stdout().lock();
    match chispa::logs::run(data, &filter, lines, follow, &mut out) {
        // The reader went away, e.g. `| head`.
        Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
        result => result.map_err(|e| format!("logs {}: {e}", data.display())),
    }
}

fn deploy(admin: &str, project: &str, function: &str, dir: &Path) -> Result<(), String> {
    let mut files = BTreeMap::new();
    collect_files(dir, dir, &mut files)?;
    let body = serde_json::json!({ "files": files }).to_string();
    let url = format!(
        "{}/_chispa/v1/projects/{project}/functions/{function}",
        admin.trim_end_matches('/')
    );
    let response = chispa::client::request("PUT", &url, body.as_bytes())
        .map_err(|e| format!("deploy to {url}: {e}"))?;
    let reply: serde_json::Value = serde_json::from_slice(&response.body).unwrap_or_default();
    match (response.status, reply["version"].as_u64()) {
        (200, Some(version)) => {
            println!("deployed {project}/{function} v{version}");
            Ok(())
        }
        (status, _) => Err(format!(
            "deploy failed with {status}: {}",
            String::from_utf8_lossy(&response.body)
        )),
    }
}

fn set_secrets(admin: &str, project: &str, pairs: &[String]) -> Result<(), String> {
    let mut secrets = BTreeMap::new();
    for pair in pairs {
        // The argument is not echoed: it may be a value.
        let (name, value) = pair
            .split_once('=')
            .ok_or("expected NAME=VALUE: an argument has no '='")?;
        secrets.insert(name.to_string(), value.to_string());
    }
    let body = serde_json::to_string(&secrets).map_err(|e| e.to_string())?;
    let url = format!(
        "{}/_chispa/v1/projects/{project}/secrets",
        admin.trim_end_matches('/')
    );
    let response = chispa::client::request("PUT", &url, body.as_bytes())
        .map_err(|e| format!("secrets to {url}: {e}"))?;
    if response.status != 204 {
        return Err(format!(
            "secrets set failed with {}: {}",
            response.status,
            String::from_utf8_lossy(&response.body)
        ));
    }
    let names: Vec<&str> = secrets.keys().map(String::as_str).collect();
    println!("secrets set {project}: {}", names.join(","));
    Ok(())
}

/// Reads every file under `dir` into `files`, keyed by its `/`-separated
/// path relative to `root`.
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
