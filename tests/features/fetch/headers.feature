Feature: Request headers for sources that need an API key
  As a workflow author
  I want to send headers whose values come from environment variables
  So that workflows can fetch from keyed APIs without the key being stored or leaked

  Scenario: A header read from the environment reaches the source
    Given a recording server "api" serving 1000 bytes
    When I fetch "api" with the key header to "out/feed.zip"
    Then the keyed fetch succeeds and "out/feed.zip" holds the served bytes
    And every request to "api" carried the key

  Scenario: The key is not stored or logged
    Given a recording server "api" serving 1000 bytes
    When I run the FetchFile workflow for "api" with the key header to "out/feed.zip"
    Then the keyed fetch succeeds and "out/feed.zip" holds the served bytes
    And the serialized spec names the variable but not the key
    And the workflow history does not hold the key
    And no log line holds the key

  Scenario: A missing variable fails before any request
    Given a recording server "api" serving 1000 bytes
    When I fetch "api" with a header from the unset variable "JWL_TEST_UNSET_KEY" to "out/feed.zip"
    Then the keyed fetch fails for good, naming "JWL_TEST_UNSET_KEY"
    And "api" got no request

  Scenario: A spec stored before headers existed still works
    Given a recording server "api" serving 1000 bytes
    When I run a stored spec without headers for "api" to "out/feed.zip"
    Then the keyed fetch succeeds and "out/feed.zip" holds the served bytes
    And no request to "api" carried the key
    And a spec without headers serializes without a headers field

  Scenario: A redirect on the same host keeps the header
    Given a recording server "api" serving 1000 bytes
    And "api" redirects "/start" to its own file
    When I fetch "api" path "/start" with the key header to "out/feed.zip"
    Then the keyed fetch succeeds and "out/feed.zip" holds the served bytes
    And every request to "api" carried the key

  Scenario Outline: A redirect to another host drops the header
    Given a recording server "api" serving 1000 bytes
    And a recording server "cdn" serving 1000 bytes
    And "api" redirects "/start" to the file of "cdn" by <host>
    When I fetch "api" path "/start" with the key header to "out/feed.zip"
    Then the keyed fetch succeeds and "out/feed.zip" holds the served bytes
    And every request to "api" carried the key
    And no request to "cdn" carried the key

    Examples:
      | host      |
      | address   |
      | localhost |

  Scenario: A mirror on another host gets no header
    Given a recording server "api" answering 503
    And a recording server "mirror" serving 1000 bytes
    When I fetch "api" with the key header and mirror "mirror" to "out/feed.zip"
    Then the keyed fetch succeeds and "out/feed.zip" holds the served bytes
    And every request to "api" carried the key
    And no request to "mirror" carried the key

  Scenario: A second path on the primary's host gets the header
    Given a recording server "api" serving 1000 bytes
    When I fetch "api" path "/gone" with the key header and mirror "api" to "out/feed.zip"
    Then the keyed fetch succeeds and "out/feed.zip" holds the served bytes
    And every request to "api" carried the key

  Scenario: An interrupted keyed download resumes with the header
    Given a recording server "api" serving 4194304 bytes that stalls after 100000 bytes
    When I fetch "api" with the key header to "out/big.zip" with a 2 second timeout
    Then the keyed fetch fails with a retryable error
    When "api" stops stalling and I fetch it with the key header to "out/big.zip" again
    Then the keyed fetch succeeds and "out/big.zip" holds the served bytes
    And every request to "api" carried the key
    And the last request to "api" asked only for the missing bytes

  Scenario: A redirected range request keeps the range and drops the header
    Given a recording server "api" serving 1000 bytes
    And a recording server "cdn" serving 1000 bytes
    And "api" redirects "/start" to the file of "cdn" by address
    And a partial of the first 400 served bytes for "out/feed.zip"
    When I fetch "api" path "/start" with the key header to "out/feed.zip"
    Then the keyed fetch succeeds and "out/feed.zip" holds the served bytes
    And no request to "cdn" carried the key
    And the last request to "cdn" asked only for the missing bytes

  Scenario Outline: A keyed fetch recovers from a bad partial
    Given a recording server "api" serving 1000 bytes
    And a leftover partial of <size> junk bytes for "out/feed.zip"
    When I fetch "api" with the key header and the right sha256 to "out/feed.zip"
    Then the keyed fetch succeeds and "out/feed.zip" holds the served bytes

    Examples:
      | size |
      | 400  |
      | 1000 |

  Scenario: A keyed fetch with a wrong checksum fails and leaves no file
    Given a recording server "api" serving 1000 bytes
    When I fetch "api" with the key header and a wrong sha256 to "out/feed.zip"
    Then the keyed fetch fails for good, naming "Checksum verification failed"
    And "out/feed.zip" does not exist

  Scenario: Asking for several connections with a header uses one stream
    Given a recording server "api" serving 4194304 bytes
    When I fetch "api" with the key header over 4 connections to "out/big.zip"
    Then the keyed fetch succeeds and "out/big.zip" holds the served bytes
    And every request to "api" carried the key
    And "api" got exactly 1 request

  Scenario: A server that echoes the key cannot put it in the error
    Given a recording server "api" that redirects to an unreachable URL holding the key it received
    When I fetch "api" with the key header to "out/feed.zip"
    Then the keyed fetch fails with an error that does not hold the key
