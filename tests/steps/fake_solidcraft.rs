//! A fake `solidcraft-cli mcp` for offline BDD scenarios. The test binary re-runs itself as
//! `--fake-solidcraft <mode> <log-dir> mcp <flags>`. Its replies copy the shapes of `SolidCraft`
//! 0.48.1: JSON in a text block, `isError` with a `failed` step, and JSON-RPC errors.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, ListToolsResult,
    PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::{RequestContext, RoleServer};
use rmcp::{ErrorData, ServerHandler, ServiceExt as _};
use serde_json::{Value, json};

const TOOLS: [&str; 7] = [
    "batch",
    "execute",
    "export",
    "measure",
    "open",
    "save",
    "screenshot",
];

struct FakeSolidcraft {
    mode: String,
    log: PathBuf,
    allowed: PathBuf,
    /// Edge length of the cube in the design, if it has one.
    design: Arc<Mutex<Option<f64>>>,
}

fn answer(value: &Value) -> CallToolResult {
    CallToolResult::success(vec![ContentBlock::text(
        serde_json::to_string_pretty(value).expect("json"),
    )])
}

fn refuse(text: impl Into<String>) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(text.into())])
}

impl FakeSolidcraft {
    /// `path` resolved against the working directory, if it lies in the allowed folder.
    fn permitted(&self, path: &str) -> Result<PathBuf, String> {
        let full = std::env::current_dir().expect("cwd").join(path);
        let parent = full.parent().and_then(|p| p.canonicalize().ok());
        if parent.is_some_and(|p| p.starts_with(&self.allowed)) {
            Ok(full)
        } else {
            Err(format!("{path}: outside the folders this agent may use"))
        }
    }

    fn write(&self, path: &Path, arguments: &Value) {
        let extension = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        let data = match extension {
            "step" => b"ISO-10303-21;\nEND-ISO-10303-21;\n".to_vec(),
            "stl" => {
                let mut stl = vec![0; 80];
                stl.extend(1_u32.to_le_bytes());
                stl.extend([0; 50]);
                stl
            }
            "3mf" => b"PK\x03\x04fake".to_vec(),
            "png" => {
                let side =
                    |key: &str| u32::try_from(arguments[key].as_u64().expect(key)).expect("side");
                let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
                png.extend(side("width").to_be_bytes());
                png.extend(side("height").to_be_bytes());
                png
            }
            _ => b"fake design".to_vec(),
        };
        let data = match self.mode.as_str() {
            "truncated" => b"cut".to_vec(),
            "not-png" if extension == "png" => b"cut".to_vec(),
            _ => data,
        };
        if self.mode != "no-file" {
            std::fs::write(path, data).expect("write output");
        }
    }

    fn batch(&self, commands: &[Value]) -> CallToolResult {
        let mut cube = None;
        for (index, step) in commands.iter().enumerate() {
            let command = step["command"].as_str().expect("command");
            let params = &step["params"];
            let failure = match command {
                "solid.extrude" => {
                    if let Some(distance) = params["distance"].as_f64() {
                        cube = Some(distance);
                        None
                    } else {
                        Some(format!(
                            "invalid parameters for `solid.extrude`: distance: expression: unknown parameter `{}`",
                            params["distance"].as_str().unwrap_or_default()
                        ))
                    }
                }
                "file.export" => {
                    let path = params["path"].as_str().expect("path");
                    match self.permitted(path) {
                        Ok(path) => {
                            self.write(&path, params);
                            None
                        }
                        Err(e) => Some(e),
                    }
                }
                _ => None,
            };
            if let Some(error) = failure {
                let reply = json!({
                    "ok": false, "completed": index, "rolled_back": true,
                    "failed": {"command": command, "error": error, "index": index},
                });
                return CallToolResult::error(vec![ContentBlock::text(reply.to_string())]);
            }
        }
        *self.design.lock().expect("design") = cube;
        answer(&json!({"ok": true, "completed": commands.len(), "results": []}))
    }

