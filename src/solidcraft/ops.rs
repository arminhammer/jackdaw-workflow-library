//! The operations: each starts one server, does its work in a staging folder inside the run folder,
//! checks the files and only then moves them into place.

use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::{Value, json};
use tempfile::TempDir;

use super::client::{Session, SolidcraftServer};
use super::error::SolidcraftError;
use super::types::{
    BodyMeasurement, BoundingBox, BuildPartSpec, BuiltPart, CadCommand, ExportFormat, ExportSpec,
    ExportedFile, ListToolsSpec, MeasureSpec, Measurement, MeshQuality, Preview, PreviewSettings,
    RenderSpec, ScriptSource, ToolInfo, ToolList,
};

/// Extensions `SolidCraft` can open here.
const MODEL_EXTENSIONS: [&str; 5] = ["sc", "step", "stp", "stl", "3mf"];

fn io(what: &str, e: &std::io::Error) -> SolidcraftError {
    SolidcraftError::Io {
        message: format!("{what}: {e}"),
    }
}

/// Creates the run folder and returns its canonical path.
async fn prepare_run_dir(run_dir: &Path) -> Result<PathBuf, SolidcraftError> {
    if run_dir.as_os_str().is_empty() {
        return Err(SolidcraftError::invalid("run_dir is empty"));
    }
    tokio::fs::create_dir_all(run_dir)
        .await
        .map_err(|e| io("creating the run folder", &e))?;
    let run_dir = tokio::fs::canonicalize(run_dir)
        .await
        .map_err(|e| io("resolving the run folder", &e))?;
    if run_dir.parent().is_none() {
        return Err(SolidcraftError::invalid(
            "run_dir must not be the filesystem root: it limits what the server may touch",
        ));
    }
    if run_dir.to_str().is_none() {
        return Err(SolidcraftError::invalid("run_dir must be valid UTF-8"));
    }
    Ok(run_dir)
}

/// Resolves a model path and requires it to be inside the run folder.
async fn model_in(run_dir: &Path, model: &Path) -> Result<PathBuf, SolidcraftError> {
    let extension = model
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    if !extension.is_some_and(|e| MODEL_EXTENSIONS.contains(&e.as_str())) {
        return Err(SolidcraftError::invalid(format!(
            "unsupported model {} (use .sc, .step, .stp, .stl or .3mf)",
            model.display()
        )));
    }
    let path = tokio::fs::canonicalize(run_dir.join(model))
        .await
        .map_err(|e| {
            SolidcraftError::invalid(format!("model not found: {}: {e}", model.display()))
        })?;
    if !path.starts_with(run_dir) {
        return Err(SolidcraftError::invalid(format!(
            "model {} is outside the run folder",
            model.display()
        )));
    }
    Ok(path)
}

/// A file stem that cannot leave the run folder or hide in it.
fn check_name(name: &str) -> Result<(), SolidcraftError> {
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-');
    if name.is_empty() || name.starts_with('.') || !name.chars().all(plain) {
        return Err(SolidcraftError::invalid(format!(
            "name {name:?} must be letters, digits, `.`, `_` or `-`, and not start with `.`"
        )));
    }
    Ok(())
}

fn check_preview(preview: &PreviewSettings) -> Result<(), SolidcraftError> {
    let side = 1..=8192;
    if !side.contains(&preview.width) || !side.contains(&preview.height) {
        return Err(SolidcraftError::invalid(
            "preview width and height must be 1 to 8192",
        ));
    }
    if preview.view.trim().is_empty() {
        return Err(SolidcraftError::invalid("preview view is empty"));
    }
    Ok(())
}

fn formats_of(formats: &[ExportFormat]) -> Vec<ExportFormat> {
    let mut formats = formats.to_vec();
    formats.sort_unstable();
    formats.dedup();
    formats
}

