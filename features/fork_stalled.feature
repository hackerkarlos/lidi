Feature: A consumer that stops reading does not hold its worker for ever

  With an abort timeout, a consumer that accepts no byte for that long has its transfer failed.
  A consumer that is only slow gets everything.

  Scenario Outline: A <kind> consumer that does not read is released
    Given a diode to a <kind> consumer that holds its first connection, with an abort timeout of 1 seconds and one client at a time
    When a source sends 8 MB to the held connection
    Then lidi-receive logs that the consumer did not read for 1 seconds
    And the held connection ends in <end>
    And the next transfer arrives complete on the same worker
    And the receiver counts 2 started, 1 finished, 1 aborted and 0 active

    Examples:
      | kind | end   |
      | TCP  | reset |
      | TLS  | reset |
      | Unix | eof   |

  Scenario: A TLS consumer that never answers the handshake is released
    Given a diode to a TLS consumer that never answers its first connection, with an abort timeout of 1 seconds and one client at a time
    When a source sends 100000 bytes to the held connection
    Then lidi-receive logs that the consumer did not answer for 1 seconds
    And the next transfer arrives complete on the same worker
    And the receiver counts 2 started, 1 finished, 1 aborted and 0 active

  # The default block size: over TLS one write of a block takes longer than the timeout.
  Scenario Outline: A slow <kind> consumer that keeps reading gets everything
    Given a diode to a <kind> consumer that reads 100 kB/s for 6 seconds, with an abort timeout of 1 seconds
    When a source sends 8 MB to the slow consumer
    Then the slow consumer gets the whole transfer
    And the receiver counts 1 started, 1 finished, 0 aborted and 0 active

    Examples:
      | kind |
      | TCP  |
      | TLS  |
      | Unix |

  Scenario: Every worker is held, and the queue for them is full
    Given a diode to a TCP consumer that holds its first 2 connections, with an abort timeout of 5 seconds, 2 clients at a time and a queue of 1
    When 2 sources each send 8 MB to the held connections
    And 2 more sources each send a transfer
    Then lidi-receive rejects the second of them while the consumers are held
    And the first of them arrives complete
    And another transfer arrives complete
    And the receiver counts 5 started, 2 finished, 3 aborted and 0 active
