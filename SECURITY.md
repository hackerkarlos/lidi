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
start a new session and abort the running transfers. So can one such packet carrying the running
session's id and a packet number that no correct sender uses: its block is rejected, which
aborts the running transfers. The diode link must therefore carry nothing else.

`mtu` and `block` must be the same on both sides. Blocks carry no checksum and do not say how
they were encoded: `lidi-receive` notices another block size from the numbering of the
packets, never delivers such a block, and logs an error. This is not a full protection. Wrong
data can still be delivered when, in one block, every packet that shows the difference is
lost and a source packet is lost too. A packet also counts as lost if it arrives after its
block was handled or outside the receive window, in a batch (`mmsg` mode) that began with
another session, or is discarded when another session's packet restarts the window. This
holds whether the receiver's blocks are smaller or larger than the sender's, although larger
ones also need enough repair packets to be decoded at all. The closer the two block sizes,
the likelier it is: when they differ by one packet (about 1.5 kB at MTU 1500), a single
packet per block shows it, sent right after the last source packet of the smaller block size,
so that one short burst can lose both. The `hash` option does not prevent delivery, it only
logs a value to compare with the sender's.
