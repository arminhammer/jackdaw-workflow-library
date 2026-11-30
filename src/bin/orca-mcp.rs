//! `orca-mcp`: an MCP server (stdio) that slices with the `OrcaSlicer` CLI.

use std::path::PathBuf;
use std::process::ExitCode;

use jackdaw_workflow_library::slicer::presets::Presets;
use jackdaw_workflow_library::slicer::server::OrcaServer;

const USAGE: &str =
    "usage: orca-mcp --profiles DIR [--profiles DIR]... [--slicer PROGRAM] [--slicer-arg ARG]...

  --profiles DIR     preset directory holding machine/, process/ and filament/
                     (for example .../resources/profiles/BBL); searched in order.
                     Default: ORCA_PROFILES (a path list).
  --slicer PROGRAM   OrcaSlicer program. Default: ORCA_SLICER, else orca-slicer.
  --slicer-arg ARG   fixed argument placed before the slicer's own (repeatable).";

fn parse(mut args: impl Iterator<Item = String>) -> Result<OrcaServer, String> {
    let mut slicer = std::env::var("ORCA_SLICER").unwrap_or_else(|_| "orca-slicer".to_owned());
    let mut leading = Vec::new();
    let mut profiles = Vec::new();
    while let Some(flag) = args.next() {
        let mut value = || args.next().ok_or_else(|| format!("{flag} needs a value"));
        match flag.as_str() {
            "--profiles" => profiles.push(PathBuf::from(value()?)),
            "--slicer" => slicer = value()?,
            "--slicer-arg" => leading.push(value()?),
            _ => return Err(format!("unknown argument: {flag}")),
        }
    }
    if profiles.is_empty()
        && let Some(list) = std::env::var_os("ORCA_PROFILES")
    {
        profiles = std::env::split_paths(&list).collect();
    }
    if profiles.is_empty() {
        return Err("no preset directory: pass --profiles or set ORCA_PROFILES".to_owned());
    }
    let mut command = vec![slicer];
    command.append(&mut leading);
    Ok(OrcaServer {
        slicer: command,
        presets: Presets::new(profiles),
    })
}

#[tokio::main]
async fn main() -> ExitCode {
    // Stdout carries the protocol, so everything else goes to stderr.
    let server = match parse(std::env::args().skip(1)) {
        Ok(server) => server,
        Err(message) => {
            eprintln!("orca-mcp: {message}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    match server.serve_stdio().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("orca-mcp: {message}");
            ExitCode::FAILURE
        }
    }
}
