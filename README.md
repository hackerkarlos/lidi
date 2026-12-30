# lidi

## This is a fork

This repository is a fork of [ANSSI's lidi](https://github.com/ANSSI-FR/lidi),
based on upstream `v3.1.0`. It is not managed, reviewed or supported by ANSSI.
The text after this section is upstream's.

On top of `v3.1.0` it has:

- fixes to the receiver and the sender: a malformed datagram is dropped, a
  block from a sender with another block size is rejected rather than decoded,
  an aborted transfer resets the consumer's connection instead of ending it
  normally, a failed send does not drop the rest of its block, and a failed
  worker or startup exits with a non-zero status;
- per-transfer [metrics](doc/prometheus_metrics.md), Prometheus alerts, Grafana
  and Zabbix examples and a [runbook](doc/RUNBOOK.md);
- an [Ansible playbook](ansible/README.md) for a sender and a receiver;
- tests that run in Docker (`just test-docker`), and release files for
  `x86_64` and `aarch64` Linux, built on Debian 12 and needing its `openssl`
  package.

No change to the wire format is intended, but these binaries have not been tested
together with upstream `v3.1.0` binaries: run the same build on both sides.
lidi 3 cannot talk to lidi 2.

A release has a `SHA256SUMS` file, a CycloneDX SBOM per archive and a build
provenance attestation. To check a downloaded file:

```
$ sha256sum --check --ignore-missing SHA256SUMS
$ gh attestation verify <file> --repo <owner>/<repository of this fork>
```

**Report ordinary problems in the issues of this fork's repository. Report
security problems with "Report a vulnerability" on the Security tab of this
fork's repository: not in a public issue, and not to ANSSI.** Below its first
line, [`SECURITY.md`](SECURITY.md) is upstream's policy, for upstream lidi.

[![badge_repo](https://img.shields.io/badge/ANSSI--FR-lidi-white)](https://github.com/ANSSI-FR/lidi)
[![badge_catégorie_interne](https://img.shields.io/badge/catégorie-interne-%23d08fce)](https://github.com/ANSSI-FR#types-de-projets)
[![openess_badge_B](https://img.shields.io/badge/code.gouv.fr-open-green)](https://documentation.ouvert.numerique.gouv.fr/les-parcours-de-documentation/ouvrir-un-projet-num%C3%A9rique/#niveau-ouverture)
[![Github CI](https://github.com/ANSSI-FR/lidi/workflows/Rust/badge.svg)](https://github.com/ANSSI-FR/lidi/actions)
[![Github CI](https://github.com/ANSSI-FR/lidi/workflows/Clippy/badge.svg)](https://github.com/ANSSI-FR/lidi/actions)

## French Cybersecurity Agency (ANSSI)

<img src="https://www.sgdsn.gouv.fr/files/styles/ds_image_paragraphe/public/files/Notre_Organisation/logo_anssi.png" alt="ANSSI logo" width="20%">

*This projet is managed by [ANSSI](https://cyber.gouv.fr/). To find out more,
you can go to the
[page](https://cyber.gouv.fr/enjeux-technologiques/open-source/) (in French)
dedicated to the ANSSI open source strategy. You can also click on the badges
above to learn more about their meaning*

## What is lidi?

Lidi (leedee) allows you to copy TCP, UDP or Unix streams or files over a unidirectional link.

It is usually used along with an actual network diode device but it can also be used over regular bidirectional links for testing purposes.

For more information about the general purpose and concept of unidirectional networks and data diode: [Unidirectional network](https://en.wikipedia.org/wiki/Unidirectional_network).

## Where to find some documentation?

The *user* documentation is available at <https://anssi-fr.github.io/lidi/>, or can be built and opened with:

```
$ cd doc
$ make html
$ xdg-open _build/html/index.html
```

The *developer* documentation can be built and opened by running:

```
$ cargo doc --document-private-items --no-deps --lib --open
```
