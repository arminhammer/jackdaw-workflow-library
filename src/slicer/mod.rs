//! 3D print slicing through an `OrcaSlicer` MCP server.
//!
//! - [`SliceModel`]: a model (STL, 3MF or STEP) plus machine, process and filament presets and an
//!   AMS slot in; a checked `.gcode.3mf` with a time and filament estimate out.
//! - [`guard`]: the G-code checks every slice must pass. Headless slicers can silently drop the
//!   printer's start and end G-code, which gives a file the printer accepts but cannot print.
//! - [`archive`]: reading and annotating `.gcode.3mf` files.
//! - [`presets`] and [`server`]: the bundled `orca-mcp` server, which wraps the `OrcaSlicer` CLI.
//!
//! # Server contract
//!
//! [`SliceModel`] starts the server over stdio and calls one tool (default name `slice`) with the
//! arguments of [`server::SliceArgs`]. The server writes the sliced file to `output_path`. A result
//! with `isError: true` is a failure. Nothing else the server claims is trusted: the estimate, the
//! AMS slot and the G-code are all read back from the file itself.
//!
//! # Example
//!
//! ```no_run
//! use jackdaw::prelude::*;
//! use jackdaw_workflow_library::slicer::{ServerCommand, SliceModel, SliceSpec};
//!
//! # async fn example(ctx: &mut WorkflowContext<SliceModel>) -> WorkflowResult<()> {
//! let mut server = ServerCommand::new("orca-mcp");
//! server.args = vec![
//!     "--slicer".into(),
//!     "/opt/OrcaSlicer/orca-slicer".into(),
//!     "--profiles".into(),
//!     "/opt/OrcaSlicer/resources/profiles/BBL".into(),
//! ];
//! let spec = SliceSpec {
//!     server,
//!     model: "part.stl".into(),
//!     output: "out/part.gcode.3mf".into(),
//!     machine: "Bambu Lab A1 mini 0.4 nozzle".into(),
//!     process: "0.20mm Standard @BBL A1M".into(),
//!     filament: "Bambu PLA Basic @BBL A1M".into(),
//!     ams_slot: 1,
//!     filament_type: Some("PLA".into()),
//!     bed_type: None, // A1 mini: "Textured PEI Plate"
//!     timeout_s: 600,
//! };
//! let sliced = ctx.run(SliceModel::run, &spec).await?;
//! println!("{} s, {} g", sliced.estimate.print_time_s, sliced.estimate.filament_g);
//! # Ok(())
//! # }
//! ```

pub mod archive;
pub mod guard;
pub mod presets;
pub mod server;
mod workflow;

pub use archive::Estimate;
pub use guard::GuardLevel;
pub use workflow::{
    ServerCommand, SliceModel, SliceModelTask, SliceOutcome, SliceSpec, SlicerError, register,
    slice_model,
};
