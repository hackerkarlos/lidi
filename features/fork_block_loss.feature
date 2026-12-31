Feature: Losing more of a block than can be repaired never delivers wrong data

  Block ids are one byte and come back every 256 blocks, so 600 blocks give a receiver that
  lost its place two chances to take a block for another one. A block is 16 packets, of which
  13 are needed to decode it.

  Scenario: Too many packets of one block are lost while traffic continues
    Given a diode whose packets go through a dropper, with an abort timeout of 5 seconds
    And all packets of block 5 are dropped once
    When a client streams 600 blocks at 4 MB/s
    Then the consumer never receives a byte that differs from the source at the same offset
    And the receiver never logs "finished transfer" for that client
    And the consumer connection closes within 10 seconds of the last packet
    And lidi_receive_blocks_decode_failed plus lidi_receive_blocks_lost is at least 1
    And a second 1 MB transfer arrives identical
    And only the chosen packets were lost

  Scenario: Half of the packets of one block are lost while traffic continues
    Given a diode whose packets go through a dropper, with an abort timeout of 5 seconds
    And 8 packets of block 5 are dropped once
    When a client streams 600 blocks at 4 MB/s
    Then the consumer never receives a byte that differs from the source at the same offset
    And the receiver never logs "finished transfer" for that client
    And the consumer connection closes within 10 seconds of the last packet
    And lidi_receive_blocks_decode_failed plus lidi_receive_blocks_lost is at least 1
    And a second 1 MB transfer arrives identical
    And only the chosen packets were lost

  Scenario: The first block of the transfer is lost while traffic continues
    Given a diode whose packets go through a dropper, with an abort timeout of 5 seconds
    And all packets of the first block of the transfer are dropped once
    When a client streams 600 blocks at 4 MB/s
    Then the consumer receives nothing
    And the receiver never logs "finished transfer" for that client
    And lidi_receive_blocks_decode_failed plus lidi_receive_blocks_lost is at least 1
    And a second 1 MB transfer arrives identical
    And only the chosen packets were lost

  Scenario: The same loss, then the link goes idle
    Given a diode whose packets go through a dropper, with an abort timeout of 5 seconds
    And all packets of block 5 are dropped once
    When a client sends 20 blocks and stops
    Then the consumer never receives a byte that differs from the source at the same offset
    And the receiver never logs "finished transfer" for that client
    And the consumer connection closes within 10 seconds of the last packet
    And a second 1 MB transfer arrives identical
    And only the chosen packets were lost

  Scenario: Control run without loss
    Given a diode whose packets go through a dropper, with an abort timeout of 5 seconds
    When a client streams 600 blocks at 4 MB/s
    Then the consumer receives data identical to the source
    And only the chosen packets were lost

  Scenario: The data check can fail
    Then the data check rejects a stream with a block skipped
    And the data check rejects a stream with a block repeated
    And the data check rejects a stream with a block moved
    And the data check rejects a stream with a block added at the end
