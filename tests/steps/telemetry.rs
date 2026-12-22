//! Steps for spans, events and metrics. Scenarios using them are `@serial`.

use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Duration;

use cucumber::{gherkin::Step, given, then, when};
use jackdaw_workflow_library::data::duckdb::{DuckConfig, Params, connect, run_script};
use jackdaw_workflow_library::data::obs;
use jackdaw_workflow_library::data::run_sql_step;
use metrics_util::debugging::{DebugValue, DebuggingRecorder, Snapshotter};
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing_subscriber::layer::{Context, Layer, SubscriberExt as _};

use crate::steps::LibraryWorld;
use crate::steps::data::{record_step_error, step};

type Fields = BTreeMap<String, String>;

#[derive(Debug, Default)]
struct Captured {
    spans: Vec<(u64, Fields)>,
    events: Vec<Fields>,
}

static CAPTURED: Mutex<Captured> = Mutex::new(Captured {
    spans: Vec::new(),
    events: Vec::new(),
});
static METRICS: OnceLock<Snapshotter> = OnceLock::new();
/// Every event and span of the process, at every level, one line each.
static LOGGED: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// What the process has logged so far.
pub(crate) fn logged() -> String {
    LOGGED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .join("\n")
}

fn log(fields: &Fields) {
    LOGGED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(format!("{fields:?}"));
}

fn captured() -> std::sync::MutexGuard<'static, Captured> {
    CAPTURED.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Into<'a>(&'a mut Fields);

impl Visit for Into<'_> {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.0.insert(field.name().into(), format!("{value:?}"));
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.insert(field.name().into(), value.into());
    }
}

struct Capture;

impl<S: tracing::Subscriber> Layer<S> for Capture {
    fn on_new_span(&self, attrs: &Attributes<'_>, id: &Id, _: Context<'_, S>) {
        let mut fields = Fields::new();
        attrs.record(&mut Into(&mut fields));
        log(&fields);
        if attrs.metadata().name() == "sql_step" {
            captured().spans.push((id.into_u64(), fields));
        }
    }

    fn on_record(&self, id: &Id, values: &Record<'_>, _: Context<'_, S>) {
        if let Some((_, fields)) = captured()
            .spans
            .iter_mut()
            .rev()
            .find(|s| s.0 == id.into_u64())
        {
            values.record(&mut Into(fields));
        }
    }

    fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
        let mut fields = Fields::new();
        event.record(&mut Into(&mut fields));
        fields.insert("event".into(), event.metadata().name().into());
        log(&fields);
        captured().events.push(fields);
    }
}

/// Installs the process-wide subscriber and metrics recorder.
pub(crate) fn install() {
    tracing::subscriber::set_global_default(tracing_subscriber::registry().with(Capture))
        .expect("no other subscriber");
    let recorder = DebuggingRecorder::new();
    METRICS
        .set(recorder.snapshotter())
        .unwrap_or_else(|_| panic!("installed once"));
    recorder.install().expect("no other recorder");
}

#[derive(Debug, Default)]
pub(crate) struct State {
    samplers_before: usize,
    profile: Option<serde_json::Value>,
    /// `(metric, step label, value)`; a snapshot drains the recorder, so one is taken per run.
    metrics: Vec<(String, String, f64)>,
}

fn drain_metrics() -> Vec<(String, String, f64)> {
    METRICS
        .get()
        .expect("recorder")
        .snapshot()
        .into_vec()
        .into_iter()
        .map(|(key, _, _, value)| {
            let step = key.key().labels().map(|l| l.value().to_string()).collect();
            let value = match value {
                DebugValue::Counter(n) => u32::try_from(n).map_or(f64::MAX, f64::from),
                DebugValue::Histogram(values) => values.iter().map(|v| v.into_inner()).sum(),
                DebugValue::Gauge(v) => v.into_inner(),
            };
            (key.key().name().to_string(), step, value)
        })
        .collect()
}

