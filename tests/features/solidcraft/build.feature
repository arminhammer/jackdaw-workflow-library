Feature: Building a part through the SolidCraft MCP server
  As an agent writing CAD command scripts
  I want a script turned into checked exports, measurements and a preview
  So that I can act on a precise failure or use the part

  # Every scenario here talks to a fake MCP server over stdio; SolidCraft is not needed.

  Scenario: Build a part, export it, measure it and render a preview
    Given a run folder
    And a fake SolidCraft server that behaves "ok"
    And a cube script of 15 mm
    When I run the BuildPart workflow
    Then the build succeeds with 1 body of 3375 mm³ sized 15 by 15 by 15
    And the run folder holds "part.sc, part.step, part.stl, part.3mf, part.png" and nothing else
    And the preview is 960 by 600 pixels

  Scenario: The server is confined to the run folder
    Given a run folder
    And a fake SolidCraft server that behaves "ok"
    And a cube script of 15 mm
    When I run the BuildPart workflow
    Then the server was started in the run folder, allowed only it, with "strict" parameter checks

  Scenario: A script that writes outside the run folder is refused by the server
    Given a run folder
    And a fake SolidCraft server that behaves "ok"
    And a script that exports to a file outside the run folder
    When I run the BuildPart workflow
    Then the failure is "step" at step 4 of command "file.export"
    And the failure message mentions "outside the folders"
    And nothing was written outside the run folder

  Scenario: A script file, chosen formats, mesh quality and no preview
    Given a run folder
    And a fake SolidCraft server that behaves "ok"
    And a script file with a cube of 10 mm
    When I run the BuildPart workflow exporting only "stl" at "finest" quality without a preview
    Then the build succeeds with 1 body of 1000 mm³ sized 10 by 10 by 10
    And the run folder holds "part.sc, part.stl" and nothing else
    And the server exported the mesh with quality "finest"

  Scenario: A failing step is a typed failure an agent can fix
    Given a run folder
    And a fake SolidCraft server that behaves "ok"
    And a script whose extrude distance is "abc"
    When I run the BuildPart workflow
    Then the failure is "step" at step 3 of command "solid.extrude"
    And the failure message mentions "unknown parameter `abc`"
    And the failure says 3 commands completed and were rolled back
    And the failure is not retryable
    And the run folder holds "" and nothing else

  Scenario: A failed build keeps the earlier outputs
    Given a run folder
    And an earlier export "part.step" containing "previous good part"
    And a fake SolidCraft server that behaves "no-file"
    And a cube script of 15 mm
    When I run the BuildPart workflow
    Then the failure is "output"
    And the file "part.step" still contains "previous good part"
    And the run folder holds "part.step" and nothing else

  Scenario Outline: Server failures are typed
    Given a run folder
    And a fake SolidCraft server that behaves "<mode>"
    And a cube script of 15 mm
    When I run the BuildPart workflow
    Then the failure is "<code>"
    And the failure message mentions "<text>"
    And the failure is <retry>
    And the run folder holds "" and nothing else

    Examples:
      | mode        | code         | text                  | retry         |
      | tool-error  | tool         | export exploded       | not retryable |
      | protocol    | protocol     | no such tool          | not retryable |
      | empty       | empty_design | no bodies             | not retryable |
      | no-file     | output       | wrote no file         | not retryable |
      | truncated   | output       | not a complete        | not retryable |
      | not-json    | output       | not a JSON object     | not retryable |
      | not-png     | output       | is not a PNG          | not retryable |
      | crash       | connection   | batch                 | retryable     |

  Scenario: A server that hangs is stopped after the time limit
    Given a run folder
    And a fake SolidCraft server that behaves "hang"
    And a cube script of 15 mm
    When I run the BuildPart workflow with a 1 second limit
    Then the failure is "timeout"
    And the failure message mentions "batch"
    And the failure is retryable

  Scenario: A binary that cannot be started is a configuration failure
    Given a run folder
    And a SolidCraft binary that does not exist
    And a cube script of 15 mm
    When I run the BuildPart workflow
    Then the failure is "start"
    And the failure is not retryable

  Scenario Outline: Bad requests are rejected before the server is started
    Given a run folder
    And a fake SolidCraft server that behaves "ok"
    And <script>
    When I run the BuildPart workflow named "<name>"
    Then the failure is "invalid_input"
    And the failure message mentions "<text>"
    And the server was never started

    Examples:
      | script                                  | name       | text        |
      | a cube script of 15 mm                  | ../escape  | name        |
      | a cube script of 15 mm                  | .hidden    | name        |
      | an empty script                         | part       | no commands |
      | a script file with a misspelt step key  | part       | parms       |
