//! BDD step definitions for `solidcraft` workflows.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::needless_pass_by_value,
    clippy::wildcard_enum_match_arm
)]

use std::collections::BTreeSet;
use std::path::PathBuf;

use cucumber::{given, then, when};
use jackdaw::testing::TestEngine;
use jackdaw_workflow_library::solidcraft::{
    self, BuildPart, BuildPartSpec, BuiltPart, CadCommand, ExportFormat, ExportModel, ExportSpec,
    ExportedFile, ListCadTools, ListToolsSpec, MeasureModel, MeasureSpec, Measurement, MeshQuality,
    Preview, RenderPreview, RenderSpec, ScriptSource, SolidcraftError, SolidcraftServer, ToolList,
};
use serde_json::{Value, json};

use crate::steps::LibraryWorld;

/// A 40×60×40 mm L-bracket with a fillet and four holes.
const BRACKET: &str = include_str!("../fixtures/l_bracket.json");

/// The result of the last successful workflow of each kind, and the last failure.
#[derive(Debug, Default)]
pub struct SolidcraftState {
    server: Option<SolidcraftServer>,
    script: Option<ScriptSource>,
    model: Option<PathBuf>,
    tools: Option<ToolList>,
    built: Option<BuiltPart>,
    exports: Option<Vec<ExportedFile>>,
    measurement: Option<Measurement>,
    preview: Option<Preview>,
    failure: Option<(SolidcraftError, String)>,
}

fn run_dir(world: &mut LibraryWorld) -> PathBuf {
    world.work_dir().join("run")
}

fn log_dir(world: &mut LibraryWorld) -> PathBuf {
    let dir = world.work_dir().join("log");
    std::fs::create_dir_all(&dir).expect("log dir");
    dir
}

fn server(world: &LibraryWorld) -> SolidcraftServer {
    world.solidcraft.server.clone().expect("server")
}

#[given("a run folder")]
fn given_run_folder(world: &mut LibraryWorld) {
    std::fs::create_dir_all(run_dir(world)).expect("run dir");
}

#[given(regex = r#"^a fake SolidCraft server that behaves "([^"]+)"$"#)]
fn given_fake(world: &mut LibraryWorld, mode: String) {
    let log = log_dir(world).display().to_string();
    let mut server = SolidcraftServer::new(std::env::current_exe().expect("current exe"));
    server.launch_args = vec!["--fake-solidcraft".into(), mode, log];
    world.solidcraft.server = Some(server);
}

#[given("the real SolidCraft server")]
fn given_real(world: &mut LibraryWorld) {
    let binary = std::env::var("SOLIDCRAFT_CLI").expect("SOLIDCRAFT_CLI must be set");
    world.solidcraft.server = Some(SolidcraftServer::new(binary));
}

#[given("a SolidCraft binary that does not exist")]
fn given_missing_binary(world: &mut LibraryWorld) {
    let missing = world.work_dir().join("no-such-solidcraft");
    world.solidcraft.server = Some(SolidcraftServer::new(missing));
}

fn cube(size: Value) -> Vec<CadCommand> {
    vec![
        CadCommand::new("sketch.create", json!({"plane": "XY"})),
        CadCommand::new(
            "sketch.rectangle.two_point",
            json!({"p0": [0, 0], "p1": [15, 15]}),
        ),
        CadCommand::new("sketch.finish", json!({})),
        CadCommand::new(
            "solid.extrude",
            json!({"distance": size, "body_name": "Cube"}),
        ),
    ]
}

fn use_script(world: &mut LibraryWorld, commands: Vec<CadCommand>) {
    world.solidcraft.script = Some(ScriptSource::Commands(commands));
}

#[given(regex = r"^a cube script of (\d+) mm$")]
fn given_cube(world: &mut LibraryWorld, size: u32) {
    use_script(world, cube(json!(size)));
}

#[given(regex = r#"^a script whose extrude distance is "([^"]+)"$"#)]
fn given_bad_distance(world: &mut LibraryWorld, distance: String) {
    use_script(world, cube(json!(distance)));
}

