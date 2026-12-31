Feature: lidi-send and lidi-receive expose the transfer metrics that monitoring depends on

  lidi-mirror waits for lidi-send's transfer and packet counters before it sends the next file,
  and takes a missing series to mean that metrics are off. Every transfer that is started ends
  as finished or as aborted, once.

  Scenario: Every series is there, at 0, as soon as a metrics port answers
    When lidi-send and lidi-receive start and are read as soon as they answer
    Then the first page of each metrics port has every series at 0
    And lidi_uptime_seconds reaches 2 on both sides
    And lidi_start_time_seconds stays the time each side was started

  Scenario: A complete and an aborted transfer are each counted once on both sides
    Given a metered diode with a consumer
    When a transfer of 1000000 bytes arrives
    Then each side counts 1 started, 1 finished, 0 aborted and 0 active
    And each side counts 1000000 payload bytes
    And each side counts in lidi_packets_total the UDP datagrams of its own counter
    When a second source sends 5 MB and then resets its connection
    Then each side counts 2 started, 1 finished, 1 aborted and 0 active
    And each side counts in lidi_packets_total the UDP datagrams of its own counter
    And the aborted transfer adds what was written of it to the 1000000 payload bytes

  Scenario: A transfer under way is active
    Given a metered diode with a consumer
    When a transfer is under way
    Then each side counts 1 started, 0 finished, 0 aborted and 1 active

  Scenario: lidi-send is killed during a transfer
    Given a metered diode with a consumer, with an abort timeout of 3 seconds
    When a transfer is under way
    And lidi-send is killed with SIGKILL
    Then the receiver counts 1 started, 0 finished, 1 aborted and 0 active

  # The receiver gives these up in different places: the connect, a write, a full queue.
  Scenario Outline: The consumer <failure>: the transfer is aborted once
    Given a metered diode with a consumer that <failure>, one client at a time and a queue of 16 blocks
    When a source sends 4 MB
    Then the receiver counts 1 started, 0 finished, 1 aborted and 0 active

    Examples:
      | failure                          |
      | closes its connection mid-stream |
      | is not listening                 |

  Scenario: A consumer that falls behind by more than its queue: the transfer is aborted once
    Given a metered diode with a consumer that does not read, and a queue of 4 blocks
    When a source sends 4 MB
    Then lidi_receive_client_queue_full is above 0
    And once the consumer reads, the receiver counts 1 started, 0 finished, 1 aborted and 0 active

  Scenario: A transfer to an endpoint that the receiver does not have is an aborted one
    Given a diode whose sender has an endpoint that the receiver does not have
    When a source sends a transfer to that endpoint
    Then the sender counts 1 started, 1 finished, 0 aborted and 0 active
    And the receiver counts 1 started, 0 finished, 1 aborted and 0 active

  # The loss leaves both loss counters at 0: only the aborted transfer shows it.
  Scenario: A block is lost and the link then goes idle
    Given a diode whose packets go through a dropper, with an abort timeout of 5 seconds
    And all packets of block 5 are dropped once
    When a client sends 20 blocks and stops
    Then the receiver counts 1 started, 0 finished, 1 aborted and 0 active
    And the sender counts 1 started, 1 finished, 0 aborted and 0 active
    And lidi_receive_blocks_lost and lidi_receive_blocks_decode_failed are 0

  Scenario: Malformed datagrams count as received packets
    Given a metered diode with a consumer
    When 10 datagrams of 100 bytes reach lidi-receive
    Then lidi_receive_packets_malformed and the receiver's lidi_packets_total are 10

  Scenario: Packets that cannot be sent are not counted as sent
    Given lidi-send with a heartbeat every second to an address it cannot send to
    Then lidi_error_udp_packets is above 0 and the sender's lidi_packets_total stays 0

  Scenario: The last heartbeat is the time it arrived
    Given a diode with a consumer and a heartbeat every second, lidi-send not yet started
    Then the last heartbeat is 0
    When lidi-send starts
    Then the last heartbeat is the current time and advances

  # Heartbeat blocks carry the client number 0, which is also that of the first transfer.
  Scenario: Heartbeats are still seen after the first transfer failed
    Given a diode with a heartbeat every second and no consumer listening
    When a transfer fails for want of a consumer
    Then the last heartbeat is the current time and advances
    And lidi_receive_heartbeat_missed stays 0 for 4 seconds