#[given(regex = r"^telemetry is (on|off)$")]
fn given_telemetry(world: &mut LibraryWorld, state: String) {
    obs::set_active(state == "on");
    obs::set_profile(false);
    assert_eq!(obs::active(), state == "on");
    assert_eq!(obs::profiling(), state == "on");
    world.telemetry.samplers_before = obs::samplers_started();
}

#[given(regex = r"^operator profiling is on$")]
fn given_profiling(_world: &mut LibraryWorld) {
    obs::set_profile(true);
}

#[when(regex = r"^I run the step capturing telemetry$")]
async fn when_run(world: &mut LibraryWorld) {
    *captured() = Captured::default();
    drop(drain_metrics());
    if let Err(e) = run_sql_step(&step(world), &[]).await {
        record_step_error(world, &e);
    }
    world.telemetry.metrics = drain_metrics();
}

fn span(name: &str) -> Option<Fields> {
    captured()
        .spans
        .iter()
        .map(|s| &s.1)
        .find(|f| f.get("step_name").is_some_and(|n| n == name))
        .cloned()
}

fn last_span() -> Fields {
    captured().spans.last().expect("a span").1.clone()
}

#[then(regex = r#"^there is no span for "([^"]+)"$"#)]
fn then_no_span(_world: &mut LibraryWorld, name: String) {
    assert_eq!(span(&name), None);
}

#[then(regex = r"^no sampler was started$")]
fn then_no_sampler(world: &mut LibraryWorld) {
    assert_eq!(obs::samplers_started(), world.telemetry.samplers_before);
    let conn = connect(&DuckConfig::default()).expect("conn");
    assert!(obs::Sampler::start(&conn).is_none());
}

#[then(regex = r"^no span is created for a step$")]
fn then_disabled_span(world: &mut LibraryWorld) {
    assert!(obs::step_span("x", &world.work_dir(), None).is_disabled());
}

#[then(regex = r"^a sampler was started$")]
fn then_sampler(world: &mut LibraryWorld) {
    assert_eq!(
        obs::samplers_started(),
        world.telemetry.samplers_before.saturating_add(1)
    );
}

#[then(regex = r#"^the span for "([^"]+)" has (step|skipped|failed) "([^"]+)"$"#)]
fn then_span_field(world: &mut LibraryWorld, name: String, field: String, value: String) {
    let fields = span(&name).expect("span");
    assert_eq!(fields.get(&field), Some(&value), "{fields:?}");
    assert_eq!(
        fields.get("memory_limit").map(String::as_str),
        Some("default")
    );
    assert_eq!(
        fields.get("dir"),
        Some(&world.work_dir().display().to_string())
    );
}

#[then(regex = r"^the span records rows_out (\d+)$")]
fn then_rows_out(_world: &mut LibraryWorld, rows: u64) {
    assert_eq!(last_span().get("rows_out"), Some(&rows.to_string()));
}

#[then(regex = r#"^the span records positive "([^"]+)"$"#)]
fn then_positive(_world: &mut LibraryWorld, names: String) {
    let fields = last_span();
    for name in names.split(", ") {
        let value: f64 = fields
            .get(name)
            .unwrap_or_else(|| panic!("{name} missing: {fields:?}"))
            .parse()
            .expect("number");
        assert!(value > 0.0, "{name} = {value}");
    }
}

#[then(regex = r#"^the metric "([^"]+)" was recorded for "([^"]+)"$"#)]
fn then_metric(world: &mut LibraryWorld, name: String, step_name: String) {
    let metrics = &world.telemetry.metrics;
    assert!(
        metrics
            .iter()
            .any(|(n, s, v)| *n == name && *s == step_name && *v > 0.0),
        "{name} for {step_name}: {metrics:?}"
    );
}

fn operator_events() -> Vec<Fields> {
    captured()
        .events
        .iter()
        .filter(|e| e.get("event").is_some_and(|n| n == "operator"))
        .cloned()
        .collect()
}

#[then(regex = r"^no operator events were logged$")]
fn then_no_operators(_world: &mut LibraryWorld) {
    assert_eq!(operator_events(), Vec::<Fields>::new());
}

