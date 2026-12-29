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

  Scenario: A start block that arrives twice starts one transfer
    Given a metered diode that records its packets
    When a source connects and its transfer starts
    And the start block arrives again after the reset timeout
    And the source sends 1000000 bytes and closes
    Then the only consumer connection gets the whole transfer
    And the receiver counts 1 started, 1 finished, 0 aborted and 0 active
    And lidi-receive logged "already active, ignoring its start block"
