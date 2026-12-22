@serial
Feature: Telemetry for DuckDB SQL steps
  As an operator
  I want spans and metrics describing what each step cost
  So that I can find the expensive ones

  Scenario: Nothing is recorded while telemetry is off
    Given telemetry is off
    And a step "quiet" writing nothing with SQL "SELECT 1"
    When I run the step capturing telemetry
    Then there is no span for "quiet"
    And no sampler was started
    And no span is created for a step

  Scenario: A successful step records its cost
    Given telemetry is on
    And a step "cost_0123456789abcde" writing "c.parquet" with SQL "CREATE TABLE t AS SELECT range AS i FROM range(100000); COPY (SELECT i FROM t ORDER BY hash(i)) TO 'c.parquet'"
    When I run the step capturing telemetry
    Then a sampler was started
    And the span for "cost_0123456789abcde" has step "cost"
    And the span records rows_out 100000
    And the span records positive "duckdb_memory_peak_bytes, bytes_written, cpu_time_s, wall_s, parallelism, rows_scanned, seconds"
    And the metric "pipeline_sql_step_duration_seconds" was recorded for "cost"
    And the metric "pipeline_sql_step_cpu_seconds" was recorded for "cost"
    And the metric "pipeline_sql_step_bytes_written_total" was recorded for "cost"
    And no operator events were logged
    And no warning "could not remove file" was logged

  Scenario: A skipped step is counted
    Given telemetry is on
    And the file "done.csv" holding "x"
    And a step "again" writing "done.csv" with SQL "unused"
    When I run the step capturing telemetry
    Then the span for "again" has skipped "true"
    And the metric "pipeline_sql_steps_skipped_total" was recorded for "again"

  Scenario: A failed step is marked
    Given telemetry is on
    And a step "broken" writing nothing with SQL "SELECT * FROM nowhere"
    When I run the step capturing telemetry
    Then the span for "broken" has failed "true"
    And a warning "sql step failed" was logged
    And the warning's error ends with the last 2 lines mentioning "nowhere"

  Scenario: A step with no statements records no CPU time
    Given telemetry is on
    And a step "empty" writing nothing with SQL "-- nothing to do"
    When I run the step capturing telemetry
    Then the metric "pipeline_sql_step_duration_seconds" was recorded for "empty"
    And the metric "pipeline_sql_step_cpu_seconds" was not recorded for "empty"

  Scenario: Operator events are opted into programmatically
    Given telemetry is on
    And operator profiling is on
    And a step "ops" writing nothing with SQL "SELECT count(*) FROM range(1000)"
    When I run the step capturing telemetry
    Then operator events were logged

  Scenario Outline: Operator events are opted into through the environment
    Given telemetry is on
    Then with PIPELINE_SQL_PROFILE "<value>" operator profiling is <state>

    Examples:
      | value | state |
      | 1     | on    |
      | 0     | off   |
      |       | off   |

  Scenario: Operator events can be sampled
    Given telemetry is on
    Then profiling every "3" steps selects 2 of 6 steps
    And profiling every "0" steps selects 6 of 6 steps

  Scenario: Uptime and time to first batch are measured
    Given telemetry is on
    Then the uptime grows
    And the first batch is noted once

  Scenario: Memory and spill are sampled while a step runs
    Given telemetry is on
    Then sampling a connection that spills reports memory and spill

  Scenario Outline: A batch suffix is stripped from a step name
    Then the step base of "<name>" is "<base>"

    Examples:
      | name                          | base                   |
      | load_0123456789abcde          | load                   |
      | load_0123456789abcde_retry    | load                   |
      | a_b_0123456789ABCDE           | a_b                    |
      | load_0123456789abcd           | load_0123456789abcd    |
      | load_0123456789abcdef         | load_0123456789abcdef  |
      | load_0123456789abcdg          | load_0123456789abcdg   |
      | plain                         | plain                  |

  Scenario: A query profile is parsed
    When I parse the profile
      """
      {"query": {"cpu_time": 3.0, "total_time": 1.5, "total_rows_scanned": 7},
       "system": {"peak_buffer_memory": 11, "peak_temp_dir_size": 13},
       "io": {"total_bytes_read": 17, "total_bytes_written": 19},
       "operator": [{"type": "A", "timing": 0.1, "intermediate_rows": 1, "children": [
           {"type": "B", "timing": 0.6, "intermediate_rows": 2}, {"type": "C", "timing": 0.5},
           {"type": "D", "timing": 0.4}, {"type": "E", "timing": 0.3}, {"type": "F", "timing": 0.2}]}]}
      """
    Then two such profiles add up to cpu 6, wall 3, buffer 11, temp 13, read 34, written 38, scanned 14
    And the parallelism is 2
    And the slowest operators are "B 2, C 0, D 0, E 0, F 0"

  Scenario: A document without a query is not a profile
    Then parsing a profile without a query yields nothing
    And the parallelism of an empty profile is 0
