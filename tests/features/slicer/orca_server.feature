Feature: The orca-mcp server wrapping the OrcaSlicer CLI
  As a workflow author
  I want the bundled MCP server to hand the slicer fully resolved presets
  So that headless slices keep the printer's own start and end G-code

  # The real orca-mcp binary runs here, driving a fake slicer script.

  Scenario: Presets are flattened with their template G-code and passed to the CLI
    Given a model file "part.stl"
    And a preset directory for the A1 mini
    And a fake OrcaSlicer CLI that behaves "ok"
    When I slice through the orca-mcp server for AMS slot 3
    Then the slice succeeds with 2246 seconds and 11.53 grams
    And the sliced file exists and records AMS slot 3
    And the sliced file names printer model "N1" and filament id "GFA00"
    And the CLI received the template start G-code and bed type "Textured PEI Plate"
    And the CLI was run with "--slice" "0" and "--export-3mf"

  Scenario: A failing CLI is reported as a tool error
    Given a model file "part.stl"
    And a preset directory for the A1 mini
    And a fake OrcaSlicer CLI that behaves "fail"
    When I slice through the orca-mcp server for AMS slot 1
    Then the slice fails mentioning "isError"
    And the slice fails mentioning "nothing to be sliced"
    And no sliced file is left behind

  Scenario: Missing template G-code fails the guard
    Given a model file "part.stl"
    And a preset directory for the A1 mini without template G-code
    And a fake OrcaSlicer CLI that behaves "ok"
    When I slice through the orca-mcp server for AMS slot 1
    Then the slice fails mentioning "A1 mini start G-code"
    And no sliced file is left behind

  Scenario Outline: Presets that cannot be used are reported
    Given a model file "part.stl"
    And a preset directory for the A1 mini
    And a fake OrcaSlicer CLI that behaves "ok"
    When I slice through the orca-mcp server with filament "<filament>" of type "<type>"
    Then the slice fails mentioning "<problem>"
    And no sliced file is left behind

    Examples:
      | filament      | type | problem                |
      | Missing PLA   |      | preset not found       |
      | ../escape     |      | invalid preset name    |
      | Fake PLA      | PETG | filament type mismatch |
