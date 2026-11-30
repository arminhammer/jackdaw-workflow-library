//! CAD through the `SolidCraft` MCP server (`solidcraft-cli mcp`, stdio).
//!
//! | Workflow | Task | Does |
//! |---|---|---|
//! | [`ListCadTools`] | [`ListToolsTask`] | Lists the server's tools and their argument schemas. |
//! | [`BuildPart`] | [`BuildPartTask`] | Runs a command script, then measures, saves, exports (STEP, STL, 3MF) and renders. |
//! | [`ExportModel`] | [`ExportModelTask`] | Exports a model of a run folder. |
//! | [`MeasureModel`] | [`MeasureModelTask`] | Volume, area, bounding box and counts per body. |
//! | [`RenderPreview`] | [`RenderPreviewTask`] | Renders a PNG. |
//!
//! `SolidCraft` keeps the design in the server process, so every operation starts its own server,
//! does its work and stops it. [`BuildPart`] saves a `.sc` design that the others can open.
//!
//! # Run folder
//!
//! The server is started with `--require-allow-path --allow-path <run folder>` and that folder as
//! its working directory, so a script cannot read or write the caller's other files. `SolidCraft`
//! itself additionally allows its own crash-recovery folder and a per-process temporary folder.
//!
//! # Failures
//!
//! Every failure is a [`SolidcraftError`]. A workflow receives it inside a
//! [`Fault`](jackdaw::prelude::Fault); [`SolidcraftError::from_fault`] gives it back, for example
//! to read which script step failed and why.
//!
//! # Example
//!
//! ```no_run
//! use jackdaw::prelude::*;
//! use jackdaw_workflow_library::solidcraft::{
//!     BuildPart, BuildPartSpec, CadCommand, ScriptSource, SolidcraftError, SolidcraftServer,
//! };
//! use serde_json::json;
//!
//! # async fn example(ctx: &mut WorkflowContext<BuildPart>) -> WorkflowResult<()> {
//! let cube = vec![
//!     CadCommand::new("sketch.create", json!({"plane": "XY"})),
//!     CadCommand::new("sketch.rectangle.two_point", json!({"p0": [0, 0], "p1": [15, 15]})),
//!     CadCommand::new("sketch.finish", json!({})),
//!     CadCommand::new("solid.extrude", json!({"distance": 15, "body_name": "Cube"})),
//! ];
//! let spec = BuildPartSpec::new(
//!     SolidcraftServer::new("/opt/solidcraft/bin/solidcraft-cli"),
//!     "runs/cube",
//!     ScriptSource::Commands(cube),
//!     "cube",
//! );
//! match ctx.run(BuildPart::run, &spec).await {
//!     Ok(part) => println!("{} mm³ in {}", part.measurement.volume_mm3, part.design.display()),
//!     Err(WorkflowError::Fault(fault)) => match SolidcraftError::from_fault(&fault) {
//!         Some(SolidcraftError::Step { step, command, message, .. }) => {
//!             println!("fix step {step} ({command}): {message}");
//!         }
//!         _ => return Err(fault.into()),
//!     },
//!     Err(other) => return Err(other),
//! }
//! # Ok(())
//! # }
//! ```

mod client;
mod error;
mod ops;
mod types;
mod workflow;

pub use client::{ParamCheck, SolidcraftServer};
pub use error::SolidcraftError;
pub use ops::{build_part, export_model, list_tools, measure_model, render_preview};
pub use types::{
    BodyMeasurement, BoundingBox, BuildPartSpec, BuiltPart, CadCommand, ExportFormat, ExportSpec,
    ExportedFile, ListToolsSpec, MeasureSpec, Measurement, MeshQuality, Preview, PreviewSettings,
    RenderSpec, ScriptSource, ToolInfo, ToolList,
};
pub use workflow::{
    BuildPart, BuildPartTask, ExportModel, ExportModelTask, ListCadTools, ListToolsTask,
    MeasureModel, MeasureModelTask, RenderPreview, RenderPreviewTask, register,
};
