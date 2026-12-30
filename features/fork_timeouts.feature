Feature: Time limits mean the same everywhere, and cover setting up a connection

  An abort timeout of 0 is none. A consumer that never accepts the connection is given up like
  one that stops reading, and a TLS source that never answers does not keep others out.

  Scenario: An abort timeout of 0 does not end a transfer that pauses
    Given a diode to a consumer, with an abort timeout of 0 seconds
    When a source pauses for 3 seconds in the middle of a transfer
    Then the consumer gets the whole transfer
    And the receiver counts 1 started, 1 finished, 0 aborted and 0 active

  Scenario Outline: A <kind> consumer that never accepts the connection is given up
    Given a diode to a <kind> consumer that accepts no connection, with an abort timeout of 1 seconds and one client at a time
    When a source sends 100 kB to the consumer that does not accept
    Then lidi-receive logs within 4 seconds that the consumer did not accept the connection for 1 seconds
    And the receiver counts 1 started, 0 finished, 1 aborted and 0 active
    And once the consumer accepts, the next transfer arrives complete

    Examples:
      | kind |
      | TCP  |
      | TLS  |
      | Unix |

  Scenario: A TLS source that never answers the handshake does not keep others out
    Given a diode with a TLS source port and a consumer
    When a source connects to the TLS port and says nothing
    Then a transfer from another TLS source arrives complete within 8 seconds
