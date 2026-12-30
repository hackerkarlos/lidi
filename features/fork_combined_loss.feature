Feature: Combined loss, reordering and lost ends never deliver wrong data

  Exact content or a visible failure, a reset, and nothing in between. A block is 16 packets,
  of which 13 are needed to decode it. Data block 1 is the first one after Start.

  Scenario: A block next to a heartbeat is lost during a transfer
    Given a faulty link with a heartbeat every second
    And the data block that follows a heartbeat inside the first transfer is lost
    When a client streams 300 blocks at 2 MB/s
    Then a heartbeat came during the first transfer
    And the first connection is reset with at most the data of 300 blocks
    And lidi_receive_blocks_decode_failed plus lidi_receive_blocks_lost is at least 1
    And a second 1 MB transfer arrives identical
    And the link lost the planned packets and nothing else

  # The receiver cannot know that the block it misses held no data.
  Scenario: A heartbeat is lost during a transfer
    Given a faulty link with a heartbeat every second
    And a heartbeat inside the first transfer is lost
    When a client streams 300 blocks at 2 MB/s
    Then a heartbeat came during the first transfer
    And the first connection is reset with at most the data of 300 blocks
    And lidi_receive_blocks_decode_failed plus lidi_receive_blocks_lost is at least 1
    And a second 1 MB transfer arrives identical
    And the link lost the planned packets and nothing else

  Scenario: Several blocks of a transfer are lost
    Given a faulty link
    And all packets of data block 5 of client 0 are lost
    And all packets of data block 6 of client 0 are lost
    And 4 packets of data block 7 of client 0 are lost
    And 8 packets of data block 40 of client 0 are lost
    When a client streams 300 blocks at 2 MB/s
    Then the first connection is reset with at most the data of 4 blocks
    And lidi_receive_blocks_decode_failed plus lidi_receive_blocks_lost is at least 1
    And a second 1 MB transfer arrives identical
    And the link lost the planned packets and nothing else

  Scenario: Several blocks each lose what is repaired at once
    Given a faulty link
    And repairable packets of data block 5 of client 0 are lost
    And repairable packets of data block 6 of client 0 are lost
    And repairable packets of data block 40 of client 0 are lost
    And repairable packets of the End block of client 0 are lost
    When a client sends 60 blocks and a half and stops
    Then the first connection is complete
    And no block is counted as lost
    And the link lost the planned packets and nothing else

  # Too few packets to be decoded at once, enough once the link is idle.
  Scenario: Blocks that can only be decoded after a pause arrive complete
    Given a faulty link
    And 2 packets of data block 5 of client 0 are lost
    And 2 packets of the End block of client 0 are lost
    When a client sends 20 blocks and a half and stops
    Then the first connection is complete
    And the link lost the planned packets and nothing else

  Scenario: The End block is lost and the link goes idle
    Given a faulty link
    And all packets of the End block of client 0 are lost
    When a client sends 20 blocks and a half and stops
    Then the first connection is reset with at most the data of 20 blocks
    And the consumer connection closes within 6 seconds of the last packet
    And the receiver counts 1 aborted transfer
    And a second 1 MB transfer arrives identical
    And the link lost the planned packets and nothing else

  Scenario Outline: Part of <block> is lost and the link goes idle
    Given a faulty link
    And 8 packets of <block> of client 0 are lost
    When a client sends 20 blocks and a half and stops
    Then the first connection is reset with at most the data of <most> blocks
    And the consumer connection closes within 6 seconds of the last packet
    And lidi_receive_blocks_decode_failed plus lidi_receive_blocks_lost is at least 1
    And the receiver counts 1 aborted transfer
    And a second 1 MB transfer arrives identical
    And the link lost the planned packets and nothing else

    Examples:
      | block         | most |
      | data block 5  | 4    |
      | the End block | 20   |

  Scenario: Datagrams arrive out of order
    Given a faulty link
    And the link reorders datagrams
    When a client streams 100 blocks at 2 MB/s
    Then the first connection is complete
    And every datagram was forwarded out of order, one block 5 blocks late
    And no block is counted as lost
    And the link lost the planned packets and nothing else

  Scenario: Datagrams arrive out of order and a block is lost
    Given a faulty link
    And the link reorders datagrams
    And all packets of data block 20 of client 0 are lost
    When a client streams 300 blocks at 2 MB/s
    Then the first connection is reset with at most the data of 19 blocks
    And lidi_receive_blocks_decode_failed plus lidi_receive_blocks_lost is at least 1
    And a second 1 MB transfer arrives identical
    And the link lost the planned packets and nothing else

  Scenario: Two clients, and a block of one is lost
    Given a faulty link
    And all packets of data block 20 of client 1 are lost
    When two clients stream 200 blocks each at the same time
    Then both connections are reset with their own data
    And lidi_receive_blocks_decode_failed plus lidi_receive_blocks_lost is at least 1
    And a third 1 MB transfer arrives identical
    And the link lost the planned packets and nothing else

  Scenario: Two clients, and what each loses is repaired at once
    Given a faulty link
    And repairable packets of data block 20 of client 0 are lost
    And repairable packets of data block 20 of client 1 are lost
    When two clients stream 100 blocks each at the same time
    Then both connections are complete with their own data
    And no block is counted as lost
    And the link lost the planned packets and nothing else