/// Reads and checks the script.
async fn load_script(source: &ScriptSource) -> Result<Vec<CadCommand>, SolidcraftError> {
    let commands = match source {
        ScriptSource::Commands(commands) => commands.clone(),
        ScriptSource::File(path) => {
            let bad =
                |e: String| SolidcraftError::invalid(format!("script {}: {e}", path.display()));
            let text = tokio::fs::read_to_string(path)
                .await
                .map_err(|e| bad(e.to_string()))?;
            let mut value: Value = serde_json::from_str(&text).map_err(|e| bad(e.to_string()))?;
            if let Some(commands) = value.get_mut("commands") {
                value = commands.take();
            }
            serde_json::from_value(value).map_err(|e| bad(e.to_string()))?
        }
    };
    if commands.is_empty() {
        return Err(SolidcraftError::invalid("the script has no commands"));
    }
    for (index, step) in commands.iter().enumerate() {
        if step.command.trim().is_empty() {
            return Err(SolidcraftError::invalid(format!(
                "script step {index} has no command"
            )));
        }
        if !(step.params.is_null() || step.params.is_object()) {
            return Err(SolidcraftError::invalid(format!(
                "params of script step {index} must be an object"
            )));
        }
    }
    Ok(commands)
}

/// Opens a model, replacing the server's design.
async fn open(session: &Session, model: &Path) -> Result<(), SolidcraftError> {
    let reply = session.call("open", json!({ "path": model })).await?;
    match reply.get("errors").and_then(Value::as_u64) {
        Some(0) | None => Ok(()),
        Some(errors) => Err(SolidcraftError::Tool {
            tool: "open".to_owned(),
            message: format!("{} opened with {errors} failed features", model.display()),
        }),
    }
}

#[derive(Deserialize)]
struct MeasureReply {
    bodies: Vec<BodyMeasurement>,
    total: MeasureTotal,
}

#[derive(Deserialize)]
struct MeasureTotal {
    volume_mm3: f64,
}

async fn measure_design(session: &Session) -> Result<Measurement, SolidcraftError> {
    let reply = session.call("measure", json!({})).await?;
    let reply: MeasureReply = serde_json::from_value(reply)
        .map_err(|e| SolidcraftError::output("measure", e.to_string()))?;
    let bbox = reply
        .bodies
        .iter()
        .map(|body| body.bbox)
        .reduce(BoundingBox::union)
        .ok_or(SolidcraftError::EmptyDesign)?;
    Ok(Measurement {
        bodies: reply.bodies,
        volume_mm3: reply.total.volume_mm3,
        bbox,
    })
}

/// Staged files, moved into the run folder only when all of them are good.
struct Staging {
    dir: TempDir,
    files: Vec<String>,
}

impl Staging {
    fn new(run_dir: &Path) -> Result<Self, SolidcraftError> {
        let dir = tempfile::Builder::new()
            .prefix("staging-")
            .tempdir_in(run_dir)
            .map_err(|e| io("creating a staging folder", &e))?;
        Ok(Self {
            dir,
            files: Vec::new(),
        })
    }

    /// The staging path of `file`, to be moved into place by [`commit`](Self::commit).
    fn add(&mut self, file: String) -> PathBuf {
        let path = self.dir.path().join(&file);
        self.files.push(file);
        path
    }

    async fn commit(self, run_dir: &Path) -> Result<(), SolidcraftError> {
        for file in &self.files {
            tokio::fs::rename(self.dir.path().join(file), run_dir.join(file))
                .await
                .map_err(|e| io(&format!("moving {file} into place"), &e))?;
        }
        Ok(())
    }
}

/// Reads a file a tool claims to have written.
async fn written(tool: &str, path: &Path) -> Result<Vec<u8>, SolidcraftError> {
    let data = tokio::fs::read(path).await.map_err(|e| {
        SolidcraftError::output(tool, format!("reported success but wrote no file: {e}"))
    })?;
    if data.is_empty() {
        return Err(SolidcraftError::output(tool, "wrote an empty file"));
    }
    Ok(data)
}

/// The length of `data` in bytes.
fn len_u64(data: &[u8]) -> u64 {
    u64::try_from(data.len()).unwrap_or(u64::MAX)
}

/// Whether the content looks like the format: a cheap guard against a truncated or foreign file.
fn looks_like(format: ExportFormat, data: &[u8]) -> bool {
    match format {
        ExportFormat::Step => data.starts_with(b"ISO-10303-21"),
        ExportFormat::ThreeMf => data.starts_with(b"PK"),
        // Binary STL: an 80 byte header, a triangle count and 50 bytes per triangle.
        ExportFormat::Stl => data
            .get(80..84)
            .and_then(|count| <[u8; 4]>::try_from(count).ok())
            .map(|count| u64::from(u32::from_le_bytes(count)))
            .is_some_and(|count| {
                count > 0
                    && count
                        .checked_mul(50)
                        .and_then(|triangles| triangles.checked_add(84))
                        .is_some_and(|size| size == len_u64(data))
            }),
    }
}

