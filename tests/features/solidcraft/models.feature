Feature: Listing tools and working on existing models
  As a workflow author
  I want to ask the SolidCraft server what it offers and to reuse a built design
  So that exporting, measuring and rendering can be separate steps

  Scenario: List the server's tools
    Given a run folder
    And a fake SolidCraft server that behaves "ok"
    When I run the ListCadTools workflow
    Then the tools include "batch, export, measure, screenshot" with argument schemas

  Scenario Outline: Export an existing model
    Given a run folder
    And a fake SolidCraft server that behaves "ok"
    And a model "<model>" in the run folder
    When I run the ExportModel workflow as "copy"
    Then the exports "copy.step, copy.stl, copy.3mf" exist in the run folder

    Examples:
      | model       |
      | design.sc   |
      | imported.stp |

  Scenario: Measure an existing model
    Given a run folder
    And a fake SolidCraft server that behaves "ok"
    And a model "design.sc" in the run folder
    When I run the MeasureModel workflow
    Then the measurement is 3375 mm³ sized 15 by 15 by 15

  Scenario: Render an existing model
    Given a run folder
    And a fake SolidCraft server that behaves "ok"
    And a model "design.sc" in the run folder
    When I run the RenderPreview workflow as "look" at 320 by 240
    Then the preview is 320 by 240 pixels
    And the exports "look.png" exist in the run folder

  Scenario: A design with failed features is not measured
    Given a run folder
    And a fake SolidCraft server that behaves "broken-design"
    And a model "design.sc" in the run folder
    When I run the MeasureModel workflow
    Then the failure is "tool"
    And the failure message mentions "failed features"

  Scenario Outline: Models must be inside the run folder
    Given a run folder
    And a fake SolidCraft server that behaves "ok"
    And <model>
    When I run the MeasureModel workflow
    Then the failure is "invalid_input"
    And the failure message mentions "<text>"
    And the server was never started

    Examples:
      | model                                       | text            |
      | a model outside the run folder              | outside         |
      | a link in the run folder to an outside file | outside         |
      | a missing model                             | not found       |
      | a model "notes.txt" in the run folder       | unsupported     |

  Scenario: An export may not overwrite its model
    Given a run folder
    And a fake SolidCraft server that behaves "ok"
    And a model "copy.step" in the run folder
    When I run the ExportModel workflow as "copy"
    Then the failure is "invalid_input"
    And the failure message mentions "overwrite"
    And the server was never started
