//! Steps for SQL templates, steps, pipelines and queries.

use std::collections::BTreeMap;

use cucumber::{gherkin::Step, given, then, when};
use jackdaw::testing::TestEngine;
use jackdaw_workflow_library::data::sql::field;
use jackdaw_workflow_library::data::{
    RunSqlPipeline, RunSqlStep, RunSqlStepTask, SqlOutcome, SqlSource, SqlStep, SqlValue,
    StepError, query_json, render_sql, run_sql_step,
};

use crate::steps::{Failure, LibraryWorld};

mod embedded {
    jackdaw_workflow_library::sql_steps!(in "../sql", task "test.run_sql"; "answer");
}

type Row = serde_json::Map<String, serde_json::Value>;

#[derive(Debug, Default)]
pub(crate) struct State {
    rendered: Option<String>,
    missing: Option<String>,
    pub(crate) step: Option<SqlStep>,
    outcome: Option<SqlOutcome>,
    pipeline: Vec<SqlOutcome>,
    rows: Vec<Row>,
    task_error: Option<String>,
}

pub(crate) fn record_step_error(world: &mut LibraryWorld, e: &StepError) {
    world.failure = Some(Failure::of(
        e,
        e.backtrace(),
        &[(e.is_retryable(), "retryable")],
    ));
}

/// The step under test, running in the scenario's directory.
pub(crate) fn step(world: &LibraryWorld) -> SqlStep {
    world.data.step.clone().expect("a step")
}

const fn step_mut(world: &mut LibraryWorld) -> &mut SqlStep {
    world.data.step.as_mut().expect("a step")
}

#[when(regex = r#"^I render "([^"]*)" with$"#)]
fn when_render(world: &mut LibraryWorld, template: String, step: &Step) {
    let vars: BTreeMap<String, SqlValue> =
        serde_json::from_str(step.docstring().expect("values")).expect("json");
    match render_sql(&template, &vars) {
        Ok(sql) => world.data.rendered = Some(sql),
        Err(e) => {
            world.data.missing = e.missing().map(str::to_string);
            world.failure = Some(Failure::of(&e, e.backtrace(), &[]));
        }
    }
}

#[then(regex = r#"^the rendered SQL is "([^"]+)"$"#)]
fn then_rendered(world: &mut LibraryWorld, expected: String) {
    assert_eq!(world.data.rendered, Some(expected));
}

#[then(regex = r#"^rendering fails naming the missing placeholder "([^"]+)"$"#)]
fn then_missing(world: &mut LibraryWorld, name: String) {
    assert_eq!(world.data.missing, Some(name));
}

#[then(regex = r"^rendering fails with no missing placeholder$")]
fn then_not_missing(world: &mut LibraryWorld) {
    assert!(world.failure.is_some());
    assert_eq!(world.data.missing, None);
}

#[given(regex = r#"^a step "([^"]+)" writing (nothing|"[^"]+") with SQL "(.*)"$"#)]
fn given_step(world: &mut LibraryWorld, name: String, outputs: String, sql: String) {
    let outputs = outputs.trim_matches('"');
    let outputs = outputs
        .split(", ")
        .filter(|o| *o != "nothing")
        .map(str::to_string);
    world.data.step =
        Some(SqlStep::new(world.work_dir(), name, SqlSource::Inline(sql)).with_outputs(outputs));
}

#[given(regex = r#"^the step has the environment "([^"]+)" set to "([^"]+)"$"#)]
fn given_env(world: &mut LibraryWorld, name: String, value: String) {
    step_mut(world).env.insert(name, value);
}

#[given(regex = r#"^the step has a memory limit of "([^"]+)" and spills into "([^"]+)"$"#)]
fn given_limits(world: &mut LibraryWorld, memory: String, temp: String) {
    let temp = world.path(&temp).display().to_string();
    let step = step_mut(world);
    step.memory = Some(memory);
    step.temp = Some(temp);
}

#[given(regex = r#"^the step spills into a path under the file "([^"]+)"$"#)]
fn given_bad_spill(world: &mut LibraryWorld, file: String) {
    let file = world.path(&file);
    std::fs::write(&file, "x").expect("write");
    step_mut(world).temp = Some(file.join("sub").display().to_string());
}

#[given(regex = r#"^the step uses the template "([^"]+)"$"#)]
fn given_template(world: &mut LibraryWorld, name: String) {
    let step = step(world).with_template(&name);
    world.data.step = Some(step);
}

#[when(regex = r"^I run the step workflow$")]
async fn when_step_workflow(world: &mut LibraryWorld) {
    let engine = TestEngine::builder()
        .task(RunSqlStepTask)
        .workflow::<RunSqlStep>()
        .build()
        .expect("engine");
    let handle = engine
        .execute(RunSqlStep::run, step(world))
        .await
        .expect("start");
    world.data.outcome = Some(handle.await.expect("step"));
}

#[when(regex = r"^I run the step$")]
async fn when_step(world: &mut LibraryWorld) {
    let step = step(world);
    match run_sql_step(&step, &[]).await {
        Ok(outcome) => world.data.outcome = Some(outcome),
        Err(e) => record_step_error(world, &e),
    }
}

#[then(regex = r"^the step ran$")]
fn then_ran(world: &mut LibraryWorld) {
    let outcome = world.data.outcome.clone().expect("outcome");
    assert_eq!(outcome.step, step(world).name);
    assert_eq!(outcome.outputs, step(world).outputs);
    assert!(!outcome.skipped);
    assert!(outcome.seconds > 0.0);
}

#[then(regex = r"^the step was skipped in no time$")]
fn then_skipped(world: &mut LibraryWorld) {
    let outcome = world.data.outcome.as_ref().expect("outcome");
    assert!(outcome.skipped);
    assert_eq!(outcome.seconds.to_bits(), 0.0_f64.to_bits());
}