async fn export_one(
    session: &Session,
    staging: &mut Staging,
    run_dir: &Path,
    name: &str,
    format: ExportFormat,
    quality: Option<MeshQuality>,
) -> Result<ExportedFile, SolidcraftError> {
    let file = format!("{name}.{}", format.extension());
    let staged = staging.add(file.clone());
    // Only the `file.export` command takes a mesh quality; the `export` tool does not.
    let tool = if let Some(quality) = quality.filter(|_| format != ExportFormat::Step) {
        let params = json!({ "path": staged, "quality": quality });
        let arguments = json!({ "command": "file.export", "params": params });
        session.call("execute", arguments).await?;
        "execute"
    } else {
        session.call("export", json!({ "path": staged })).await?;
        "export"
    };
    let data = written(tool, &staged).await?;
    if !looks_like(format, &data) {
        return Err(SolidcraftError::output(
            tool,
            format!("{file} is not a complete {} file", format.extension()),
        ));
    }
    Ok(ExportedFile {
        format,
        path: run_dir.join(file),
        bytes: len_u64(&data),
    })
}

async fn render_design(
    session: &Session,
    staging: &mut Staging,
    run_dir: &Path,
    name: &str,
    preview: &PreviewSettings,
) -> Result<Preview, SolidcraftError> {
    let file = format!("{name}.png");
    let staged = staging.add(file.clone());
    session
        .call(
            "screenshot",
            json!({
                "path": staged,
                "view": preview.view,
                "width": preview.width,
                "height": preview.height,
            }),
        )
        .await?;
    let data = written("screenshot", &staged).await?;
    // A PNG starts with its signature and the IHDR chunk, which holds the size.
    let side = |at: usize| {
        data.get(at..)
            .and_then(<[u8]>::first_chunk::<4>)
            .copied()
            .map(u32::from_be_bytes)
    };
    match (data.starts_with(b"\x89PNG\r\n\x1a\n"), side(16), side(20)) {
        (true, Some(width), Some(height)) => Ok(Preview {
            path: run_dir.join(file),
            width,
            height,
        }),
        _ => Err(SolidcraftError::output(
            "screenshot",
            format!("{file} is not a PNG"),
        )),
    }
}

/// Starts a server confined to `run_dir`, runs `work` and stops the server whatever happens.
async fn with_session<T>(
    server: &SolidcraftServer,
    run_dir: &Path,
    work: impl AsyncFnOnce(&Session) -> Result<T, SolidcraftError>,
) -> Result<T, SolidcraftError> {
    let session = Session::start(server, run_dir).await?;
    let outcome = work(&session).await;
    session.close().await;
    outcome
}

/// Lists the server's tools.
///
/// # Errors
///
/// Returns [`SolidcraftError`] if the request is invalid or the server fails.
pub async fn list_tools(spec: &ListToolsSpec) -> Result<ToolList, SolidcraftError> {
    let run_dir = prepare_run_dir(&spec.run_dir).await?;
    with_session(&spec.server, &run_dir, async |session| {
        let (server_name, server_version) = session.server_info();
        let tools = session
            .list_tools()
            .await?
            .into_iter()
            .map(|tool| ToolInfo {
                name: tool.name.into_owned(),
                description: tool.description.map(Into::into).unwrap_or_default(),
                input_schema: Value::Object((*tool.input_schema).clone()),
            })
            .collect();
        Ok(ToolList {
            server_name,
            server_version,
            tools,
        })
    })
    .await
}

