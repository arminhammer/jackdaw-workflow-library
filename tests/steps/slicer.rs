//! BDD step definitions for `slicer` workflows.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::needless_pass_by_value
)]

use std::io::Read as _;
use std::path::{Path, PathBuf};

use cucumber::{given, then, when};
use jackdaw::testing::TestEngine;
use jackdaw_workflow_library::slicer::{
    GuardLevel, ServerCommand, SliceModel, SliceModelTask, SliceOutcome, SliceSpec, archive, guard,
};
use serde_json::{Value, json};

use crate::steps::LibraryWorld;
use crate::steps::fake_slicer::{A1_END, A1_LAYER, A1_START};

const MACHINE: &str = "Bambu Lab A1 mini 0.4 nozzle";
const PROCESS: &str = "0.20mm Standard @BBL A1M";
const FILAMENT: &str = "Fake PLA";

/// Per-scenario slicer state.
#[derive(Debug, Default)]
pub struct SlicerState {
    model: Option<PathBuf>,
    server: Option<ServerCommand>,
    profiles: Option<PathBuf>,
    result: Option<Result<SliceOutcome, String>>,
}

fn log_dir(world: &mut LibraryWorld) -> PathBuf {
    let dir = world.work_dir().join("log");
    std::fs::create_dir_all(&dir).expect("log dir");
    dir
}

fn output_path(world: &mut LibraryWorld) -> PathBuf {
    world.work_dir().join("out/part.gcode.3mf")
}

fn this_exe() -> String {
    std::env::current_exe()
        .expect("current exe")
        .display()
        .to_string()
}

#[given(regex = r#"^a model file "([^"]+)"$"#)]
fn given_model(world: &mut LibraryWorld, name: String) {
    let path = world.work_dir().join(name);
    std::fs::write(&path, "solid part\nendsolid part\n").expect("write model");
    world.slicer.model = Some(path);
}

#[given(regex = r#"^a fake slicer server that behaves "([^"]+)"$"#)]
fn given_fake_server(world: &mut LibraryWorld, mode: String) {
    let log = log_dir(world);
    let mut server = ServerCommand::new(this_exe());
    server.args = vec!["--fake-mcp".into(), mode, log.display().to_string()];
    world.slicer.server = Some(server);
}

#[given("a slicer server command that does not exist")]
fn given_missing_server(world: &mut LibraryWorld) {
    let missing = world.work_dir().join("no-such-server");
    world.slicer.server = Some(ServerCommand::new(missing.display().to_string()));
}

#[given(regex = r#"^an earlier sliced file containing "([^"]+)"$"#)]
fn given_earlier_output(world: &mut LibraryWorld, text: String) {
    let output = output_path(world);
    std::fs::create_dir_all(output.parent().expect("parent")).expect("out dir");
    std::fs::write(output, text).expect("write earlier output");
}

fn write_preset(root: &Path, relative: &str, value: &Value) {
    let path = root.join(relative);
    std::fs::create_dir_all(path.parent().expect("parent")).expect("preset dir");
    std::fs::write(path, value.to_string()).expect("write preset");
}

