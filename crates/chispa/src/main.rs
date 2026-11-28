use clap::Parser;

/// Multi-tenant edge functions runtime on V8 isolates and Firecracker microVMs.
#[derive(Parser)]
#[command(name = "chispa", version)]
struct Cli {}

fn main() {
    Cli::parse();
}