#[then(regex = r"^operator events were logged$")]
fn then_operators(_world: &mut LibraryWorld) {
    let events = operator_events();
    assert_ne!(events, Vec::<Fields>::new());
    for e in events {
        assert!(
            e.contains_key("operator") && e.contains_key("seconds"),
            "{e:?}"
        );
        assert!(
            e.contains_key("rows") && e.contains_key("statement"),
            "{e:?}"
        );
    }
}

#[then(regex = r#"^a warning "([^"]+)" was logged$"#)]
fn then_warning(_world: &mut LibraryWorld, message: String) {
    let events = &captured().events;
    assert!(
        events.iter().any(|e| e.get("message") == Some(&message)),
        "{events:?}"
    );
}

#[then(regex = r#"^with PIPELINE_SQL_PROFILE "([^"]*)" operator profiling is (on|off)$"#)]
fn then_env_profile(_world: &mut LibraryWorld, value: String, state: String) {
    temp_env::with_vars(
        [
            ("PIPELINE_SQL_PROFILE", Some(value.as_str())),
            ("PIPELINE_SQL_PROFILE_EVERY", None),
        ],
        || assert_eq!(obs::profile_operators(), state == "on"),
    );
}

#[then(regex = r#"^profiling every "(\d+)" steps selects (\d+) of (\d+) steps$"#)]
fn then_every(_world: &mut LibraryWorld, every: String, selected: usize, total: usize) {
    obs::set_profile(true);
    temp_env::with_var("PIPELINE_SQL_PROFILE_EVERY", Some(every), || {
        let got = (0..total).filter(|_| obs::profile_operators()).count();
        assert_eq!(got, selected);
    });
}

#[then(regex = r"^the uptime grows$")]
fn then_uptime(_world: &mut LibraryWorld) {
    let before = obs::uptime_seconds();
    std::thread::sleep(Duration::from_millis(20));
    assert!(obs::uptime_seconds() >= before + 0.02);
}

#[then(regex = r"^the first batch is noted once$")]
fn then_first_batch(_world: &mut LibraryWorld) {
    let gauge = || {
        drain_metrics()
            .into_iter()
            .find(|(n, _, _)| n == "pipeline_time_to_first_batch_seconds")
            .map(|(_, _, v)| v)
    };
    obs::set_active(false);
    obs::note_first_batch();
    assert_eq!(gauge(), None);
    obs::set_active(true);
    obs::note_first_batch();
    let first = gauge().expect("gauge");
    assert!(first > 0.0);
    // Each snapshot resets the gauge, so a second note would show up again.
    obs::note_first_batch();
    assert_eq!(gauge(), Some(0.0));
}

#[then(regex = r"^sampling a connection that spills reports memory and spill$")]
fn then_sampling(world: &mut LibraryWorld) {
    let mut cfg = DuckConfig::default();
    cfg.memory_limit = Some("60MiB".into());
    cfg.threads = Some(1);
    cfg.temp_directory = Some(world.path("spill"));
    let conn = connect(&cfg).expect("conn");
    let sampler = obs::Sampler::start(&conn).expect("sampler");
    // A temporary table larger than the limit stays spilled while it is sampled.
    run_script(
        &conn,
        "CREATE TABLE t AS SELECT range AS i, repeat('x', 100) || range AS s FROM range(2000000)",
        &Params::new(),
    )
    .expect("script");
    let (mem, spill) = obs::sample(&conn);
    assert!(
        mem > 1_000_000 && spill > 1_000_000,
        "mem {mem} spill {spill}"
    );
    std::thread::sleep(obs::SAMPLE_EVERY.saturating_mul(4));
    conn.execute_batch("DROP TABLE t").expect("drop");
    let (peak_mem, peak_spill) = sampler.finish(&conn);
    // Usage drifts a little between reads. After the drop nothing is spilled, so only the
    // background samples can report a spill this large.
    assert!(
        peak_mem >= mem / 2 && peak_spill >= spill / 2,
        "peaks {peak_mem} {peak_spill}, seen {mem} {spill}"
    );
}

