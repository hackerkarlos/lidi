Feature: Malformed datagrams and blocks do not stop the receiver

  Anything that reaches the receiver's UDP port is untrusted: a sender of another version or
  with another configuration, or any other program. lidi-receive drops what it cannot use and
  keeps running. At MTU 1500 a datagram of this version has 1470 bytes.

  Scenario Outline: Datagrams of a wrong length during a transfer, in <mode> mode
    Given a diode receiving in <mode> mode
    When 10 MB are sent while datagrams of 0, 1, 11, 1472 and 9000 random bytes reach the receiver
    Then the consumer receives data identical to the source
    And lidi_receive_packets_malformed counts every injected datagram
    And lidi-receive is still running

    Examples:
      | mode   |
      | native |
      | msg    |
      | mmsg   |

  Scenario Outline: A sender of version 2 is ignored, in <mode> mode
    Given a receiver alone in <mode> mode
    When 1000 datagrams of 1468 random bytes reach the receiver
    Then lidi_receive_packets_malformed counts every injected datagram
    And the consumer gets no connection
    And lidi-receive is still running

    Examples:
      | mode   |
      | native |
      | mmsg   |

  Scenario Outline: Block sizes of <receive> and <send> bytes never give wrong data, in <mode> mode
    Given a receiver alone in <mode> mode, with a block size of <receive>
    And a sender with a block size of <send>
    When a client sends 10 MB
    Then the consumer gets no wrong byte
    And lidi-receive is still running

    Examples:
      | mode   | receive | send  |
      | native | 40000   | 20000 |
      | mmsg   | 40000   | 20000 |
      | native | 20000   | 40000 |
      | mmsg   | 20000   | 40000 |

  Scenario Outline: Blocks of random symbols are lost, not fatal, in <mode> mode
    Given a receiver alone in <mode> mode
    When 30 blocks of random symbols of the right size reach the receiver
    Then lidi_receive_blocks_decode_failed is at least 1
    And lidi-receive is still running
    And once a sender is there, a transfer arrives identical

    Examples:
      | mode   |
      | native |
      | mmsg   |

  # A receiver with smaller blocks could take the larger blocks' source packets for repair
  # packets. With one block more or less, only one packet of each block shows the difference.
  Scenario Outline: A small file sent with blocks of <send> bytes and packet loss, in <mode> mode
    Given a receiver behind a dropper in <mode> mode, with a block size of <receive>
    And a sender with a block size of <send> and 20 percent of repair
    When a client sends 10 kB and source packet 3 of its last block is lost
    Then the consumer gets no wrong byte of the file
    And lidi_receive_blocks_decode_failed is at least 1
    And the receiver reports the block size difference
    And lidi-receive is still running

    Examples:
      | mode   | receive | send  |
      | native | 20000   | 40000 |
      | mmsg   | 20000   | 40000 |
      | native | 20000   | 21000 |
      | mmsg   | 20000   | 21000 |
      | native | 20000   | 18000 |
      | mmsg   | 20000   | 18000 |
      | native | 40000   | 20000 |
      | mmsg   | 40000   | 20000 |

  Scenario Outline: A repair of <receive> and <send> percent still works, in <mode> mode
    Given a receiver alone in <mode> mode, with a repair of <receive> percent
    And a sender with a repair of <send> percent
    When a client sends 10 MB with that repair
    Then the consumer receives data identical to the source
    And lidi-receive is still running

    Examples:
      | mode   | receive | send |
      | native | 5       | 30   |
      | mmsg   | 5       | 30   |
      | native | 30      | 5    |
      | mmsg   | 30      | 5    |
