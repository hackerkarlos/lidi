Feature: A receiver worker cleans up only its own transfer

  lidi-send numbers its clients from 0 every time it starts, and a worker of lidi-receive can
  end long after its transfer was given up: it must leave alone whatever uses its client
  number by then.

  Scenario Outline: The worker of a transfer from before a restart of lidi-send ends <how>
    Given a metered diode with a consumer that holds its first connection
    When a transfer of 8 MB fills the held connection
    And the metered lidi-send is restarted
    And a second transfer is under way
    Then the receiver counts 2 started, 0 finished, 0 aborted and 2 active
    When the held consumer <release>
    And the second source sends the rest and closes
    Then the second consumer connection gets the whole transfer
    And the receiver counts 2 started, 1 finished, 1 aborted and 0 active

    Examples:
      | how              | release               |
      | with a failure   | closes its connection |
      | without a failure | reads again          |

  # The client number is a 16 bit one, reused after 65536 transfers. Here the link renumbers
  # the second client to 0 to get there at once.
  Scenario: A new transfer takes the client number of one whose end was lost
    Given a metered diode with two endpoints, whose link loses the end of client 0 and renumbers client 1 to 0
    When the first transfer is sent to the first endpoint and its end is lost
    Then the receiver counts 1 started, 0 finished, 0 aborted and 1 active
    When a second transfer is sent to the second endpoint
    Then the second consumer gets exactly the second transfer
    And the first consumer sees a reset and nothing of the second transfer
    And the receiver counts 2 started, 1 finished, 1 aborted and 0 active