#[given("a script with a misspelt parameter")]
fn given_misspelt_parameter(world: &mut LibraryWorld) {
    let mut commands = cube(json!(15));
    commands[0].params = json!({"plane": "XY", "plnae": 1});
    use_script(world, commands);
}

#[given("a script that exports to a file outside the run folder")]
fn given_escaping_script(world: &mut LibraryWorld) {
    let outside = world.work_dir().join("outside.step");
    let mut commands = cube(json!(15));
    commands.push(CadCommand::new("file.export", json!({"path": outside})));
    use_script(world, commands);
}

#[given("the bracket script")]
fn given_bracket(world: &mut LibraryWorld) {
    let path = world.work_dir().join("bracket.json");
    std::fs::write(&path, BRACKET).expect("write script");
    world.solidcraft.script = Some(ScriptSource::File(path));
}

#[given("an empty script")]
fn given_empty_script(world: &mut LibraryWorld) {
    use_script(world, Vec::new());
}

fn script_file(world: &mut LibraryWorld, content: &Value) {
    let path = world.work_dir().join("script.json");
    std::fs::write(&path, content.to_string()).expect("write script");
    world.solidcraft.script = Some(ScriptSource::File(path));
}

#[given(regex = r"^a script file with a cube of (\d+) mm$")]
fn given_script_file(world: &mut LibraryWorld, size: u32) {
    script_file(world, &json!({"commands": cube(json!(size))}));
}

#[given("a script file with a misspelt step key")]
fn given_misspelt_script(world: &mut LibraryWorld) {
    script_file(world, &json!([{"command": "sketch.finish", "parms": {}}]));
}

#[given(regex = r#"^an earlier export "([^"]+)" containing "([^"]+)"$"#)]
fn given_earlier(world: &mut LibraryWorld, file: String, text: String) {
    std::fs::write(run_dir(world).join(file), text).expect("write earlier export");
}

#[given(regex = r#"^a model "([^"]+)" in the run folder$"#)]
fn given_model(world: &mut LibraryWorld, name: String) {
    std::fs::write(run_dir(world).join(&name), "fake model").expect("write model");
    world.solidcraft.model = Some(PathBuf::from(name));
}

#[given("a model outside the run folder")]
fn given_outside_model(world: &mut LibraryWorld) {
    std::fs::write(world.work_dir().join("outside.sc"), "fake").expect("write model");
    world.solidcraft.model = Some(PathBuf::from("../outside.sc"));
}

#[given("a link in the run folder to an outside file")]
fn given_linked_model(world: &mut LibraryWorld) {
    let outside = world.work_dir().join("outside.sc");
    std::fs::write(&outside, "fake").expect("write model");
    std::os::unix::fs::symlink(outside, run_dir(world).join("link.sc")).expect("symlink");
    world.solidcraft.model = Some(PathBuf::from("link.sc"));
}

#[given("a missing model")]
fn given_missing_model(world: &mut LibraryWorld) {
    world.solidcraft.model = Some(PathBuf::from("absent.sc"));
}

/// Runs a workflow and records its result, or its typed failure.
macro_rules! execute {
    ($world:ident, $task:ident, $workflow:ident, $spec:expr, $slot:ident) => {{
        let engine = TestEngine::builder()
            .task(solidcraft::$task)
            .workflow::<$workflow>()
            .build()
            .expect("engine");
        let handle = engine
            .execute($workflow::run, $spec)
            .await
            .expect("started");
        match handle.await {
            Ok(value) => {
                $world.solidcraft.$slot = Some(value);
                $world.solidcraft.failure = None;
            }
            Err(jackdaw::prelude::Error::Faulted(fault)) => {
                let error = SolidcraftError::from_fault(&fault)
                    .unwrap_or_else(|| panic!("untyped fault: {fault}"));
                $world.solidcraft.failure = Some((error, fault.to_string()));
            }
            Err(other) => panic!("unexpected engine error: {other}"),
        }
    }};
}

