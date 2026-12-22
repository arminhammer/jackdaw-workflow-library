Feature: Resumable and multi-source file fetching
  As a workflow author
  I want to fetch files from HTTP(S) mirrors or local paths into a destination
  So that workflows can reliably acquire inputs with deduplication and checksum verification

  Scenario: Fetch a single HTTP file
    Given the server serves "/hello.txt" as "hello world"
    When I fetch "/hello.txt" into "out/hello.txt"
    Then the fetch transfers 11 bytes
    And the file "out/hello.txt" contains "hello world"
    And there is no file "out/hello.txt.part"

  Scenario: Skip fetching when the destination already exists
    Given the server serves "/cached.txt" as "fresh"
    And the file "out/cached.txt" holding "already-here"
    When I fetch "/cached.txt" into "out/cached.txt"
    Then the fetch reuses 12 bytes
    And the file "out/cached.txt" contains "already-here"

  Scenario: Overwrite an existing destination on request
    Given the server serves "/new.txt" as "fresh"
    And the file "out/new.txt" holding "already-here"
    When I fetch "/new.txt" into "out/new.txt" with
      """
      {"overwrite": true, "user_agent": "jwl-test", "max_connections": 0}
      """
    Then the fetch transfers 5 bytes
    And the file "out/new.txt" contains "fresh"
    And the server saw the user agent "jwl-test"

  Scenario: Fetch from a fallback mirror when the primary URL fails
    Given the server answers "/primary.bin" with status 503
    And the server serves "/mirror.bin" as "mirror-payload"
    When I fetch "/primary.bin" mirrored at "/mirror.bin" into "out/mirror.bin"
    Then the fetch transfers 14 bytes
    And the file "out/mirror.bin" contains "mirror-payload"

  Scenario: A wrong SHA-256 fails permanently and leaves nothing behind
    Given the server serves "/verified.txt" as "verified-data"
    When I fetch "/verified.txt" into "out/verified.txt" expecting an all-zero sha256
    Then the fetch fails permanently mentioning "Checksum"
    And there is no file "out/verified.txt"
    And there is no file "out/verified.txt.part"

  Scenario: A correct SHA-256 passes
    Given the server serves "/verified.txt" as "hello world"
    When I fetch "/verified.txt" into "out/verified.txt" expecting the sha256 "b94d27b9934d3e08a52e52d7da7dabfac484efe37a5380ee9088f7ace2efcde9"
    Then the fetch transfers 11 bytes

  Scenario: A server error on the only source may be retried
    Given the server answers "/down" with status 503
    When I fetch "/down" into "out/down"
    Then the fetch fails retryably mentioning "503"

  Scenario: A transfer that stalls times out
    Given the server never answers "/slow"
    When I fetch "/slow" into "out/slow" with
      """
      {"timeout_s": 0.0}
      """
    Then the fetch fails retryably mentioning "timed out after 0.0s"

  Scenario Outline: An unusable specification is rejected
    When I fetch the specification
      """
      <spec>
      """
    Then the fetch is rejected as invalid mentioning "<reason>"

    Examples:
      | spec                                                        | reason                  |
      | {"sources": [], "dest": "x"}                                | at least one source URI |
      | {"sources": ["http://127.0.0.1:9/x"], "dest": ".."}         | has no file name        |
      | {"sources": ["http://127.0.0.1:9/x"], "dest": "x", "timeout_s": 1e300} | timeout_s    |

  Scenario: A URL the engine cannot start is reported with its cause
    When I fetch the specification
      """
      {"sources": ["http://"], "dest": "x"}
      """
    Then the fetch fails retryably mentioning "download engine"
    And the failure carries a backtrace and a cause

  Scenario Outline: Copy a local file
    Given the file "src/local.txt" holding "local-bytes"
    When I fetch the local file "src/local.txt" as "<form>" into "out/local.txt"
    Then the fetch transfers 11 bytes
    And the file "out/local.txt" contains "local-bytes"

    Examples:
      | form     |
      | file URI |
      | path     |

  Scenario: A missing local file fails permanently
    When I fetch the local file "src/absent" as "path" into "out/absent"
    Then the fetch fails permanently mentioning "copying"

  Scenario: A destination that is a directory cannot be replaced
    Given the file "src/local.txt" holding "local-bytes"
    And the file "out/taken/inside" holding "x"
    When I fetch the local file "src/local.txt" as "path" into "out/taken"
    Then the fetch fails retryably mentioning "moving into place"
    And there is no file "out/taken.part"

  Scenario: A downloaded file that cannot be moved into place is reported
    Given the server serves "/f" as "data"
    And the file "out/taken/inside" holding "x"
    When I fetch "/f" into "out/taken"
    Then the fetch fails retryably mentioning "moving into place"

  Scenario: A destination directory that cannot be created is reported
    Given the file "blocker" holding "x"
    When I fetch the local file "blocker" as "path" into "blocker/out"
    Then the fetch fails retryably mentioning "creating"

  Scenario: Fetch a batch of files
    Given the server serves "/a.txt" as "alpha"
    And the server serves "/b.txt" as "beta"
    When I fetch the batch "/a.txt" and "/b.txt" into "batch"
    Then the batch returns 2 files
    And the file "batch/a.txt" contains "alpha"
    And the file "batch/b.txt" contains "beta"

  Scenario: The workflows run on an engine set up by the library
    Given the file "src/local.txt" holding "local-bytes"
    Then an engine built with the library's registration runs a fetch and a query

  Scenario: Resume a large download that was interrupted in an earlier run
    Given a range-capable server serving 4194304 bytes that stalls after 100000 bytes
    When I fetch it to "out/big.bin" with a 2 second timeout
    Then the fetch fails with a retryable error
    When the server stops stalling and I fetch it to "out/big.bin" again
    Then the file "out/big.bin" holds the served bytes
    And the second run asked only for the bytes it did not have

  Scenario: A wrong checksum does not block the next fetch
    Given a range-capable server serving 1000 bytes
    When I fetch it to "out/small.bin" with a wrong sha256
    Then the ranged fetch fails with a checksum error
    When I fetch it to "out/small.bin" with the right sha256
    Then the file "out/small.bin" holds the served bytes

  Scenario: A leftover partial as long as the file is downloaded afresh
    Given a range-capable server serving 1000 bytes
    And a leftover partial of 1000 junk bytes for "out/full.bin"
    When I fetch it to "out/full.bin" with the right sha256
    Then the file "out/full.bin" holds the served bytes

  Scenario: A stale partial that fails the checksum is downloaded afresh
    Given a range-capable server serving 1000 bytes
    And a leftover partial of 400 junk bytes for "out/stale.bin"
    When I fetch it to "out/stale.bin" with the right sha256
    Then the file "out/stale.bin" holds the served bytes

  Scenario: A segmented download over several connections
    Given a range-capable server serving 4194304 bytes
    When I fetch it to "out/seg.bin" over 4 connections
    Then the file "out/seg.bin" holds the served bytes

  Scenario: A large file comes from a mirror when the primary fails
    Given a range-capable server serving 4194304 bytes
    When I fetch it to "out/mirrored.bin" with a failing primary and that server as mirror
    Then the file "out/mirrored.bin" holds the served bytes