/// A preset tree shaped like `OrcaSlicer`'s: `inherits` bases, `include`d G-code templates and a
/// filament in a brand sub-directory.
fn write_presets(root: &Path, templates: bool) {
    let template = |key: &str| format!("{MACHINE} template {key}");
    write_preset(
        root,
        "machine/fdm_common.json",
        &json!({"type": "machine", "name": "fdm_common", "instantiation": "false",
                "machine_start_gcode": "G28\nG1 Z5\n", "machine_end_gcode": "M84\n"}),
    );
    let keys = [
        "machine_start_gcode",
        "machine_end_gcode",
        "layer_change_gcode",
    ];
    let includes: Vec<String> = if templates {
        keys.iter().map(|k| template(k)).collect()
    } else {
        Vec::new()
    };
    write_preset(
        root,
        &format!("machine/{MACHINE}.json"),
        &json!({"type": "machine", "name": MACHINE, "from": "system", "inherits": "fdm_common",
                "include": includes, "printer_model": "Bambu Lab A1 mini"}),
    );
    if templates {
        for (key, gcode) in keys.iter().zip([A1_START, A1_END, A1_LAYER]) {
            let mut preset =
                json!({"type": "machine", "name": template(key), "instantiation": "false"});
            preset[*key] = json!(gcode);
            write_preset(root, &format!("machine/{}.json", template(key)), &preset);
        }
    }
    write_preset(
        root,
        "machine/Bambu Lab A1 mini.json",
        &json!({"type": "machine_model", "name": "Bambu Lab A1 mini", "model_id": "N1"}),
    );
    write_preset(
        root,
        &format!("process/{PROCESS}.json"),
        &json!({"type": "process", "name": PROCESS, "layer_height": "0.2"}),
    );
    write_preset(
        root,
        "filament/fdm_pla.json",
        &json!({"type": "filament", "name": "fdm_pla", "filament_type": ["PLA"]}),
    );
    write_preset(
        root,
        &format!("filament/Brand/{FILAMENT}.json"),
        &json!({"type": "filament", "name": FILAMENT, "inherits": "fdm_pla", "filament_id": "GFA00"}),
    );
}

#[given("a preset directory for the A1 mini")]
fn given_presets(world: &mut LibraryWorld) {
    let root = world.work_dir().join("profiles");
    write_presets(&root, true);
    world.slicer.profiles = Some(root);
}

#[given("a preset directory for the A1 mini without template G-code")]
fn given_presets_without_templates(world: &mut LibraryWorld) {
    let root = world.work_dir().join("profiles");
    write_presets(&root, false);
    world.slicer.profiles = Some(root);
}

#[given(regex = r#"^a fake OrcaSlicer CLI that behaves "([^"]+)"$"#)]
fn given_fake_cli(world: &mut LibraryWorld, mode: String) {
    let log = log_dir(world).display().to_string();
    let profiles = world.slicer.profiles.clone().expect("presets");
    let mut server = ServerCommand::new(env!("CARGO_BIN_EXE_orca-mcp"));
    server.args = vec![
        "--profiles".into(),
        profiles.display().to_string(),
        "--slicer".into(),
        this_exe(),
    ];
    for arg in ["--fake-orca".to_owned(), mode, log] {
        server.args.extend(["--slicer-arg".to_owned(), arg]);
    }
    world.slicer.server = Some(server);
}

fn spec(world: &mut LibraryWorld, ams_slot: u8) -> SliceSpec {
    SliceSpec {
        server: world.slicer.server.clone().expect("server"),
        model: world.slicer.model.clone().expect("model"),
        output: output_path(world),
        machine: MACHINE.into(),
        process: PROCESS.into(),
        filament: FILAMENT.into(),
        ams_slot,
        filament_type: None,
        bed_type: None,
        timeout_s: 60,
    }
}

async fn run(world: &mut LibraryWorld, spec: SliceSpec) {
    let engine = TestEngine::builder()
        .task(SliceModelTask)
        .workflow::<SliceModel>()
        .build()
        .expect("engine");
    let result = match engine.execute(SliceModel::run, spec).await {
        Ok(handle) => handle.await.map_err(|e| e.to_string()),
        Err(e) => Err(e.to_string()),
    };
    world.slicer.result = Some(result);
}

#[when(regex = r"^I run the SliceModel workflow for AMS slot (\d+)$")]
async fn when_slice(world: &mut LibraryWorld, slot: u8) {
    let spec = spec(world, slot);
    run(world, spec).await;
}

#[when(regex = r"^I run the SliceModel workflow with a (\d+) second timeout$")]
async fn when_slice_with_timeout(world: &mut LibraryWorld, seconds: u64) {
    let mut spec = spec(world, 1);
    spec.timeout_s = seconds;
    run(world, spec).await;
}