/// Runs the script on an empty design, then measures, saves, exports and renders it in one server
/// session.
///
/// Nothing appears in the run folder unless every part succeeds; earlier files of the same name are
/// then left as they were. (Commands of the script that write files themselves are not staged.)
///
/// # Errors
///
/// Returns [`SolidcraftError`]; [`SolidcraftError::Step`] names the failing command.
pub async fn build_part(spec: &BuildPartSpec) -> Result<BuiltPart, SolidcraftError> {
    check_name(&spec.name)?;
    if let Some(preview) = &spec.preview {
        check_preview(preview)?;
    }
    let commands = load_script(&spec.script).await?;
    let run_dir = prepare_run_dir(&spec.run_dir).await?;
    let mut staging = Staging::new(&run_dir)?;
    let built = with_session(&spec.server, &run_dir, async |session| {
        session
            .call("batch", json!({ "commands": commands, "verbose": false }))
            .await?;
        let measurement = measure_design(session).await?;
        let design_file = format!("{}.sc", spec.name);
        let staged = staging.add(design_file.clone());
        session.call("save", json!({ "path": staged })).await?;
        written("save", &staged).await?;
        let mut exports = Vec::new();
        for format in formats_of(&spec.formats) {
            exports.push(
                export_one(
                    session,
                    &mut staging,
                    &run_dir,
                    &spec.name,
                    format,
                    spec.quality,
                )
                .await?,
            );
        }
        let preview = match &spec.preview {
            Some(settings) => {
                Some(render_design(session, &mut staging, &run_dir, &spec.name, settings).await?)
            }
            None => None,
        };
        Ok(BuiltPart {
            run_dir: run_dir.clone(),
            design: run_dir.join(design_file),
            commands: commands.len(),
            exports,
            measurement,
            preview,
        })
    })
    .await?;
    staging.commit(&run_dir).await?;
    Ok(built)
}

/// Opens a model of the run folder and exports it.
///
/// # Errors
///
/// Returns [`SolidcraftError`]; an export that would overwrite the model is invalid.
pub async fn export_model(spec: &ExportSpec) -> Result<Vec<ExportedFile>, SolidcraftError> {
    check_name(&spec.name)?;
    let formats = formats_of(&spec.formats);
    if formats.is_empty() {
        return Err(SolidcraftError::invalid("no export format was asked for"));
    }
    let run_dir = prepare_run_dir(&spec.run_dir).await?;
    let model = model_in(&run_dir, &spec.model).await?;
    if formats
        .iter()
        .any(|f| model == run_dir.join(format!("{}.{}", spec.name, f.extension())))
    {
        return Err(SolidcraftError::invalid(
            "an export would overwrite the model; use another name",
        ));
    }
    let mut staging = Staging::new(&run_dir)?;
    let exports = with_session(&spec.server, &run_dir, async |session| {
        open(session, &model).await?;
        // Refuses an empty design with a typed error rather than the server's text.
        measure_design(session).await?;
        let mut exports = Vec::new();
        for format in formats {
            exports.push(
                export_one(
                    session,
                    &mut staging,
                    &run_dir,
                    &spec.name,
                    format,
                    spec.quality,
                )
                .await?,
            );
        }
        Ok(exports)
    })
    .await?;
    staging.commit(&run_dir).await?;
    Ok(exports)
}

/// Opens a model of the run folder and measures it.
///
/// # Errors
///
/// Returns [`SolidcraftError`].
pub async fn measure_model(spec: &MeasureSpec) -> Result<Measurement, SolidcraftError> {
    let run_dir = prepare_run_dir(&spec.run_dir).await?;
    let model = model_in(&run_dir, &spec.model).await?;
    with_session(&spec.server, &run_dir, async |session| {
        open(session, &model).await?;
        measure_design(session).await
    })
    .await
}

/// Opens a model of the run folder and renders it to `<name>.png` there.
///
/// # Errors
///
/// Returns [`SolidcraftError`].
pub async fn render_preview(spec: &RenderSpec) -> Result<Preview, SolidcraftError> {
    check_name(&spec.name)?;
    check_preview(&spec.preview)?;
    let run_dir = prepare_run_dir(&spec.run_dir).await?;
    let model = model_in(&run_dir, &spec.model).await?;
    let mut staging = Staging::new(&run_dir)?;
    let preview = with_session(&spec.server, &run_dir, async |session| {
        open(session, &model).await?;
        measure_design(session).await?;
        render_design(session, &mut staging, &run_dir, &spec.name, &spec.preview).await
    })
    .await?;
    staging.commit(&run_dir).await?;
    Ok(preview)
}