fn build_spec(world: &mut LibraryWorld) -> BuildPartSpec {
    BuildPartSpec::new(
        server(world),
        run_dir(world),
        world.solidcraft.script.clone().expect("script"),
        "part",
    )
}

async fn build(world: &mut LibraryWorld, spec: BuildPartSpec) {
    execute!(world, BuildPartTask, BuildPart, spec, built);
}

#[when("I run the BuildPart workflow")]
async fn when_build(world: &mut LibraryWorld) {
    let spec = build_spec(world);
    build(world, spec).await;
}

#[when(regex = r#"^I run the BuildPart workflow named "([^"]+)"$"#)]
async fn when_build_named(world: &mut LibraryWorld, name: String) {
    let mut spec = build_spec(world);
    spec.name = name;
    build(world, spec).await;
}

#[when(regex = r"^I run the BuildPart workflow with a (\d+) second limit$")]
async fn when_build_limited(world: &mut LibraryWorld, seconds: u64) {
    let mut spec = build_spec(world);
    spec.server.timeout_s = seconds;
    build(world, spec).await;
}

fn quality(name: &str) -> MeshQuality {
    serde_json::from_value(json!(name)).expect("quality")
}

#[when(
    regex = r#"^I run the BuildPart workflow exporting only "([^"]+)" at "([^"]+)" quality without a preview$"#
)]
async fn when_build_options(world: &mut LibraryWorld, format: String, level: String) {
    let mut spec = build_spec(world);
    let format: ExportFormat = serde_json::from_value(json!(format)).expect("format");
    spec.formats = vec![format, format];
    spec.quality = Some(quality(&level));
    spec.preview = None;
    build(world, spec).await;
}

#[when("I run the ListCadTools workflow")]
async fn when_list(world: &mut LibraryWorld) {
    let spec = ListToolsSpec {
        server: server(world),
        run_dir: run_dir(world),
    };
    execute!(world, ListToolsTask, ListCadTools, spec, tools);
}

async fn export(
    world: &mut LibraryWorld,
    model: PathBuf,
    name: String,
    level: Option<MeshQuality>,
) {
    let spec = ExportSpec {
        server: server(world),
        run_dir: run_dir(world),
        model,
        name,
        formats: ExportFormat::ALL.to_vec(),
        quality: level,
    };
    execute!(world, ExportModelTask, ExportModel, spec, exports);
}

#[when(regex = r#"^I run the ExportModel workflow as "([^"]+)"$"#)]
async fn when_export(world: &mut LibraryWorld, name: String) {
    let model = world.solidcraft.model.clone().expect("model");
    export(world, model, name, None).await;
}

#[when(regex = r#"^I export the built design as "([^"]+)" at "([^"]+)" quality$"#)]
async fn when_export_built(world: &mut LibraryWorld, name: String, level: String) {
    let design = world
        .solidcraft
        .built
        .as_ref()
        .expect("built")
        .design
        .clone();
    export(world, design, name, Some(quality(&level))).await;
}

async fn measure(world: &mut LibraryWorld, model: PathBuf) {
    let spec = MeasureSpec {
        server: server(world),
        run_dir: run_dir(world),
        model,
    };
    execute!(world, MeasureModelTask, MeasureModel, spec, measurement);
}

#[when("I run the MeasureModel workflow")]
async fn when_measure(world: &mut LibraryWorld) {
    let model = world.solidcraft.model.clone().expect("model");
    measure(world, model).await;
}

#[when(regex = r#"^I measure the exported "([^"]+)"$"#)]
async fn when_measure_export(world: &mut LibraryWorld, file: String) {
    measure(world, PathBuf::from(file)).await;
}

async fn render(world: &mut LibraryWorld, model: PathBuf, name: String, size: Option<(u32, u32)>) {
    let mut spec = RenderSpec {
        server: server(world),
        run_dir: run_dir(world),
        model,
        name,
        preview: solidcraft::PreviewSettings::default(),
    };
    if let Some((width, height)) = size {
        spec.preview.width = width;
        spec.preview.height = height;
    }
    execute!(world, RenderPreviewTask, RenderPreview, spec, preview);
}