#[when(regex = r"^I slice through the orca-mcp server for AMS slot (\d+)$")]
async fn when_slice_orca(world: &mut LibraryWorld, slot: u8) {
    let mut spec = spec(world, slot);
    if world.slicer.profiles.is_none() {
        // The real tier: real preset names, `OrcaSlicer`'s own unless overridden.
        spec.filament = std::env::var("JWL_ORCA_FILAMENT")
            .unwrap_or_else(|_| "Bambu PLA Basic @BBL A1M".to_owned());
    }
    run(world, spec).await;
}

#[when(
    regex = r#"^I slice through the orca-mcp server with filament "([^"]+)" of type "([^"]*)"$"#
)]
async fn when_slice_filament(world: &mut LibraryWorld, filament: String, kind: String) {
    let mut spec = spec(world, 1);
    spec.filament = filament;
    spec.filament_type = (!kind.is_empty()).then_some(kind);
    run(world, spec).await;
}

fn success(world: &LibraryWorld) -> &SliceOutcome {
    match world.slicer.result.as_ref().expect("a slice ran") {
        Ok(outcome) => outcome,
        Err(e) => panic!("slice failed: {e}"),
    }
}

#[then(regex = r"^the slice succeeds with (\d+) seconds and ([0-9.]+) grams$")]
fn then_estimate(world: &mut LibraryWorld, seconds: u64, grams: f64) {
    let outcome = success(world);
    assert_eq!(outcome.estimate.print_time_s, seconds);
    assert!((outcome.estimate.filament_g - grams).abs() < 1e-9);
    assert_eq!(outcome.estimate.layers, Some(200));
    assert_eq!(outcome.guard, GuardLevel::BambuA1Mini);
}

#[then("the slice succeeds with an estimate")]
fn then_any_estimate(world: &mut LibraryWorld) {
    let outcome = success(world);
    println!("real slice: {outcome:?}");
    assert!(outcome.estimate.print_time_s > 0 && outcome.estimate.filament_g > 0.0);
}

#[then(regex = r"^the sliced file exists and records AMS slot (\d+)$")]
fn then_file_slot(world: &mut LibraryWorld, slot: u32) {
    let output = output_path(world);
    let outcome = success(world);
    let sliced = archive::read(&outcome.sliced_file).expect("read sliced file");
    assert_eq!(sliced.filament_ids, vec![slot]);
    assert_eq!(outcome.sliced_file, output);
    assert_no_staging(world);
}

#[then(regex = r#"^the server was asked for machine "([^"]+)" and AMS slot (\d+)$"#)]
fn then_server_args(world: &mut LibraryWorld, machine: String, slot: u64) {
    let call = std::fs::read(log_dir(world).join("call.json")).expect("call log");
    let call: Value = serde_json::from_slice(&call).expect("json");
    assert_eq!(call["machine"], json!(machine));
    assert_eq!(call["ams_slot"], json!(slot));
    assert_eq!(call["process"], json!(PROCESS));
    assert_eq!(call["filament"], json!(FILAMENT));
}

#[then(regex = r#"^the slice fails mentioning "([^"]+)"$"#)]
fn then_fails(world: &mut LibraryWorld, needle: String) {
    match world.slicer.result.as_ref().expect("a slice ran") {
        Ok(outcome) => panic!("expected a failure, got {outcome:?}"),
        Err(e) => assert!(e.contains(&needle), "error {e:?} lacks {needle:?}"),
    }
}

fn assert_no_staging(world: &mut LibraryWorld) {
    let out = world.work_dir().join("out");
    let left: Vec<_> = std::fs::read_dir(out)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with('.'))
        .collect();
    assert!(left.is_empty(), "staging files left behind: {left:?}");
}

#[then("no sliced file is left behind")]
fn then_no_output(world: &mut LibraryWorld) {
    assert!(!output_path(world).exists());
    assert_no_staging(world);
}

