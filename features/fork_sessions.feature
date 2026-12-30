Feature: What is left of an old session does not touch the new one

  Each UDP port has its own worker. After a restart of lidi-send, one of them can still hold a
  block of the old session while the others already work on the new one.

  Scenario: A port gives up a block of the old session during a transfer of the new one
    Given a receiver on two ports, one of which holds part of a block of an old session
    When a new lidi-send on the other port has a transfer under way
    And the reset timeout of the first port passes
    And the source sends the rest and closes
    Then the consumer gets the whole transfer of the new session
    And lidi_receive_blocks_decode_failed is 1
    And the receiver counts 1 started, 1 finished, 0 aborted and 0 active
