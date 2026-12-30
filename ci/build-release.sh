#!/usr/bin/env bash
# Make the release files for Linux.
#
#   ci/build-release.sh <version> <dir>   lidi-<version>-<target>.tar.gz and its SBOM
#                                         lidi-<version>-<target>.cdx.json, for the
#                                         architecture of this machine
#   ci/build-release.sh checksums <dir>   SHA256SUMS over the files in <dir>
#
# The binaries are built in a Debian 12 container, where the Ansible roles install them
# (glibc 2.36, OpenSSL 3), with the features of `just release`. The SBOM is CycloneDX and
# covers what is built into them for this target.
#
# Needs Docker. LIDI_PLATFORM (linux/amd64 or linux/arm64) builds for another architecture,
# under emulation; releases are built natively.
set -euo pipefail

usage() {
    echo "usage: $0 <version> <dir> | checksums <dir>" >&2
    exit 2
}
[ $# -eq 2 ] || usage

if [ "$1" = checksums ]; then
    cd "$2"
    rm -f SHA256SUMS
    find . -maxdepth 1 -type f -printf '%f\0' | sort -z | xargs -0 sha256sum >../SHA256SUMS.$$
    mv ../SHA256SUMS.$$ SHA256SUMS
    cat SHA256SUMS
    exit
fi

version=$1
# it becomes part of file names
if ! [[ $version =~ ^[A-Za-z0-9][A-Za-z0-9._-]*$ ]]; then
    echo "not a usable version: $version" >&2
    exit 2
fi
REPO=$(cd "$(dirname "$0")/.." && pwd -P)
BUILDER=rust:1.97-bookworm@sha256:0e2bcaef56d041a486784e54104a81aebe0da44bd03019bd70bc0401e42e4a97

mkdir -p "$2"
out=$(cd "$2" && pwd -P)

platform=()
[ -z "${LIDI_PLATFORM:-}" ] || platform=(--platform "$LIDI_PLATFORM")

# The checkout is mounted read-only and copied: cargo-cyclonedx writes beside each Cargo.toml.
docker run --rm --init "${platform[@]}" --user "$(id -u):$(id -g)" \
    --env HOME=/tmp --env VERSION="$version" \
    --volume "$REPO:/src:ro" --volume "$out:/out" \
    "$BUILDER" bash -euo pipefail -c '
    mkdir /tmp/build
    cd /src
    tar -c --exclude=./target --exclude=./.git . | tar -x -C /tmp/build
    cd /tmp/build

    ci/install-tool.sh cargo-cyclonedx /tmp/tools
    cargo build --release --locked --features mimalloc

    target=$(rustc -vV | sed -n "s/^host: //p")
    name=lidi-$VERSION-$target
    mkdir "/tmp/$name"
    for bin in lidi-dir-send lidi-file-receive lidi-file-send lidi-flood-receive \
        lidi-flood-send lidi-network-simulator lidi-receive lidi-receive-oneshot lidi-send \
        lidi-send-oneshot lidi-udp-receive lidi-udp-send; do
        cp "target/release/$bin" "/tmp/$name/"
    done
    cp CONTRIBUTING.md LICENSE README.md SECURITY.md "/tmp/$name/"
    tar -C /tmp --sort=name --owner=0 --group=0 --numeric-owner -czf "/out/$name.tar.gz" "$name"

    # One SBOM per package that ships, then one file of them.
    /tmp/tools/cargo-cyclonedx cyclonedx --format json --spec-version 1.5 --target "$target" \
        --features mimalloc --override-filename sbom
    python3 -I ci/merge-sbom.py "$VERSION" \
        lidi-send/sbom.json lidi-receive/sbom.json lidi-clients/sbom.json \
        >"/out/$name.cdx.json"
'
ls -l "$out"
