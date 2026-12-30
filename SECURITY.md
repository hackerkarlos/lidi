**This fork:** report a security problem with "Report a vulnerability" on the Security tab of this repository, not in a public issue and not to ANSSI; the text below is upstream's, for upstream lidi.

# Security Policy

## Reporting a Vulnerability

If you discover a security vulnerability in this project, please help us
address it responsibly by following these steps:

1. **Do not publicly disclose the vulnerability.**
2. Contact us directly at
   [opensource@ssi.gouv.fr](mailto:opensource@ssi.gouv.fr) with the following
   details:
   - A clear description of the issue.
   - Steps to reproduce the vulnerability.
   - Any potential impact or exploit scenarios.

Thank you for helping us keep this project secure!

## Known limits

The UDP packets between `lidi-send` and `lidi-receive` are not authenticated. `lidi-receive`
drops datagrams of a wrong size, but anyone who can send correctly sized UDP packets to it can
start a new session and abort the running transfers. So can one such packet carrying the
running session's id and a packet number that no correct sender uses: its block is rejected,
which aborts the running transfers, but not later ones. The diode link must therefore carry
nothing else.

The source ports of `lidi-send` are for trusted producers only. Anyone who can reach them can
hold all transfer slots (`max_clients`) with connections that send nothing, which have no time
limit. On a TLS port, clients that never answer the handshake delay every other producer: they
are taken one after the other, for up to 5 seconds each.

`mtu` and `block` must be the same on both sides. Blocks carry no checksum and do not say how
they were encoded, but the numbering of their packets depends on the block size. With K source
packets of S bytes each in a block, a sender numbers them 0 to K-1 and its repair packets from
K+S on. `lidi-receive` delivers nothing of a session until one of its blocks has shown both K-1
and K+S. Until then it holds up to 16 decoded blocks per port, and then delivers them in order.
They are lost, and counted in `lidi_receive_blocks_lost`, when the link goes idle for
`reset_timeout`, the session changes or more than 16 came without that proof. So a short
transfer on a new session can fail although it could have been decoded, if every one of its
blocks loses one of those two packets. A packet numbered between K and K+S comes from another
block size: `lidi-receive` logs an error and does not deliver its block, nor, before the proof,
the blocks it holds.

One case remains in which this proof can be wrong. If the two sides' blocks differ by more than S
packets (S is 1464 at MTU 1500, so by more than about 2.1 MB; 80 MB at MTU 9000), a sender's own
packets can carry both numbers. The same block then also has all S numbers in between, so wrong
data needs a block that lost all of these, S packets in a row, and a source packet besides. Keep
`block` below 2 MB, or check that it is the same on both sides. The `hash` option does not
prevent delivery, it only logs a value to compare with the sender's.

On Linux and other Unix systems, `lidi-receive` resets the consumer's TCP or TLS connection
when it cannot deliver a whole transfer, also when its process dies. On Windows no reset is
made, and a consumer can see a normal end of an incomplete stream; over TLS only a complete transfer ends with
`close_notify`. Over TCP and TLS alike, data that the consumer sends after `lidi-receive` has
closed can still reset the connection and cost it the end of a complete stream. Unix sockets
have no reset, so consumers on `unix:` must check completeness themselves
(`lidi-file-receive --hash` does).

Set `abort_timeout` on every production receiver, longer than `reset_timeout` (with several
ports, the start of a transfer can be held until its port has been idle for that long).
Without it, a transfer whose end block is lost entirely, on a link that then goes idle, stays
open for ever. Client ids come round after 65536 transfers, and the data of a new transfer
could then reach the consumer of the old one.

With `abort_timeout`, a TLS consumer that stops reading only at the very end, so that
`close_notify` cannot be sent, can see its stream stop without it and without a reset: the
stream is truncated, and `lidi-receive` counts the transfer as aborted.

If the source program dies but its connection to `lidi-send` closes normally, `lidi-send`
cannot know that the stream is incomplete: it is delivered as a complete one.

## Metrics endpoint

`lidi-send` and `lidi-receive` serve `/metrics` when `prometheus_listen` is set
(off by default). The endpoint has **no login and no encryption**: anyone who
reaches it can read it. It must not be reachable from untrusted networks. Listen
on `127.0.0.1`, or on a management network that only the monitoring can reach.

It reveals the version and the link parameters, and how much is transferred and
when, hence the sizes and times of transfers. The metrics of LOW stay on LOW and
those of HIGH on HIGH: do not carry them across the diode boundary by another
path, such as a monitoring network that both sides are on.
