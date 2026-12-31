Feature: A sender whose session id is 0 is received like any other

  lidi-send draws its session id at random among 65536 values, 0 included.

  Scenario Outline: A transfer in session 0, in <mode> mode
    Given a diode whose sender has session id 0, receiving in <mode> mode
    When a client sends 10 MB in session 0
    Then the consumer receives data identical to the source
    And lidi-receive is still running

    Examples:
      | mode   |
      | native |
      | mmsg   |
