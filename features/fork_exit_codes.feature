Feature: A lidi process that cannot work exits with an error

  systemd restarts a service only when it ends with an error. A process that cannot do its
  job must therefore exit with code 1, and one that can must keep running.

  Scenario Outline: A startup error ends <binary> with code 1: <case>
    When <binary> is run with "<arguments>"
    Then it exits with code 1 within 5 seconds
    And its output contains "<message>"

    Examples:
      | case                      | binary               | arguments                                                                     | message                                          |
      | foreign UDP address       | lidi-receive         | --from 192.0.2.1 --to tcp:127.0.0.1:6000                                      | fatal recv_5000 error                            |
      | unresolvable receiver     | lidi-send            | --from tcp:127.0.0.1:4000 --to no-such-host.invalid                           | fatal udp error                                  |
      | unresolvable receiver     | lidi-send-oneshot    | --to no-such-host.invalid                                                     | fatal udp error                                  |
      | MTU too small             | lidi-send            | --from tcp:127.0.0.1:4000 --mtu 100                                           | MTU must be at least 1280                        |
      | MTU too small             | lidi-receive         | --to tcp:127.0.0.1:6000 --mtu 100                                             | MTU must be at least 1280                        |
      | repair out of range       | lidi-send            | --from tcp:127.0.0.1:4000 --repair 100                                        | invalid repair percentage                        |
      | repair out of range       | lidi-receive         | --to tcp:127.0.0.1:6000 --repair 100                                          | invalid repair percentage                        |
      | repair out of range       | lidi-send-oneshot    | --repair 100                                                                  | invalid repair percentage                        |
      | repair out of range       | lidi-receive-oneshot | --to tcp:127.0.0.1:6000 --repair 100                                          | invalid repair percentage                        |
      | no source endpoint        | lidi-send            | --to 127.0.0.1                                                                | at least one 'from' endpoint                     |
      | no destination endpoint   | lidi-receive         | --from 127.0.0.1                                                              | at least one 'to' endpoint                       |
      | no client allowed         | lidi-send            | --from tcp:127.0.0.1:4000 --max-clients 0                                     | max_clients must be greater than 0               |
      | no client allowed         | lidi-receive         | --to tcp:127.0.0.1:6000 --max-clients 0                                       | max_clients must be greater than 0               |
      | Unix path is not a socket | lidi-send            | --from unix:/etc/hostname                                                     | cannot be deleted                                |
      | TLS key missing           | lidi-send            | --from tls:127.0.0.1:4000 --tls-key /nonexistent --tls-certificate /nonexistent | failed to bind TLS                               |
      | TLS CA missing            | lidi-receive         | --to tls:127.0.0.1:6000 --tls-ca /nonexistent                                 | OpenSSL error                                    |

  Scenario Outline: A configuration error ends <binary> with code 1: <case>
    Given a configuration file containing "<content>"
    When <binary> is run with that file and "<arguments>"
    Then it exits with code 1 within 5 seconds
    And its output contains "<message>"

    Examples:
      | case                     | binary               | content                   | arguments                 | message             |
      | unknown key              | lidi-send            | unknown_key = 1           | --from tcp:127.0.0.1:4000 | unknown_key         |
      | unknown key              | lidi-receive         | unknown_key = 1           | --to tcp:127.0.0.1:6000   | unknown_key         |
      | unknown key in a section | lidi-send            | [send]\nunknown_key = 1    | --from tcp:127.0.0.1:4000 | unknown_key         |
      | unknown key in a section | lidi-receive         | [receive]\nunknown_key = 1 | --to tcp:127.0.0.1:6000   | unknown_key         |
      | unknown key              | lidi-send-oneshot    | unknown_key = 1           |                           | unknown_key         |
      | unknown key              | lidi-receive-oneshot | unknown_key = 1           | --to tcp:127.0.0.1:6000   | unknown_key         |
      | no UDP port              | lidi-send            | ports = []                | --from tcp:127.0.0.1:4000 | no ports configured |
      | no UDP port              | lidi-receive         | ports = []                | --to tcp:127.0.0.1:6000   | no ports configured |
      | no UDP port              | lidi-send-oneshot    | ports = []                |                           | no ports configured |
      | no UDP port              | lidi-receive-oneshot | ports = []                | --to tcp:127.0.0.1:6000   | no ports configured |

  Scenario Outline: A UDP port already in use ends <binary> with code 1
    Given UDP port 5000 is taken
    When <binary> is run with "--from 127.0.0.1 --ports 5000 --to tcp:127.0.0.1:6000"
    Then it exits with code 1 within 5 seconds
    And its output contains "fatal recv_5000 error"

    Examples:
      | binary               |
      | lidi-receive         |
      | lidi-receive-oneshot |

  Scenario: The fatal error reaches the log file before the process ends
    Given UDP port 5000 is taken
    When lidi-receive is run with a log file and "--from 127.0.0.1 --to tcp:127.0.0.1:6000"
    Then it exits with code 1 within 5 seconds
    And its log file contains "fatal recv_5000 error"

  Scenario: A busy second TCP port ends lidi-send although the first endpoint is listening
    Given TCP port 4001 is taken
    When lidi-send is run with "--from tcp:127.0.0.1:4000 --from tcp:127.0.0.1:4001"
    Then it exits with code 1 within 5 seconds
    And its output contains "failed to bind TCP 127.0.0.1:4001"

  Scenario Outline: Asking <binary> for help is not an error
    When <binary> is run with "--help"
    Then it exits with code 0 within 5 seconds

    Examples:
      | binary               |
      | lidi-send            |
      | lidi-receive         |
      | lidi-send-oneshot    |
      | lidi-receive-oneshot |

  Scenario Outline: A successful oneshot transfer on ports <ports> ends both sides with code 0
    When 1000000 bytes go from lidi-send-oneshot to lidi-receive-oneshot on ports "<ports>"
    Then both oneshot processes exit with code 0
    And lidi-receive-oneshot wrote data identical to the input

    Examples:
      | ports     |
      | 5000      |
      | 5000,5001 |

  Scenario: UDP send errors do not end lidi-send
    When lidi-send is run with "--from tcp:127.0.0.1:4000 --to 255.255.255.255 --heartbeat 1 --prometheus-listen 127.0.0.1:9001"
    Then it is still running after 3 seconds
    And its counter lidi_error_udp_packets on port 9001 is above 0

  Scenario: A transfer that fails does not end either side
    Given a running diode with no consumer listening
    When a source resets its connection in the middle of a transfer
    And a source sends a transfer that nobody can receive
    Then both sides are still running after 2 seconds
    And once the consumer listens, the next transfer arrives identical

  Scenario Outline: A failed accept on a <kind> endpoint does not stop the listener
    Given a running diode whose sender listens on a <kind> endpoint
    When lidi-send has no file descriptor left and a source connects
    Then lidi-send keeps reporting the failed accept, no faster than every 100 ms
    And once descriptors are available again, that source's transfer arrives identical

    Examples:
      | kind |
      | TCP  |
      | Unix |
      | TLS  |
