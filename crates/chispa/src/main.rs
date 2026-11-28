use std::collections::BTreeMap;
use std::path::Path;
use std::path::PathBuf;
use std::process::ExitCode;

use chispa::config::Config;
use clap::Parser;
use clap::Subcommand;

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
}

fn main() -> ExitCode {
    let result = match Cli::parse().command {
        Command::Serve { config, data } => serve(&config, &data),
        Command::Deploy {
            admin,
            project,
            function,
            dir,
        } => deploy(&admin, &project, &function, &dir),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("chispa: {message}");
            ExitCode::FAILURE
        }
    }
}

fn serve(config: &Path, data: &Path) -> Result<(), String> {
    let config = Config::load(config)?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("tokio runtime: {e}"))?;
    runtime.block_on(async {
        let running = chispa::server::start(&config, data)
            .await
            .map_err(|e| format!("serve: {e}"))?;
        println!(
            "chispa listening public={} admin={} pid={}",
            running.public,
            running.admin,
            std::process::id()
        );
        // Serves until the process is stopped.
        std::future::pending::<Result<(), String>>().await
    })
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