    fn measure(&self) -> CallToolResult {
        let design = *self.design.lock().expect("design");
        let Some(size) = design.filter(|_| self.mode != "empty") else {
            return answer(&json!({"bodies": [], "body_count": 0, "total": {"volume_mm3": 0.0}}));
        };
        let volume = size * size * size;
        answer(&json!({
            "body_count": 1,
            "bodies": [{
                "name": "Cube", "volume_mm3": volume, "area_mm2": 6.0 * size * size,
                "bbox": {"min": [0.0, 0.0, 0.0], "max": [size, size, size]},
                "center_of_mass": [size / 2.0, size / 2.0, size / 2.0],
                "closed": true, "faces": 6, "edges": 12,
            }],
            "total": {"volume_mm3": volume},
        }))
    }

    fn run(&self, tool: &str, arguments: &Value) -> CallToolResult {
        let save = |key: &Value| match self.permitted(key.as_str().expect("path")) {
            Ok(path) => {
                self.write(&path, arguments);
                answer(&json!({"path": path}))
            }
            Err(e) => refuse(e),
        };
        match tool {
            "batch" => self.batch(arguments["commands"].as_array().expect("commands")),
            "measure" => self.measure(),
            "export" if self.mode == "tool-error" => refuse("export exploded"),
            "export" | "save" | "screenshot" => save(&arguments["path"]),
            "execute" => save(&arguments["params"]["path"]),
            "open" => {
                *self.design.lock().expect("design") = Some(15.0);
                let errors = u8::from(self.mode == "broken-design");
                answer(&json!({"errors": errors, "features": 1}))
            }
            _ => refuse(format!("unknown tool `{tool}`")),
        }
    }
}

impl ServerHandler for FakeSolidcraft {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
    }

    fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<ListToolsResult, ErrorData>> {
        let tools = TOOLS
            .iter()
            .map(|name| {
                let schema = json!({"type": "object"});
                let schema = schema.as_object().expect("object").clone();
                Tool::new(*name, format!("The {name} tool"), Arc::new(schema))
            })
            .collect();
        std::future::ready(Ok(ListToolsResult::with_all_items(tools)))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let tool = request.name.to_string();
        let arguments = Value::Object(request.arguments.unwrap_or_default());
        let line = format!("{}\n", json!({"tool": tool, "arguments": arguments}));
        let log = self.log.join("calls.jsonl");
        let mut calls = std::fs::read_to_string(&log).unwrap_or_default();
        calls.push_str(&line);
        std::fs::write(log, calls).expect("log call");
        match self.mode.as_str() {
            "hang" => tokio::time::sleep(Duration::from_secs(600)).await,
            "crash" => std::process::exit(3),
            "protocol" => return Err(ErrorData::invalid_params("no such tool", None)),
            "not-json" => {
                return Ok(CallToolResult::success(vec![ContentBlock::text("surprise")]).into());
            }
            _ => {}
        }
        Ok(self.run(&tool, &arguments).into())
    }
}

async fn serve(mode: String, log: PathBuf, flags: &[String]) {
    let at = flags
        .iter()
        .position(|a| a == "--allow-path")
        .expect("--allow-path");
    let allowed = PathBuf::from(&flags[at + 1]);
    let start = json!({"args": flags, "cwd": std::env::current_dir().expect("cwd")});
    std::fs::write(log.join("start.json"), start.to_string()).expect("log start");
    let service = FakeSolidcraft {
        mode,
        log,
        allowed,
        design: Arc::default(),
    }
    .serve(rmcp::transport::stdio())
    .await
    .expect("serve");
    service.waiting().await.expect("waiting");
}

/// Runs as the fake if the arguments ask for it. Returns `false` for a normal test run.
pub(crate) async fn run_if_requested() -> bool {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [kind, mode, log, flags @ ..] if kind == "--fake-solidcraft" => {
            serve(mode.clone(), PathBuf::from(log), flags).await;
            true
        }
        _ => false,
    }
}