#[when(regex = r#"^I run the RenderPreview workflow as "([^"]+)" at (\d+) by (\d+)$"#)]
async fn when_render(world: &mut LibraryWorld, name: String, width: u32, height: u32) {
    let model = world.solidcraft.model.clone().expect("model");
    render(world, model, name, Some((width, height))).await;
}

#[when(regex = r#"^I render the exported "([^"]+)" as "([^"]+)"$"#)]
async fn when_render_export(world: &mut LibraryWorld, file: String, name: String) {
    render(world, PathBuf::from(file), name, None).await;
}

fn assert_no_failure(world: &LibraryWorld) {
    if let Some((error, _)) = &world.solidcraft.failure {
        panic!("the workflow failed: {error}");
    }
}

fn assert_measurement(measurement: &Measurement, volume: f64, size: [f64; 3]) {
    assert!(
        (measurement.volume_mm3 - volume).abs() < 1e-3,
        "volume {}",
        measurement.volume_mm3
    );
    for (found, expected) in measurement.bbox.size().into_iter().zip(size) {
        assert!((found - expected).abs() < 1e-3, "{:?}", measurement.bbox);
    }
}

#[then(
    regex = r"^the build succeeds with (\d+) body of ([0-9.]+) mm³ sized ([0-9.]+) by ([0-9.]+) by ([0-9.]+)$"
)]
fn then_built(world: &mut LibraryWorld, bodies: usize, volume: f64, x: f64, y: f64, z: f64) {
    assert_no_failure(world);
    let built = world.solidcraft.built.as_ref().expect("built");
    assert_eq!(built.measurement.bodies.len(), bodies);
    assert_measurement(&built.measurement, volume, [x, y, z]);
    assert!(built.design.is_file());
    for export in &built.exports {
        let bytes = std::fs::metadata(&export.path).expect("export").len();
        assert_eq!(bytes, export.bytes);
    }
}

#[then(regex = r"^the measurement is ([0-9.]+) mm³ sized ([0-9.]+) by ([0-9.]+) by ([0-9.]+)$")]
fn then_measured(world: &mut LibraryWorld, volume: f64, x: f64, y: f64, z: f64) {
    assert_no_failure(world);
    let measurement = world.solidcraft.measurement.as_ref().expect("measured");
    assert_measurement(measurement, volume, [x, y, z]);
}

fn names(list: &str) -> BTreeSet<String> {
    list.split(',')
        .map(|n| n.trim().to_owned())
        .filter(|n| !n.is_empty())
        .collect()
}

#[then(regex = r#"^the run folder holds "([^"]*)" and nothing else$"#)]
fn then_folder(world: &mut LibraryWorld, files: String) {
    let found: BTreeSet<String> = std::fs::read_dir(run_dir(world))
        .expect("run dir")
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(found, names(&files));
}

#[then(regex = r#"^the exports "([^"]+)" exist in the run folder$"#)]
fn then_exports(world: &mut LibraryWorld, files: String) {
    assert_no_failure(world);
    for file in names(&files) {
        let path = run_dir(world).join(file);
        assert!(path.is_file(), "{} is missing", path.display());
    }
}

#[then(regex = r"^the preview is (\d+) by (\d+) pixels$")]
fn then_preview(world: &mut LibraryWorld, width: u32, height: u32) {
    assert_no_failure(world);
    let state = &world.solidcraft;
    let preview = state
        .preview
        .as_ref()
        .or_else(|| state.built.as_ref()?.preview.as_ref())
        .expect("preview");
    assert_eq!((preview.width, preview.height), (width, height));
    assert!(preview.path.is_file());
}

