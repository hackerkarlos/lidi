Feature: Every loss is counted, and nothing else is

  A block counts as lost only if it is not delivered. A transfer whose start never arrived
  shows as one that was started and aborted, however it is given up.

  Scenario: Blocks that are decoded only after a pause do not count as lost
    Given a faulty link
    And 2 packets of data block 5 of client 0 are lost
    And 2 packets of the End block of client 0 are lost
    When a client sends 20 blocks and a half and stops
    Then the first connection is complete
    And no block is counted as lost
    And the link lost the planned packets and nothing else

  Scenario: A block that cannot be decoded after a pause counts as lost once
    Given a faulty link
    And 8 packets of the End block of client 0 are lost
    When a client sends 20 blocks and a half and stops
    Then the first connection is reset with at most the data of 20 blocks
    And 1 block is counted as lost and as not decoded

  Scenario: The start of a transfer is lost: given up after the abort timeout
    Given a diode behind a link that loses the first block, with an abort timeout of 2 seconds
    When a source sends a transfer whose start is lost
    Then lidi-receive logs that client 0 waited for its start for 2 seconds
    And the receiver counts 1 started, 0 finished, 1 aborted and 0 active
    And the consumer got no connection, and gets the next transfer complete
    And the receiver counts 2 started, 1 finished, 1 aborted and 0 active

  Scenario: The start of a transfer is lost, and the source goes on after the abort timeout
    Given a diode behind a link that loses the first block, with an abort timeout of 2 seconds
    When a source whose start is lost sends for 6 seconds
    Then the receiver counts 1 started, 0 finished, 1 aborted and 0 active

  Scenario: The start of a transfer is lost: given up with the session
    Given a diode behind a link that loses the first block, without an abort timeout
    When a source sends a transfer whose start is lost
    Then the receiver counts 0 started, 0 finished, 0 aborted and 0 active
    When lidi-send is restarted and a transfer arrives
    Then the receiver counts 2 started, 1 finished, 1 aborted and 0 active
