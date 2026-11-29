Feature: Opt-in checks against a real SolidCraft

  # JWL_SOLIDCRAFT=1 SOLIDCRAFT_CLI=/path/to/solidcraft-cli (scripts/install-solidcraft.sh)

  @solidcraft
  Scenario: The real server lists the tools the library calls
    Given a run folder
    And the real SolidCraft server
    When I run the ListCadTools workflow
    Then the tools include "batch, execute, export, measure, open, save, screenshot" with argument schemas

  @solidcraft
  Scenario: A real bracket is built, exported, measured, rendered and reopened
    Given a run folder
    And the real SolidCraft server
    And the bracket script
    When I run the BuildPart workflow
    Then the build succeeds with 1 body of 13825.0885 mm³ sized 40 by 60 by 40
    And the run folder holds "part.sc, part.step, part.stl, part.3mf, part.png" and nothing else
    And the preview is 960 by 600 pixels
    When I measure the exported "part.step"
    Then the measurement is 13825.0885 mm³ sized 40 by 60 by 40
    When I export the built design as "again" at "fine" quality
    Then the exports "again.step, again.stl, again.3mf" exist in the run folder
    When I render the exported "part.stl" as "mesh"
    Then the exports "mesh.png" exist in the run folder

  @solidcraft
  Scenario: A real failing step names the command
    Given a run folder
    And the real SolidCraft server
    And a script whose extrude distance is "abc"
    When I run the BuildPart workflow
    Then the failure is "step" at step 3 of command "solid.extrude"
    And the failure message mentions "unknown parameter `abc`"
    And the run folder holds "" and nothing else

  @solidcraft
  Scenario: A real misspelt parameter fails under strict checks
    Given a run folder
    And the real SolidCraft server
    And a script with a misspelt parameter
    When I run the BuildPart workflow
    Then the failure is "step" at step 0 of command "sketch.create"
    And the failure message mentions "unknown key"

  @solidcraft
  Scenario: The real server refuses to write outside the run folder
    Given a run folder
    And the real SolidCraft server
    And a script that exports to a file outside the run folder
    When I run the BuildPart workflow
    Then the failure is "step" at step 4 of command "file.export"
    And the failure message mentions "outside the folders"
    And nothing was written outside the run folder
