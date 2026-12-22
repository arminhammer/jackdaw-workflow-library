Feature: DuckDB connections, scripts and sessions
  As a library user
  I want connections, scripts and cancellable sessions with clear failures
  So that I can drive DuckDB directly

  Scenario: A configured connection applies its settings
    When I connect with 2 threads, a "1GiB" memory limit and a spill directory "spill"
    Then the setting "threads" is "2"
    And the setting "memory_limit" is "1.0 GiB"
    And the setting "temp_directory" ends with "spill"
    And the file "spill" exists

  Scenario Outline: A bad setting is reported
    When I connect with a bad <setting>
    Then connecting fails mentioning "<reason>"

    Examples:
      | setting             | reason                              |
      | memory limit        | cannot configure DuckDB (memory_limit) |
      | spill directory     | blocker                             |
      | extension directory | cannot open DuckDB                  |

  Scenario Outline: An extension that cannot be installed names itself and the cache
    When I connect with the extension "<name>" into an unusable directory
    Then connecting fails as an extension error mentioning "DuckDB extension <name>"
    And the failure mentions "extensions are cached in"

    Examples:
      | name    |
      | spatial |
      | httpfs  |
      | h3      |

  Scenario: A custom extension repository is used
    When I connect with the extension "spatial" from an empty repository
    Then connecting fails as an extension error mentioning "empty-repo"

  Scenario: The default extension cache is under the home directory
    Then with HOME "/home/someone" the extension cache is "/home/someone/.duckdb/extensions"
    And a configured extension directory is used as the cache

  Scenario: The linked library reports its version
    Then the DuckDB version starts with "v"

  Scenario: Bound parameters keep their types
    When I run a script reading the parameters back
      """
      SELECT getvariable('t') || '|' || getvariable('o') AS text, getvariable('i') + 1 AS i,
             getvariable('d') * 2 AS d, NOT getvariable('b') AS b
      """
    Then the last rows are "ab|cd,42,3.0,false"

  Scenario Outline: A parameter name must be an identifier
    When I bind a parameter named "<name>"
    Then the script fails as a bad parameter

    Examples:
      | name |
      |      |
      | 1a   |
      | a-b  |

  Scenario: Underscores and digits are allowed in parameter names
    When I bind a parameter named "_a1"
    Then the script succeeds

  Scenario Outline: A script is split on statement boundaries only
    When I split the script <script>
    Then the statements are <statements>

    Examples:
      | script                                   | statements                                |
      | "SELECT 1; SELECT 2"                     | ["SELECT 1", "SELECT 2"]                  |
      | "SELECT ';' AS a, \\";\\" FROM t;"         | ["SELECT ';' AS a, \\";\\" FROM t"]         |
      | "SELECT 'it''s;'; SELECT 2"              | ["SELECT 'it''s;'", "SELECT 2"]           |
      | "-- a;b\\nSELECT 1; -- done"              | ["-- a;b\\nSELECT 1"]                      |
      | "SELECT 1 /* ; */ + 1; /* done */"       | ["SELECT 1 /* ; */ + 1"]                  |
      | "SELECT $$a;b$$; SELECT é"               | ["SELECT $$a;b$$", "SELECT é"]            |
      | "SELECT 'open; SELECT 2"                 | ["SELECT 'open; SELECT 2"]                |
      | " ; ;\\n"                                 | []                                        |

  Scenario: A script logs the tables of its row-returning statements
    When I run the script
      """
      CREATE TABLE t AS SELECT 'created' AS v;
      INSERT INTO t VALUES ('inserted');
      SET threads = 1;
      COPY t TO 't.csv';
      SELECT v FROM t ORDER BY v;
      SELECT v FROM t WHERE false;
      DROP TABLE t
      """
    Then the script ran 7 statements
    And the log shows "inserted" once
    And the last rows are "created;inserted"
    And the log does not show "Count"

  Scenario: Timestamps render in a named time zone
    When I run the script
      """
      SET TimeZone = 'Europe/Paris';
      SELECT TIMESTAMPTZ '2020-01-01 00:00:00+00' AS t
      """
    Then the last rows are "2020-01-01T01:00:00+01:00"

  Scenario: Only the first rows of a large result are kept
    When I run the script
      """
      SELECT * FROM range(100000)
      """
    Then 200 rows are kept

  Scenario: A statement returning no rows logs nothing
    When I run the script
      """
      SELECT 1 WHERE false
      """
    Then the log is empty

  Scenario: Batches after the row limit are dropped from the log
    When I run the script
      """
      SET threads = 1;
      SELECT range AS i FROM range(200) UNION ALL SELECT 987654
      """
    Then the log does not contain "987654"

  Scenario: A script file is run
    Given the file "q.sql" holding "SELECT 'from-file' AS v"
    When I run the script file "q.sql"
    Then the last rows are "from-file"

  Scenario: A missing script file is reported
    When I run the script file "absent.sql"
    Then the script fails mentioning "cannot read"

  Scenario: A long failing statement is shortened in the error
    When I run a failing statement of 400 characters
    Then the script fails with the statement cut to 300 characters

  Scenario: Arrow batches are streamed without collecting
    When I stream "SELECT * FROM range(5000)"
    Then 5000 rows arrived in several batches

  Scenario: A failing stream reports the query
    When I stream "SELECT * FROM nowhere"
    Then streaming fails mentioning "query failed: SELECT * FROM nowhere"

  Scenario: A query result is copied to Parquet
    When I copy "SELECT * FROM range(3)" to "c.parquet" with compression "zstd"
    Then 3 rows were copied
    And the file "c.parquet" exists

  Scenario: A bad compression name is rejected before running
    When I copy "SELECT 1" to "c.parquet" with compression "x)"
    Then the copy is rejected for its compression

  Scenario: A failing copy removes the partial file
    Given the file "c.parquet" holding "partial"
    When I copy "SELECT * FROM nowhere" to "c.parquet" with compression "zstd"
    Then the copy fails mentioning "copy failed"
    And there is no file "c.parquet"

  Scenario: Session starts are counted per directory
    Then starts noted twice in one directory are counted as 2 and elsewhere as 0

  Scenario: A session runs in its own working directory
    Given the file "marker.txt" holding "here"
    When I read "marker.txt" through a blocking session
    Then the session read "here"
    And the process working directory is unchanged

  Scenario: Without per-thread directories the process directory is borrowed and restored
    Given the file "marker.txt" holding "here"
    When I read "marker.txt" through a session in a sandbox that forbids unshare
    Then the session read "here"
    And the process working directory is unchanged

  Scenario Outline: A panicking session closure is an error
    When a <kind> session closure panics
    Then the session fails as a panic

    Examples:
      | kind     |
      | blocking |
      | async    |

  Scenario: Dropping a session interrupts its query
    When I drop a session while its query is running
    Then the query reports that it was interrupted

  Scenario: Dropping a streaming session interrupts it
    When I drop a session while it is streaming
    Then the query reports that it was interrupted

  Scenario: Dropping a SQL step removes its partial output
    When I drop a SQL step while its query is running
    Then there is no file "partial.csv"

  Scenario: A session dropped before it opens never runs its closure
    When I drop a session before it opens
    Then its closure never runs
