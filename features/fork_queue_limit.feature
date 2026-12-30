Feature: The blocks that wait in lidi-receive have a limit

  With max_queued_blocks, a block that finds no place fails its transfer, whose waiting blocks are
  dropped at once. Everything else goes on. A block carries up to 19 kB here, and 8 MB far exceed
  what the socket buffers on the way to a consumer hold.

  Scenario: The source of a stalled consumer goes on
    Given a diode to a consumer that holds its first connection, with 2 clients at a time and a limit of 100 blocks
    When a source sends 8 MB to the held connection and goes on
    Then lidi-receive logs that the limit of 100 blocks failed client 0
    And at most 2 blocks wait
    And the next transfer arrives complete while the first source goes on
    And never more than 100 blocks waited
    And the held connection ends in reset
    And another transfer after that arrives complete
    And the receiver counts 3 started, 2 finished, 1 aborted and 0 active
    And no block waits

  Scenario: A transfer that no worker has taken yet reaches the limit
    Given a diode to a consumer that holds its first connection, with 1 client at a time and a limit of 600 blocks
    When a source sends 8 MB to the held connection
    And a source sends 8 MB while no worker is free
    Then lidi-receive logs that the limit of 600 blocks failed client 1
    And only the blocks of the first transfer wait
    And the held connection gets its whole transfer
    And the second connection is reset without data
    And the receiver counts 2 started, 1 finished, 1 aborted and 0 active
    And no block waits

  Scenario: A transfer whose start is lost reaches the limit
    Given a diode behind a link that loses the first block, with a limit of 100 blocks
    When a source sends 8 MB in a transfer whose start is lost
    Then lidi-receive logs that the limit of 100 blocks failed client 0
    And the consumer got no connection, and gets the next transfer complete
    And the receiver counts 2 started, 1 finished, 1 aborted and 0 active
    And no block waits

  Scenario: A new session frees the blocks of a stalled consumer
    Given a diode to a consumer that holds its first connection, with 2 clients at a time and a limit of 600 blocks
    When a source sends 8 MB to the held connection and stays open
    Then more than 100 blocks wait
    When lidi-send is restarted while the consumer is held
    Then the next transfer arrives complete
    And at most 2 blocks wait
    And the held connection ends in reset
    And the receiver counts 2 started, 1 finished, 1 aborted and 0 active
    And no block waits

  Scenario: A source that dies frees the blocks of a stalled consumer
    Given a diode to a consumer that holds its first connection, with 2 clients at a time and a limit of 600 blocks
    When a source sends 8 MB to the held connection and stays open
    Then more than 100 blocks wait
    When that source dies
    Then at most 2 blocks wait
    And the next transfer arrives complete
    And the held connection ends in reset
    And the receiver counts 2 started, 1 finished, 1 aborted and 0 active
    And no block waits

  Scenario: A new session leaves a transfer that has arrived in full to its slow consumer
    Given a diode to a consumer that holds its first connection, with 2 clients at a time and a limit of 600 blocks
    When a source sends 8 MB to the held connection
    Then more than 100 blocks wait
    When lidi-send is restarted while the consumer is held
    Then the next transfer arrives complete
    And the held connection gets its whole transfer
    And the receiver counts 2 started, 2 finished, 0 aborted and 0 active
    And no block waits