#[then(regex = r#"^the earlier sliced file still contains "([^"]+)"$"#)]
fn then_earlier_kept(world: &mut LibraryWorld, text: String) {
    let found = std::fs::read_to_string(output_path(world)).expect("earlier output");
    assert_eq!(found, text);
    assert_no_staging(world);
}

#[then("the server was never called")]
fn then_never_called(world: &mut LibraryWorld) {
    assert!(!log_dir(world).join("started").exists());
}

#[then(regex = r#"^the sliced file names printer model "([^"]+)" and filament id "([^"]+)"$"#)]
fn then_metadata(world: &mut LibraryWorld, model: String, filament: String) {
    let file = std::fs::File::open(&success(world).sliced_file).expect("open");
    let mut zip = zip::ZipArchive::new(file).expect("zip");
    let mut info = String::new();
    zip.by_name("Metadata/slice_info.config")
        .expect("slice_info")
        .read_to_string(&mut info)
        .expect("read");
    assert!(
        info.contains(&format!(r#"key="printer_model_id" value="{model}""#)),
        "{info}"
    );
    assert!(
        info.contains(&format!(r#"tray_info_idx="{filament}""#)),
        "{info}"
    );
}

#[then(regex = r#"^the CLI received the template start G-code and bed type "([^"]+)"$"#)]
fn then_cli_presets(world: &mut LibraryWorld, bed: String) {
    let log = log_dir(world);
    let read = |name: &str| -> Value {
        serde_json::from_slice(&std::fs::read(log.join(name)).expect("log")).expect("json")
    };
    let machine = read("machine.json");
    assert_eq!(machine["machine_start_gcode"], json!(A1_START));
    assert_eq!(machine.get("inherits"), None);
    assert_eq!(machine.get("include"), None);
    assert_eq!(machine["name"], json!(MACHINE));
    assert_eq!(read("process.json")["curr_bed_type"], json!(bed));
}

#[then(regex = r#"^the CLI was run with "([^"]+)" "([^"]+)" and "([^"]+)"$"#)]
fn then_cli_args(world: &mut LibraryWorld, flag: String, value: String, other: String) {
    let args = std::fs::read(log_dir(world).join("args.json")).expect("args log");
    let args: Vec<String> = serde_json::from_slice(&args).expect("json");
    assert!(
        args.windows(2).any(|w| w[0] == flag && w[1] == value),
        "{args:?}"
    );
    assert!(args.contains(&other), "{args:?}");
}

#[given("the real OrcaSlicer configuration")]
fn given_real_orca(world: &mut LibraryWorld) {
    let var = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("{name} must be set"));
    // The server reads ORCA_SLICER and ORCA_PROFILES itself.
    var("ORCA_PROFILES");
    var("ORCA_SLICER");
    world.slicer.model = Some(PathBuf::from(var("JWL_ORCA_MODEL")));
    world.slicer.server = Some(ServerCommand::new(env!("CARGO_BIN_EXE_orca-mcp")));
}

fn real_file() -> archive::SlicedArchive {
    let path = PathBuf::from(std::env::var("JWL_SLICED_FILE").expect("JWL_SLICED_FILE"));
    archive::read(&path).expect("read sliced file")
}

#[when("I inspect the real sliced file")]
fn when_inspect(_world: &mut LibraryWorld) {
    let sliced = real_file();
    println!(
        "real file: {:?}, filament ids {:?}",
        sliced.estimate, sliced.filament_ids
    );
}

#[then("the real file passes the A1 mini guards with an estimate")]
fn then_real_guards(_world: &mut LibraryWorld) {
    let sliced = real_file();
    let level = GuardLevel::detect("", &sliced.gcode);
    assert_eq!(level, GuardLevel::BambuA1Mini);
    let problems = guard::check_gcode(&sliced.gcode, level);
    assert!(problems.is_empty(), "{problems:?}");
}
