//! Fake slicers for offline BDD scenarios. The test binary re-runs itself as one of them:
//! `--fake-mcp <mode> <log-dir>` is a slicer MCP server over stdio, and
//! `--fake-orca <mode> <log-dir> <OrcaSlicer arguments>` stands in for the `OrcaSlicer` CLI.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, ServerCapabilities,
    ServerConfig,
};
use rmcp::service::{RequestContext, RoleServer};
use rmcp::{ErrorData, ServerHandler, ServiceExt as _};
use serde_json::{Value, json};
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

/// An A1 mini start sequence reduced to the lines the guards look for.
pub(crate) const A1_START: &str = ";===== machine: A1 mini =========================\n\
M140 S65\nM190 S65\nM109 S220\nG28\nM620 S0A   ; switch material if AMS exist\nT0\nM621 S0A\n";
pub(crate) const A1_END: &str = "M991 S0 P-1\nM104 S0 ; turn off hotend\nM140 S0\n";
pub(crate) const A1_LAYER: &str = "M73 L1\nM991 S0 P0 ;notify layer change\n";

/// G-code laid out the way `OrcaSlicer` writes it: the config block repeats the preset G-code.
pub(crate) fn gcode(start: &str, layer: &str, end: &str) -> String {
    format!(
        "; HEADER_BLOCK_START\n; model printing time: 31m 27s; total estimated time: 37m 26s\n\
         ; total layer number: 200\n; HEADER_BLOCK_END\n; CONFIG_BLOCK_START\n\
         ; printer_model = Bambu Lab A1 mini\n; CONFIG_BLOCK_END\n; EXECUTABLE_BLOCK_START\n\
         {start};LAYER_CHANGE\n{layer}G1 X10 Y10 E0.5\n{end}; EXECUTABLE_BLOCK_END\n"
    )
}

/// Writes a `.gcode.3mf` with the given plates and `slice_info.config` metadata.
pub(crate) fn write_3mf(path: &Path, plates: &[&str], estimate: bool, slot: u8) {
    let estimate = if estimate {
        r#"<metadata key="prediction" value="2246"/><metadata key="weight" value="11.53"/>"#
    } else {
        ""
    };
    let info = format!(
        r##"<config><plate><metadata key="printer_model_id" value=""/>{estimate}<filament id="{slot}" tray_info_idx="" type="PLA" color="#00AE42" used_m="3.80"/></plate></config>"##
    );
    let file = std::fs::File::create(path).expect("create 3mf");
    let mut zip = ZipWriter::new(file);
    let options = SimpleFileOptions::default();
    zip.start_file("Metadata/slice_info.config", options)
        .expect("zip entry");
    zip.write_all(info.as_bytes()).expect("zip write");
    for (index, plate) in plates.iter().enumerate() {
        zip.start_file(format!("Metadata/plate_{}.gcode", index + 1), options)
            .expect("zip entry");
        zip.write_all(plate.as_bytes()).expect("zip write");
    }
    zip.finish().expect("zip finish");
}

struct FakeServer {
    mode: String,
    log: PathBuf,
}

impl ServerHandler for FakeServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let args = Value::Object(request.arguments.unwrap_or_default());
        std::fs::write(self.log.join("call.json"), args.to_string()).expect("log call");
        let output = PathBuf::from(args["output_path"].as_str().expect("output_path"));
        let slot = u8::try_from(args["ams_slot"].as_u64().expect("ams_slot")).expect("slot");

        let broken = |from: &str, to: &str| {
            let (start, layer, end) = (
                A1_START.replace(from, to),
                A1_LAYER.replace(from, to),
                A1_END.replace(from, to),
            );
            gcode(&start, &layer, &end)
        };
        let good = gcode(A1_START, A1_LAYER, A1_END);
        let plate = match self.mode.as_str() {
            "stub-start" => gcode("G28\nG1 Z5\n", A1_LAYER, A1_END),
            "no-bed-wait" => broken("M190 S65\n", ""),
            "no-ams-load" => broken("M620 S0A", "; removed"),
            "no-ams-finish" => broken("M621 S0A\n", ""),
            "commented-ams" => broken("M620 S0A", "; M620 S0A"),
            "no-layer-notify" => broken("M991 S0 P0 ;notify layer change\n", ""),
            "no-end" => broken("M104 S0 ; turn off hotend\n", ""),
            _ => good.clone(),
        };
        match self.mode.as_str() {
            "tool-error" => {
                // A file is written too, to show that isError wins over it.
                write_3mf(&output, &[&good], true, slot);
                return Ok(
                    CallToolResult::error(vec![ContentBlock::text("slicer exploded")]).into(),
                );
            }
            "hang" => tokio::time::sleep(Duration::from_secs(600)).await,
            "no-file" => {}
            "not-a-zip" => std::fs::write(&output, "not a zip").expect("write"),
            "no-estimate" => {
                let bare = plate.replace("total estimated time", "unknown");
                write_3mf(&output, &[&bare], false, slot);
            }
            "wrong-slot" => write_3mf(&output, &[&plate], true, 1),
            "two-plates" => write_3mf(&output, &[&plate, &plate], true, slot),
            _ => write_3mf(&output, &[&plate], true, slot),
        }
        Ok(CallToolResult::structured(json!({ "sliced_file": output })).into())
    }
}

async fn serve(mode: String, log: PathBuf) {
    std::fs::write(log.join("started"), "").expect("log start");
    let service = FakeServer { mode, log }
        .serve(rmcp::transport::stdio())
        .await
        .expect("serve");
    service.waiting().await.expect("waiting");
}

fn run_orca(mode: &str, log: &Path, args: &[String]) -> i32 {
    let value = |flag: &str| {
        let at = args.iter().position(|a| a == flag).expect("flag present");
        args[at + 1].clone()
    };
    std::fs::write(log.join("args.json"), json!(args).to_string()).expect("log args");
    let out = PathBuf::from(value("--outputdir"));
    if mode == "fail" {
        std::fs::write(
            out.join("result.json"),
            r#"{"return_code":-50,"error_string":"nothing to be sliced"}"#,
        )
        .expect("result.json");
        return 50;
    }
    let settings = value("--load-settings");
    let (machine, process) = settings.split_once(';').expect("two settings files");
    std::fs::copy(machine, log.join("machine.json")).expect("copy machine");
    std::fs::copy(process, log.join("process.json")).expect("copy process");
    let machine: Value =
        serde_json::from_slice(&std::fs::read(machine).expect("read machine")).expect("json");
    let key = |k: &str| machine[k].as_str().unwrap_or_default().to_owned();
    let plate = gcode(
        &key("machine_start_gcode"),
        &key("layer_change_gcode").replace("{layer_num}", "0"),
        &key("machine_end_gcode"),
    );
    write_3mf(&out.join(value("--export-3mf")), &[&plate], true, 1);
    0
}

/// Runs as a fake if the arguments ask for it. Returns `false` for a normal test run.
pub(crate) async fn run_if_requested() -> bool {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [kind, mode, log, rest @ ..] = args.as_slice() else {
        return false;
    };
    match kind.as_str() {
        "--fake-mcp" => serve(mode.clone(), PathBuf::from(log)).await,
        "--fake-orca" => std::process::exit(run_orca(mode, Path::new(log), rest)),
        _ => return false,
    }
    true
}
