# jackdaw-workflow-library

Reusable, composable workflows for the [Jackdaw](https://crates.io/crates/jackdaw-wf) durable workflow engine.

## Categories & Cargo Features

All workflow categories are opt-in (`default = []`) so your binary only compiles the dependencies it uses:

| Feature | Module | Dependencies | Description |
|---|---|---|---|
| `fetch` | `fetch` | `gosh-dl`, `jackdaw-wf`, `tokio` | Multi-source, resumable HTTP(S) and `file://`/local download workflows (`FetchFile`, `FetchBatch`) with mirror fallback and SHA-256 verification. |
| `duckdb` | `data` | `duckdb`, `jackdaw-wf`, `tokio`, `regex` | In-process DuckDB SQL step workflows (`RunSqlStep`, `RunSqlPipeline`, `QueryJson`), `@NAME@` template rendering, Arrow batch streaming, and `sql_steps!`. Links prebuilt `libduckdb` by default. |
| `duckdb-bundled` | — | `duckdb/bundled` | Compiles DuckDB from source into the binary (self-contained; ~3–15 minutes cold). |
| `slicer` | `slicer` | `rmcp`, `zip`, `jackdaw-wf`, `tokio` | 3D print slicing through an OrcaSlicer MCP server (`SliceModel`), G-code guards, and the bundled `orca-mcp` server. |
| `full` | `fetch`, `data`, `slicer` | — | Enables all workflow categories without `duckdb-bundled`. |

## Quick Start

Add `jackdaw-workflow-library` to your `Cargo.toml`:

```toml
[dependencies]
jackdaw-wf = "0.3.0"
jackdaw-workflow-library = { version = "0.1.0", features = ["fetch", "duckdb", "slicer"] }
```

Register the library's tasks and workflows on your Jackdaw `EngineBuilder`, then compose them inside your own `#[workflow]`:

```rust,no_run
use jackdaw::prelude::*;
use jackdaw_workflow_library::data::{RunSqlStep, SqlSource, SqlStep};
use jackdaw_workflow_library::fetch::{FetchFile, FetchSpec};
use std::collections::BTreeMap;
use std::path::PathBuf;

#[workflow(namespace = "example", name = "ingest", version = "1.0.0")]
struct IngestWorkflow;

#[workflow_methods]
impl IngestWorkflow {
    #[run]
    async fn run(ctx: &mut WorkflowContext<Self>, dir: PathBuf) -> WorkflowResult<u64> {
        // 1. Fetch a Parquet file with mirror fallback
        let spec = FetchSpec::new("https://example.com/data.parquet", dir.join("raw.parquet"))
            .with_mirrors(["https://mirror.example.com/data.parquet".into()]);
        let fetched = ctx.run(FetchFile::run, &spec).await?;

        // 2. Transform it idempotently with DuckDB
        let step = SqlStep {
            dir,
            name: "summarize".into(),
            sql: SqlSource::Inline(
                "COPY (SELECT count(*) AS n FROM read_parquet('raw.parquet')) TO 'summary.parquet' (FORMAT parquet)".into(),
            ),
            vars: BTreeMap::new(),
            env: BTreeMap::new(),
            outputs: vec!["summary.parquet".into()],
            memory: None,
            temp: None,
        };
        ctx.run(RunSqlStep::run, &step).await?;
        Ok(fetched.bytes)
    }
}
```

## Slicing

`SliceModel` (`jwl/slice-model`) turns a model (`.stl`, `.3mf`, `.step`, `.stp`), machine/process/filament preset names and an AMS slot (1 to 4) into a checked `.gcode.3mf` with a print time and filament estimate. It starts a slicer MCP server over stdio and calls its `slice` tool.

> **OrcaSlicer output is unverified.** Everything is tested against fake servers and a fake CLI; no real OrcaSlicer run and no print of its output has happened. The server's command line and preset layering follow the OrcaSlicer 2.5.3 sources. The G-code guards were also run against a real A1 mini file sliced by Bambu Studio.

```rust,no_run
use jackdaw::prelude::*;
use jackdaw_workflow_library::slicer::{ServerCommand, SliceModel, SliceSpec};

# async fn example(ctx: &mut WorkflowContext<SliceModel>) -> WorkflowResult<()> {
let mut server = ServerCommand::new("orca-mcp");
server.args = vec![
    "--slicer".into(),
    "/opt/OrcaSlicer/orca-slicer".into(),
    "--profiles".into(),
    "/opt/OrcaSlicer/resources/profiles/BBL".into(),
];
let spec = SliceSpec {
    server,
    model: "part.stl".into(),
    output: "out/part.gcode.3mf".into(),
    machine: "Bambu Lab A1 mini 0.4 nozzle".into(),
    process: "0.20mm Standard @BBL A1M".into(),
    filament: "Bambu PLA Basic @BBL A1M".into(),
    ams_slot: 1,
    filament_type: Some("PLA".into()),
    bed_type: None, // A1 mini: "Textured PEI Plate"
    timeout_s: 600,
};
let sliced = ctx.run(SliceModel::run, &spec).await?;
println!("{} s, {} g", sliced.estimate.print_time_s, sliced.estimate.filament_g);
# Ok(())
# }
```

### The `orca-mcp` server

Install it with `cargo install jackdaw-workflow-library --features slicer --bin orca-mcp` (or `cargo build --features slicer --bin orca-mcp`).

| Option | Environment | Meaning |
|---|---|---|
| `--profiles DIR` (repeatable) | `ORCA_PROFILES` (path list) | Preset directories holding `machine/`, `process/`, `filament/`, searched in order. Required. |
| `--slicer PROGRAM` | `ORCA_SLICER` | OrcaSlicer program (default `orca-slicer`). |
| `--slicer-arg ARG` (repeatable) | | Fixed arguments before the slicer's own, for wrappers. |

It resolves each preset's `inherits` and `include` chain (and Bambu's `<machine> template <key>` G-code presets), runs the CLI, writes the AMS slot, filament id and printer model id into `slice_info.config`, and applies the guards. It has one tool and no printer access; tool arguments never choose what is executed.

