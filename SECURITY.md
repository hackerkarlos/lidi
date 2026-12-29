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
start a new session and abort the running transfers. The diode link must therefore carry
nothing else.