#[then(regex = r#"^the step fails (retryably|permanently) mentioning "(.+)"$"#)]
fn then_step_fails(world: &mut LibraryWorld, how: String, text: String) {
    let failure = world.failed();
    failure.assert_mentions(&text);
    assert_eq!(
        failure.flags.contains(&"retryable"),
        how == "retryably",
        "{failure:?}"
    );
}

#[when(regex = r#"^I run the embedded template "([^"]+)" with N = "([^"]+)"$"#)]
async fn when_embedded(world: &mut LibraryWorld, name: String, n: String) {
    let mut step = SqlStep::new(world.work_dir(), "embedded", SqlSource::Template(name))
        .with_outputs(["answer.parquet"]);
    step.vars.insert("N".into(), SqlValue::Raw(n));
    let direct = embedded::run_sql(step.clone()).await.expect("task");
    assert!(!direct.skipped);
    assert!(embedded::run_sql_step(&step).await.expect("step").skipped);
}

#[then(regex = r#"^the embedded template "([^"]+)" is known and "([^"]+)" is not$"#)]
fn then_templates(_world: &mut LibraryWorld, known: String, unknown: String) {
    assert!(embedded::template(&known).expect("known").contains("@N@"));
    assert_eq!(embedded::template(&unknown), None);
}

#[when(regex = r#"^I run a pipeline that writes "([^"]+)" then doubles it into "([^"]+)"$"#)]
async fn when_pipeline(world: &mut LibraryWorld, first: String, second: String) {
    let dir = world.work_dir();
    let one = SqlStep::new(
        &dir,
        "stage1",
        SqlSource::Inline(format!("COPY (SELECT 10 AS v) TO '{first}'")),
    )
    .with_outputs([&first]);
    let two = SqlStep::new(
        &dir,
        "stage2",
        SqlSource::Inline(format!(
            "COPY (SELECT v * 2 AS v FROM '{first}') TO '{second}'"
        )),
    )
    .with_outputs([&second]);
    let engine = TestEngine::builder()
        .task(RunSqlStepTask)
        .workflow::<RunSqlStep>()
        .workflow::<RunSqlPipeline>()
        .build()
        .expect("engine");
    let handle = engine
        .execute(RunSqlPipeline::run, vec![one, two])
        .await
        .expect("start");
    world.data.pipeline = handle.await.expect("pipeline");
}

#[then(regex = r"^the pipeline ran (\d+) steps$")]
fn then_pipeline(world: &mut LibraryWorld, count: usize) {
    assert_eq!(world.data.pipeline.len(), count);
    assert!(world.data.pipeline.iter().all(|o| !o.skipped));
}

async fn query(world: &mut LibraryWorld, dir: std::path::PathBuf, sql: &str) {
    match query_json(&dir, sql).await {
        Ok(rows) => world.data.rows = rows,
        Err(e) => {
            world.failure = Some(Failure::of(&e, e.backtrace(), &[]));
            // The task reports the same failure as retryable.
            let task = e.into_task_error();
            assert!(
                format!("{task:?}").contains("retryable data error"),
                "{task:?}"
            );
        }
    }
}

#[when(regex = r"^I query$")]
async fn when_query(world: &mut LibraryWorld, step: &Step) {
    let dir = world.work_dir();
    query(world, dir, step.docstring().expect("sql")).await;
}

#[when(regex = r"^I query in a missing directory$")]
async fn when_query_missing(world: &mut LibraryWorld) {
    let dir = world.path("absent");
    query(world, dir, "SELECT 1").await;
}

#[then(regex = r"^the only row is$")]
fn then_row(world: &mut LibraryWorld, step: &Step) {
    let expected: Row = serde_json::from_str(step.docstring().expect("row")).expect("json");
    assert_eq!(world.data.rows, [expected]);
}

#[then(regex = r#"^the column "([^"]+)" reads as the number (\d+)$"#)]
fn then_field(world: &mut LibraryWorld, name: String, expected: i64) {
    let got: i64 = field(&world.data.rows[0], &name).expect("field");
    assert_eq!(got, expected);
}

#[then(regex = r#"^reading the column "([^"]+)" fails as missing$"#)]
fn then_field_missing(world: &mut LibraryWorld, name: String) {
    let e = field::<i64>(&world.data.rows[0], &name).expect_err("missing");
    assert!(e.is_missing());
    assert!(e.to_string().contains(&format!("no {name} column")));
}

#[then(regex = r#"^reading the column "([^"]+)" as a number fails$"#)]
fn then_field_invalid(world: &mut LibraryWorld, name: String) {
    let e = field::<i64>(&world.data.rows[0], &name).expect_err("invalid");
    assert!(!e.is_missing());
    assert!(e.to_string().contains("wrong type"), "{e}");
    assert!(std::error::Error::source(&e).is_some() && e.backtrace().to_string() != "?");
}

#[then(regex = r#"^the query fails mentioning "([^"]+)"$"#)]
fn then_query_fails(world: &mut LibraryWorld, text: String) {
    world.failed().assert_mentions(&text);
}

#[when(regex = r"^I run the step as a task$")]
async fn when_task(world: &mut LibraryWorld) {
    let error = embedded::run_sql(step(world)).await.expect_err("fails");
    world.data.task_error = Some(format!("{error:?}"));
}

#[then(regex = r"^the task fails (retryably|permanently)$")]
fn then_task_fails(world: &mut LibraryWorld, how: String) {
    let error = world.data.task_error.as_ref().expect("task error");
    let retryable = format!("retryable: {}", how == "retryably");
    assert!(error.contains(&retryable), "{error}");
}
