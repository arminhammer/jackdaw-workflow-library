Feature: In-process DuckDB SQL step and pipeline workflows
  As a workflow author
  I want to run templated DuckDB SQL steps and compose them into pipelines
  So that data processing workflows are durable and idempotent

  Scenario: Render a template with Raw, Path, and Files values
    When I render "SELECT @N@ FROM '@FILE@', [@FILES@], @N@" with
      """
      {"N": {"Raw": "42"}, "FILE": {"Path": "a'b"}, "FILES": {"Files": ["x", "y'z"]}}
      """
    Then the rendered SQL is "SELECT 42 FROM 'a''b', ['x', 'y''z'], 42"

  Scenario: A placeholder without a value is named
    When I render "@A@ @B@" with
      """
      {"A": {"Raw": "1"}}
      """
    Then rendering fails naming the missing placeholder "B"
    And the failure mentions "missing placeholder B"
    And the failure carries a backtrace and no cause

  Scenario: A value the template does not use is rejected
    When I render "SELECT 1" with
      """
      {"A": {"Raw": "1"}}
      """
    Then rendering fails with no missing placeholder
    And the failure mentions "unused value A"

  Scenario: Run a SQL step and skip it once its outputs exist
    Given a step "step1" writing "out.parquet" with SQL "COPY (SELECT 1 AS id) TO 'out.parquet'"
    When I run the step workflow
    Then the step ran
    And the file "out.parquet" exists
    And there is no file "logs/step1.running"
    Given a step "step1" writing "out.parquet" with SQL "INVALID SQL THAT SHOULD NOT RUN"
    When I run the step workflow
    Then the step was skipped in no time

  Scenario: A step without outputs always runs
    Given a step "always" writing nothing with SQL "SELECT 'logged-row' AS v"
    When I run the step workflow
    And I run the step workflow
    Then the step ran
    And the file "logs/always.log" mentions "logged-row"

  Scenario: Redo a step when a stale running marker is present
    Given the file "logs/step2.running" holding ""
    And the file "out2.parquet" holding "corrupt-partial"
    And a step "step2" writing "out2.parquet" with SQL "COPY (SELECT 99) TO 'out2.parquet'"
    When I run the step workflow
    Then the step ran

  Scenario: A failing statement is retryable and leaves the running marker
    Given a step "bad" writing "o.csv" with SQL "COPY (SELECT 1) TO 'o.csv'; SELECT * FROM nowhere"
    When I run the step
    Then the step fails retryably mentioning "nowhere"
    And there is no file "o.csv"
    And the file "logs/bad.running" exists
    And the file "logs/bad.log" mentions "nowhere"

  Scenario: A step that does not write its outputs fails permanently
    Given a step "lazy" writing "never.parquet" with SQL "SELECT 1"
    When I run the step
    Then the step fails permanently mentioning "without writing never.parquet"

  Scenario: Partial outputs are removed when another output is missing
    Given a step "half" writing "a.csv, b.csv" with SQL "COPY (SELECT 1) TO 'a.csv'"
    When I run the step
    Then the step fails permanently mentioning "without writing b.csv"
    And there is no file "a.csv"

  Scenario: An unusable environment name fails permanently
    Given a step "env" writing nothing with SQL "SELECT 1"
    And the step has the environment "BAD-NAME" set to "1"
    When I run the step
    Then the step fails permanently mentioning "bad parameter name"

  Scenario: An output that cannot be removed is logged, not fatal to cleanup
    Given the file "stuck/inside" holding "x"
    And the file "logs/stuck.running" holding ""
    And a step "stuck" writing "stuck" with SQL "SELECT * FROM nowhere"
    When I run the step capturing telemetry
    Then a warning "could not remove file" was logged

  Scenario: A step directory that cannot be written is retryable
    Given the file "logs" holding "a file, not a directory"
    And a step "io" writing nothing with SQL "SELECT 1"
    When I run the step
    Then the step fails retryably mentioning "logs"

  Scenario: A step whose directory does not exist for DuckDB is retryable
    Given a step "nospill" writing nothing with SQL "SELECT 1"
    And the step spills into a path under the file "blocker"
    When I run the step
    Then the step fails retryably mentioning "cannot start a DuckDB session"

  Scenario: Environment, memory and spill settings reach the SQL
    Given a step "vars" writing "v.csv" with SQL "COPY (SELECT getvariable('env_region') AS r, getvariable('env_duckdb_memory') AS m, getvariable('env_duckdb_temp') LIKE '%spill' AS t, current_setting('memory_limit') AS l) TO 'v.csv'"
    And the step has the environment "REGION" set to "north"
    And the step has a memory limit of "1GiB" and spills into "spill"
    When I run the step
    Then the step ran
    And the file "v.csv" mentions "north,1GiB,true,1.0 GiB"

  Scenario: A named template from the caller's table is rendered
    When I run the embedded template "answer" with N = "41"
    Then the file "answer.parquet" exists
    And the embedded template "answer" is known and "nope" is not

  Scenario: An unknown template fails permanently
    Given a step "tpl" writing nothing with SQL "unused"
    And the step uses the template "nope"
    When I run the step
    Then the step fails permanently mentioning "no SQL template nope"

  Scenario: A template without its values fails permanently
    Given a step "tpl" writing nothing with SQL "SELECT @N@"
    When I run the step
    Then the step fails permanently mentioning "SQL step tpl: the template's placeholder @N@"

  Scenario Outline: A task reports whether its failure may be retried
    Given a step "task" writing nothing with SQL "<sql>"
    When I run the step as a task
    Then the task fails <how>

    Examples:
      | sql                   | how         |
      | SELECT * FROM nowhere | retryably   |
      | SELECT @N@            | permanently |

  Scenario: Compose steps in a pipeline
    When I run a pipeline that writes "stage1.parquet" then doubles it into "stage2.parquet"
    Then the pipeline ran 2 steps
    And the file "stage2.parquet" exists

  Scenario: A query returns JSON rows with typed values
    When I query
      """
      SELECT NULL AS "null", true AS "bool", (-1)::TINYINT AS i8, 2::SMALLINT AS i16, 3::INTEGER AS i32,
             4::BIGINT AS i64, 5::UTINYINT AS u8, 6::USMALLINT AS u16, 7::UINTEGER AS u32, 8::UBIGINT AS u64,
             9::HUGEINT AS huge, 170141183460469231731687303715884105727::HUGEINT AS bighuge,
             10::UHUGEINT AS uhuge, 340282366920938463463374607431768211455::UHUGEINT AS biguhuge,
             1.5::FLOAT AS f32, 2.5::DOUBLE AS f64, 'nan'::DOUBLE AS nan, 'hi' AS text, DATE '2020-01-01' AS other
      """
    Then the only row is
      """
      {"null": null, "bool": true, "i8": -1, "i16": 2, "i32": 3, "i64": 4, "u8": 5, "u16": 6, "u32": 7, "u64": 8,
       "huge": 9, "bighuge": "170141183460469231731687303715884105727", "uhuge": 10,
       "biguhuge": "340282366920938463463374607431768211455", "f32": 1.5, "f64": 2.5, "nan": null, "text": "hi",
       "other": "Date32(18262)"}
      """
    And the column "i32" reads as the number 3
    And reading the column "absent" fails as missing
    And reading the column "text" as a number fails

  Scenario: A failing query is retryable
    When I query
      """
      SELECT * FROM nowhere
      """
    Then the query fails mentioning "nowhere"

  Scenario: A query in a missing directory fails
    When I query in a missing directory
    Then the query fails mentioning "cannot enter"