### Guards

A slice that fails is an error, and the destination file is left as it was.

| Printer | Required |
|---|---|
| Bambu Lab A1 mini | A1 mini start header, `M190`, `M109`, `G28`, `M620 S0A` then `M621 S0A` in the start G-code; layer notifications (`M991`); "turn off hotend" end G-code; extrusion moves. |
| Other Bambu Lab | `M190`, `M109`, `G28`, `M991`, end G-code, extrusion moves. |
| Any other | A layer change marker and extrusion moves after it. |

Comments (including the slicer's `CONFIG_BLOCK` copy of the preset G-code) never satisfy a check. Every file must also hold exactly one plate, a time and filament estimate, and the requested AMS slot. Multi-filament and multi-plate jobs are not supported.

The AMS slot is metadata for the sender: the G-code is slot independent.

### Using another MCP server

The server must offer a tool (name set by `ServerCommand::tool`) accepting the arguments of `slicer::server::SliceArgs`, write the `.gcode.3mf` to `output_path`, and report failures with `isError: true`. The file is verified whatever the server claims. No existing OrcaSlicer MCP server met this when `orca-mcp` was written.

## DuckDB Builds

By default (`duckdb` feature), `duckdb-rs` links a prebuilt `libduckdb` v2.0.0 (`DUCKDB_LIB_DIR` / `DUCKDB_INCLUDE_DIR`) for fast incremental builds and CI. Enable `duckdb-bundled` in release builds when you want DuckDB compiled statically into the binary.

## Development & Testing

```bash
# Format & Clippy (pedantic + panic-free)
cargo fmt --all -- --check
cargo clippy --all-targets --features full -- -D warnings

# Run BDD scenarios, unit tests, and doc tests
cargo test --features full --lib --doc
cargo test --features full --test bdd

# Opt-in: check a real A1 mini file, or slice with a real OrcaSlicer
JWL_SLICED_FILE=part.gcode.3mf cargo test --features full --test bdd
JWL_ORCA=1 ORCA_SLICER=orca-slicer ORCA_PROFILES=/path/to/profiles/BBL JWL_ORCA_MODEL=/path/to/part.stl \
  cargo test --features full --test bdd

# Verify docs.rs build
RUSTDOCFLAGS="-D warnings" cargo doc --all-features --no-deps
```

## License

Licensed under the [Apache License, Version 2.0](LICENSE).
