Feature: Nothing is delivered before the block size of the sender is proved

  A receiver whose blocks have K source packets knows a sender with the same block size by two
  packets of one block: the last source packet and the first repair packet. Until both came,
  decoded blocks wait. The loss of every packet that shows a difference then costs the transfer,
  and no longer lets wrong data through.

  Scenario Outline: Blocks of <receive> and <send> bytes, and all that shows it is lost
    Given a receiver with blocks of <receive> bytes behind a link that loses the packets <lost> of every block
    And a sender with blocks of <send> bytes
    When a client sends 10 kB over that link
    Then the consumer gets nothing
    And lidi_receive_blocks_lost is at least 1

    Examples:
      | receive | send  | lost  |
      | 20000   | 21000 | 3, 13 |
      | 20000   | 18000 | 3, 12 |
      | 21000   | 20000 | 3, 13 |
      | 40000   | 39000 | 3, 26 |

  # Packet 12 is the last source packet, 13 the first repair packet.
  Scenario Outline: The first blocks lose packet <lost>, a later one does not
    Given a receiver with blocks of 20000 bytes behind a link that loses packet <lost> of the first 5 blocks
    And a sender with blocks of 20000 bytes
    When a client sends 200 kB over that link
    Then the consumer gets all of it
    And no block is counted as lost on that link

    Examples:
      | lost |
      | 12   |
      | 13   |

  Scenario: Every block loses a packet of the proof
    Given a receiver with blocks of 20000 bytes behind a link that loses the packets 12 of every block
    And a sender with blocks of 20000 bytes
    When a client sends 10 kB over that link
    Then the consumer gets nothing
    And lidi_receive_blocks_lost is at least 2

  # A packet that no sender with this block size sends: a stray or forged one.
  Scenario Outline: One foreign packet <when> does not stop later transfers
    Given a receiver with blocks of 20000 bytes behind a link that loses packet 12 of the first <lossy> blocks
    And a sender with blocks of 20000 bytes
    When <sent> kB are sent and the link goes idle
    And a foreign packet of the running session reaches the receiver
    Then the next transfer over that link arrives complete

    Examples:
      | when                    | lossy | sent |
      | after the proof         | 0     | 100  |
      | before there is a proof | 1     | 0    |