#[then(regex = r#"^the step base of "([^"]+)" is "([^"]+)"$"#)]
fn then_base(_world: &mut LibraryWorld, name: String, base: String) {
    assert_eq!(obs::step_base(&name), base);
}

#[when(regex = r"^I parse the profile$")]
fn when_profile(world: &mut LibraryWorld, step: &Step) {
    world.telemetry.profile =
        Some(serde_json::from_str(step.docstring().expect("profile")).expect("json"));
}

fn parsed(world: &LibraryWorld) -> obs::StmtProfile {
    obs::parse_profile(4, world.telemetry.profile.as_ref().expect("profile")).expect("query")
}

#[then(
    regex = r"^two such profiles add up to cpu (\d+), wall (\d+), buffer (\d+), temp (\d+), read (\d+), written (\d+), scanned (\d+)$"
)]
#[expect(
    clippy::too_many_arguments,
    reason = "one argument per value in the step text"
)]
fn then_sum(
    world: &mut LibraryWorld,
    cpu: f64,
    wall: f64,
    buffer: u64,
    temp: u64,
    read: u64,
    written: u64,
    scanned: u64,
) {
    let one = parsed(world);
    assert_eq!(one.statement, 4);
    let sum = obs::StepProfile::of(&[one.clone(), one]);
    assert_eq!(
        (
            sum.cpu_s,
            sum.wall_s,
            sum.peak_buffer_bytes,
            sum.peak_temp_bytes
        ),
        (cpu, wall, buffer, temp)
    );
    assert_eq!(
        (sum.bytes_read, sum.bytes_written, sum.rows_scanned),
        (read, written, scanned)
    );
}

#[then(regex = r"^the parallelism is (\d+)$")]
fn then_parallelism(world: &mut LibraryWorld, expected: f64) {
    let got = obs::StepProfile::of(&[parsed(world)]).parallelism();
    assert!((got - expected).abs() < f64::EPSILON, "{got}");
}

#[then(regex = r#"^the slowest operators are "([^"]+)"$"#)]
fn then_slowest(world: &mut LibraryWorld, expected: String) {
    let got: Vec<String> = parsed(world)
        .operators
        .iter()
        .map(|o| format!("{} {}", o.name, o.rows))
        .collect();
    assert_eq!(got.join(", "), expected);
}

#[then(regex = r"^parsing a profile without a query yields nothing$")]
fn then_no_profile(_world: &mut LibraryWorld) {
    assert_eq!(obs::parse_profile(0, &serde_json::json!({})), None);
}

#[then(regex = r"^the parallelism of an empty profile is 0$")]
fn then_empty_parallelism(_world: &mut LibraryWorld) {
    let empty = obs::StepProfile::of(&[]).parallelism();
    assert_eq!(empty.to_bits(), 0.0_f64.to_bits());
}

#[then(regex = r#"^no warning "([^"]+)" was logged$"#)]
fn then_no_warning(_world: &mut LibraryWorld, message: String) {
    let events = &captured().events;
    assert!(
        events.iter().all(|e| e.get("message") != Some(&message)),
        "{events:?}"
    );
}

#[then(regex = r#"^the warning's error ends with the last 2 lines mentioning "([^"]+)"$"#)]
fn then_tail(_world: &mut LibraryWorld, text: String) {
    let events = &captured().events;
    let error = events
        .iter()
        .find_map(|e| e.get("error"))
        .expect("an error field");
    assert!(error.contains(&text), "{error}");
    assert_eq!(error.lines().count(), 2, "{error}");
}

#[then(regex = r#"^the metric "([^"]+)" was not recorded for "([^"]+)"$"#)]
fn then_no_metric(world: &mut LibraryWorld, name: String, step_name: String) {
    let metrics = &world.telemetry.metrics;
    assert!(
        !metrics
            .iter()
            .any(|(n, s, _)| *n == name && *s == step_name),
        "{metrics:?}"
    );
}