#[then(regex = r#"^the tools include "([^"]+)" with argument schemas$"#)]
fn then_tools(world: &mut LibraryWorld, expected: String) {
    assert_no_failure(world);
    let list = world.solidcraft.tools.as_ref().expect("tools");
    for name in names(&expected) {
        let tool = list
            .tools
            .iter()
            .find(|t| t.name == name)
            .unwrap_or_else(|| panic!("no tool {name}"));
        assert_eq!(tool.input_schema["type"], json!("object"));
        assert_ne!(tool.description, "");
    }
    assert_ne!(list.server_version, "");
}

#[then(
    regex = r#"^the server was started in the run folder, allowed only it, with "([^"]+)" parameter checks$"#
)]
fn then_confined(world: &mut LibraryWorld, check: String) {
    assert_no_failure(world);
    let start = std::fs::read(log_dir(world).join("start.json")).expect("start log");
    let start: Value = serde_json::from_slice(&start).expect("json");
    let folder = run_dir(world).canonicalize().expect("canonical");
    assert_eq!(start["cwd"], json!(folder));
    assert_eq!(
        start["args"],
        json!([
            "mcp",
            "--headless",
            "--require-allow-path",
            "--allow-path",
            folder,
            "--param-check",
            check
        ])
    );
}

#[then(regex = r#"^the server exported the mesh with quality "([^"]+)"$"#)]
fn then_quality(world: &mut LibraryWorld, level: String) {
    let calls = std::fs::read_to_string(log_dir(world).join("calls.jsonl")).expect("calls");
    let export = calls
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).expect("json"))
        .find(|c| c["tool"] == json!("execute"))
        .expect("an execute call");
    assert_eq!(export["arguments"]["command"], json!("file.export"));
    assert_eq!(export["arguments"]["params"]["quality"], json!(level));
}

fn failure(world: &LibraryWorld) -> &(SolidcraftError, String) {
    world.solidcraft.failure.as_ref().expect("a failure")
}

#[then(regex = r#"^the failure is "([^"]+)"$"#)]
fn then_failure(world: &mut LibraryWorld, code: String) {
    let (error, fault) = failure(world);
    assert_eq!(error.code(), code, "{error}");
    assert!(fault.contains(&format!("solidcraft.{code}")), "{fault}");
}

#[then(regex = r#"^the failure is "step" at step (\d+) of command "([^"]+)"$"#)]
fn then_step_failure(world: &mut LibraryWorld, index: usize, name: String) {
    match &failure(world).0 {
        SolidcraftError::Step { step, command, .. } => {
            assert_eq!((*step, command.as_str()), (index, name.as_str()));
        }
        other => panic!("not a step failure: {other}"),
    }
}

#[then(regex = r"^the failure says (\d+) commands completed and were rolled back$")]
fn then_rolled_back(world: &mut LibraryWorld, count: usize) {
    match &failure(world).0 {
        SolidcraftError::Step {
            completed,
            rolled_back,
            ..
        } => assert_eq!((*completed, *rolled_back), (count, true)),
        other => panic!("not a step failure: {other}"),
    }
}

#[then(regex = r#"^the failure message mentions "([^"]+)"$"#)]
fn then_message(world: &mut LibraryWorld, needle: String) {
    let message = failure(world).0.to_string();
    assert!(message.contains(&needle), "{message:?} lacks {needle:?}");
}

#[then(regex = r"^the failure is (not retryable|retryable)$")]
fn then_retry(world: &mut LibraryWorld, expected: String) {
    assert_eq!(failure(world).0.is_retryable(), expected == "retryable");
}

#[then(regex = r#"^the file "([^"]+)" still contains "([^"]+)"$"#)]
fn then_kept(world: &mut LibraryWorld, file: String, text: String) {
    let found = std::fs::read_to_string(run_dir(world).join(file)).expect("file");
    assert_eq!(found, text);
}

#[then("nothing was written outside the run folder")]
fn then_nothing_outside(world: &mut LibraryWorld) {
    assert!(!world.work_dir().join("outside.step").exists());
}

#[then("the server was never started")]
fn then_never_started(world: &mut LibraryWorld) {
    assert!(!log_dir(world).join("start.json").exists());
}
