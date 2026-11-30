Feature: Opt-in checks against real slicer tools

  @sliced_file
  Scenario: A real sliced file passes the guards
    # JWL_SLICED_FILE=/path/to/part.gcode.3mf (an A1 mini slice)
    When I inspect the real sliced file
    Then the real file passes the A1 mini guards with an estimate

  @orca
  Scenario: A real OrcaSlicer slices a real model
    # JWL_ORCA=1 ORCA_SLICER=... ORCA_PROFILES=.../profiles/BBL JWL_ORCA_MODEL=part.stl
    Given the real OrcaSlicer configuration
    When I slice through the orca-mcp server for AMS slot 1
    Then the slice succeeds with an estimate
