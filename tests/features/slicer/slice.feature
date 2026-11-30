Feature: Slicing a model through an OrcaSlicer MCP server
  As a workflow author
  I want to turn a model and printer presets into a checked .gcode.3mf with an estimate
  So that a workflow never hands an unprintable file to a printer

  # Every scenario here talks to a fake MCP server over stdio; no slicer is needed.

  Scenario Outline: Slice a model and report the estimate
    Given a model file "part.<ext>"
    And a fake slicer server that behaves "ok"
    When I run the SliceModel workflow for AMS slot 2
    Then the slice succeeds with 2246 seconds and 11.53 grams
    And the sliced file exists and records AMS slot 2
    And the server was asked for machine "Bambu Lab A1 mini 0.4 nozzle" and AMS slot 2

    Examples:
      | ext  |
      | stl  |
      | 3mf  |
      | step |

  Scenario: A tool result with isError is a failure
    Given a model file "part.stl"
    And a fake slicer server that behaves "tool-error"
    When I run the SliceModel workflow for AMS slot 1
    Then the slice fails mentioning "isError"
    And the slice fails mentioning "slicer exploded"
    And no sliced file is left behind

  Scenario Outline: A slice that fails a G-code guard is an error
    Given a model file "part.stl"
    And a fake slicer server that behaves "<mode>"
    When I run the SliceModel workflow for AMS slot 1
    Then the slice fails mentioning "<problem>"
    And no sliced file is left behind

    Examples:
      | mode            | problem                  |
      | stub-start      | A1 mini start G-code     |
      | no-bed-wait     | M190                     |
      | no-ams-load     | M620 S0A                 |
      | no-ams-finish   | M621 S0A                 |
      | commented-ams   | M620 S0A                 |
      | no-layer-notify | M991                     |
      | no-end          | turn off hotend          |

  Scenario: A rejected slice keeps the earlier good output
    Given a model file "part.stl"
    And an earlier sliced file containing "previous good slice"
    And a fake slicer server that behaves "stub-start"
    When I run the SliceModel workflow for AMS slot 1
    Then the slice fails mentioning "A1 mini start G-code"
    And the earlier sliced file still contains "previous good slice"

  Scenario Outline: Unusable server output is an error
    Given a model file "part.stl"
    And a fake slicer server that behaves "<mode>"
    When I run the SliceModel workflow for AMS slot 2
    Then the slice fails mentioning "<problem>"
    And no sliced file is left behind

    Examples:
      | mode        | problem              |
      | no-file     | wrote no file        |
      | not-a-zip   | not a valid 3MF      |
      | no-estimate | estimate             |
      | wrong-slot  | AMS slot             |
      | two-plates  | exactly one plate    |

  Scenario: A server that hangs times out
    Given a model file "part.stl"
    And a fake slicer server that behaves "hang"
    When I run the SliceModel workflow with a 1 second timeout
    Then the slice fails mentioning "timed out"

  Scenario: A server that cannot be started is an error
    Given a model file "part.stl"
    And a slicer server command that does not exist
    When I run the SliceModel workflow for AMS slot 1
    Then the slice fails mentioning "could not start"

  Scenario Outline: Bad input is rejected before the server is started
    Given a model file "<model>"
    And a fake slicer server that behaves "ok"
    When I run the SliceModel workflow for AMS slot <slot>
    Then the slice fails mentioning "<problem>"
    And the server was never called

    Examples:
      | model    | slot | problem           |
      | part.stl | 0    | AMS slot          |
      | part.stl | 5    | AMS slot          |
      | part.obj | 1    | unsupported model |
