Feature: A consumer can tell an aborted transfer from a complete one

  lidi-receive writes a transfer to its consumer as it arrives. When it cannot complete the
  transfer, or dies during it, the consumer's connection must end in a reset: a normal end of
  stream would pass off the part received so far as the whole.

  Scenario: The source resets its connection
    Given a diode with a consumer
    When a source sends 5 MB and then resets its connection
    Then the consumer sees a reset within 5 seconds
    And lidi-receive logged "aborting transfer"

  Scenario: A block is lost during a transfer
    Given a diode with a consumer, whose packets go through a dropper that loses block 5
    When a source sends 2 MB
    Then the consumer sees a reset within 10 seconds

  Scenario: The sender is killed during a transfer
    Given a diode with a consumer, with an abort timeout of 3 seconds
    When a transfer is under way
    And lidi-send is killed with SIGKILL
    Then the consumer sees a reset within 5 seconds

  Scenario Outline: lidi-receive dies of <signal> during a transfer to a <kind> consumer
    Given a diode with a <kind> consumer
    When a transfer is under way
    And lidi-receive is killed with <signal>
    Then the consumer sees a reset within 5 seconds

    Examples:
      | kind | signal  |
      | TCP  | SIGKILL |
      | TCP  | SIGTERM |
      | TLS  | SIGKILL |
      | TLS  | SIGTERM |

  # The consumer reads only once lidi-receive has closed, so that data is still queued in the
  # kernel at that moment: a reset would discard it.
  Scenario Outline: A slow <kind> consumer gets every byte of <count> transfers of <size> bytes
    Given a diode with a slow <kind> consumer
    Then each of <count> transfers of <size> bytes arrives complete and ends normally

    Examples:
      | kind | count | size   |
      | TCP  | 50    | 200000 |
      | TLS  | 5     | 200000 |
      | TLS  | 5     | 100    |

  Scenario: A source that resets its connection is visible to a TLS consumer
    Given a diode with a TLS consumer
    When a source sends 5 MB and then resets its connection
    Then the consumer sees a reset within 5 seconds

  Scenario: A TLS consumer that never answers close_notify does not hold the worker
    Given a diode with a TLS consumer that never closes, and one client at a time
    Then each of 3 transfers of 100000 bytes arrives complete and ends normally

  # One worker and a short client queue: the worker must be free again for the next transfer.
  Scenario Outline: The consumer <failure>, and the next transfer arrives
    Given a diode with a consumer that <failure>, one client at a time and a queue of 16 blocks
    When a source sends 4 MB
    Then the failed transfer is over and lidi-receive is still running
    And the next transfer arrives identical

    Examples:
      | failure                          |
      | closes its connection mid-stream |
      | is not listening                 |

  Scenario Outline: lidi-file-receive keeps no partial <transfer> after an abort, <where>
    Given a diode to lidi-file-receive with "<options>", for a <transfer> transfer
    When half of the transfer reaches it and the source resets its connection
    Then lidi-file-receive reports an invalid file size after a reset
    And no file is left behind
    And the whole transfer then arrives identical

    Examples:
      | transfer  | where                      | options                |
      | file      | with a temporary directory | --hash --tmp-dir {tmp} |
      | file      | in the output directory    | --hash                 |
      | file      | without options            |                        |
      | directory | with a temporary directory | --hash --tmp-dir {tmp} |
      | directory | in the output directory    | --hash                 |

  Scenario Outline: A reset in the middle of a <transfer> puts what arrived in quarantine, <where>
    Given a diode to lidi-file-receive with "<options>", for a <transfer> transfer
    When half of the transfer reaches it and the source resets its connection
    Then lidi-file-receive reports an invalid file size after a reset
    And the quarantine holds the part of the file that was received
    And no file is left behind
    And the whole transfer then arrives identical

    Examples:
      | transfer  | where                     | options                                            |
      | file      | from the output directory | --hash --quarantine {quarantine}                   |
      | file      | from a temporary one      | --hash --quarantine {quarantine} --tmp-dir {tmp}   |
      | directory | from the output directory | --hash --quarantine {quarantine}                   |

  # Sent to lidi-file-receive directly: the reset must fall exactly between content and footer.
  Scenario: A reset after the whole content but before the footer stays an I/O error
    Given lidi-file-receive with "--hash"
    When a file transfer without its footer reaches it and is then reset
    Then lidi-file-receive reports the reset as an I/O error
    And no file is left behind

  Scenario: lidi-send-oneshot cannot read all of its input
    Given lidi-receive-oneshot, and lidi-send-oneshot reading from a connection
    When that connection is reset during the transfer
    Then lidi-send-oneshot exits with code 1
    And lidi-receive-oneshot exits with code 1 and logged "aborting transfer"

  Scenario: lidi-receive-oneshot gives up on a sender that was killed
    Given lidi-receive-oneshot with an abort timeout of 3 seconds, and lidi-send-oneshot reading from a connection
    When lidi-send-oneshot is killed during the transfer
    Then lidi-receive-oneshot exits with code 1 and logged "receive timeout"

  Scenario: lidi-receive-oneshot cannot write its output
    Given lidi-receive-oneshot writing to a closed pipe, and lidi-send-oneshot reading from a connection
    When data is sent through the transfer
    Then lidi-receive-oneshot exits with code 1 and logged "Broken pipe"

  # Unread data at the close resets the connection, which discards what is still queued.
  Scenario: A consumer that sends data back still gets every byte
    Given a diode with a slow TCP consumer that sends 4000 bytes back
    When a transfer of 200000 bytes ends once lidi-receive holds what the consumer sent
    Then the consumer gets every byte and a normal end

  Scenario: A TLS consumer that reads only after a pause gets every byte
    Given a diode with a slow TLS consumer
    When a transfer of 200000 bytes is complete and lidi-receive has closed
    And the consumer pauses for 2 seconds
    Then the consumer gets every byte and a normal end

  Scenario: lidi-receive dies right after a complete transfer, with data still queued
    Given a diode with a slow TCP consumer
    When a transfer of 200000 bytes is complete and lidi-receive has closed
    And lidi-receive is killed with SIGKILL
    Then the consumer gets every byte and a normal end

  # What the consumer sends keeps lidi-receive reading after close_notify, for up to a second.
  Scenario: lidi-receive dies while it closes a complete TLS transfer
    Given a diode with a slow TLS consumer that keeps sending
    When a transfer of 200000 bytes is complete and lidi-receive is still closing
    And lidi-receive is killed with SIGKILL
    Then the consumer gets every byte and a normal end
