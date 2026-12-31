#!/usr/bin/env bash
# Test the release files that ci/build-release.sh makes for this machine's architecture.
#
#   ci/test-release.sh          build them into a temporary directory, then test them
#   ci/test-release.sh <dir>    test what is in <dir>, which is not changed
#
# Checked: SHA256SUMS, the content of the archive, the SBOM, and that every binary starts on a
# plain Debian 12 with only the OpenSSL package that the Ansible roles install. A <dir> without
# SHA256SUMS (a release build before publishing) is tested without that check.
#
# Needs Docker and jq. LIDI_PLATFORM (linux/amd64 or linux/arm64) is given to both scripts.
set -euo pipefail
REPO=$(cd "$(dirname "$0")/.." && pwd -P)
DEBIAN=debian:12-slim@sha256:8fc23199a66929a35c183c2592c022cd5a99f07fd512fc0e1b9cee4b7329fe2c
VERSION=v0.0.0-test

BINARIES="lidi-dir-send lidi-file-receive lidi-file-send lidi-flood-receive lidi-flood-send
    lidi-network-simulator lidi-receive lidi-receive-oneshot lidi-send lidi-send-oneshot
    lidi-udp-receive lidi-udp-send"
DOCS="CONTRIBUTING.md LICENSE README.md SECURITY.md"

# under target/: /tmp may be mounted noexec, and the binaries run from here
mkdir -p "$REPO/target"
tmp=$(mktemp -d "$REPO/target/test-release-XXXXXX")
trap 'rm -rf "$tmp"' EXIT

fail() {
    echo "FAIL: $*" >&2
    exit 1
}

built=
if [ $# -gt 0 ]; then
    dist=$(cd "$1" && pwd -P)
else
    built=yes
    dist=$tmp/dist
    # shellcheck disable=SC2016  # the last one must arrive unexpanded
    for bad in '' 'v1/../x' 'v1 x' '-v1' 'v1$(id)'; do
        status=0
        "$REPO/ci/build-release.sh" "$bad" "$tmp/rejected" 2>/dev/null || status=$?
        [ "$status" -eq 2 ] || fail "version '$bad' was not rejected (exit $status)"
        [ ! -e "$tmp/rejected" ] || fail "version '$bad' created files"
    done
    echo "ok: unusable versions are rejected"
    "$REPO/ci/build-release.sh" "$VERSION" "$dist"
    "$REPO/ci/build-release.sh" checksums "$dist"
fi

case ${LIDI_PLATFORM:-$(uname -m)} in
    x86_64 | linux/amd64) triple=x86_64-unknown-linux-gnu platform=linux/amd64 ;;
    aarch64 | linux/arm64) triple=aarch64-unknown-linux-gnu platform=linux/arm64 ;;
    *) fail "unknown architecture" ;;
esac
archives=("$dist"/lidi-*-"$triple".tar.gz)
[ -f "${archives[0]}" ] && [ ${#archives[@]} -eq 1 ] || fail "one archive for $triple expected in $dist"
name=$(basename "${archives[0]}" .tar.gz)
sbom=$dist/$name.cdx.json

if [ -f "$dist/SHA256SUMS" ]; then
    (cd "$dist" && sha256sum --check --strict SHA256SUMS) || fail "SHA256SUMS does not verify"
    listed=$(awk '{print $2}' "$dist/SHA256SUMS" | sort)
    present=$(find "$dist" -maxdepth 1 -type f ! -name SHA256SUMS -printf '%f\n' | sort)
    [ "$listed" = "$present" ] || fail "SHA256SUMS does not list exactly the files: $listed"
    echo "ok: SHA256SUMS lists every file and verifies"
else
    echo "not checked: there is no SHA256SUMS in $dist"
fi

# A changed archive or manifest in a given directory must be noticed: this script, on a copy.
if [ -n "$built" ]; then
    for change in archive manifest; do
        rm -rf "$tmp/changed"
        cp -r "$dist" "$tmp/changed"
        case $change in
            archive) echo x >>"$tmp/changed/$name.tar.gz" ;;
            manifest) sed -i 1d "$tmp/changed/SHA256SUMS" ;;
        esac
        if "$REPO/ci/test-release.sh" "$tmp/changed" >"$tmp/changed.log" 2>&1; then
            fail "a changed $change passes"
        fi
        grep -q '^FAIL: SHA256SUMS ' "$tmp/changed.log" ||
            { cat "$tmp/changed.log"; fail "a changed $change failed for another reason"; }
    done
    echo "ok: a changed archive or manifest is noticed"
fi

# shellcheck disable=SC2086  # one name per word
wanted=$(printf "$name/%s\n" $BINARIES $DOCS | sort)
got=$(tar -tzf "$dist/$name.tar.gz" | grep -v '/$' | sort)
[ "$got" = "$wanted" ] || fail "archive content differs: $(diff <(echo "$wanted") <(echo "$got"))"
echo "ok: the archive holds the 12 binaries and the documents"

jq -e '.bomFormat == "CycloneDX" and (.components | length > 0)' "$sbom" >/dev/null ||
    fail "$sbom is not a CycloneDX SBOM"
for component in raptorq openssl mimalloc lidi-protocol lidi-command-utils; do
    jq -e --arg c "$component" 'any(.components[]; .name == $c)' "$sbom" >/dev/null ||
        fail "the SBOM does not name $component"
done
for root in lidi-send lidi-receive lidi-clients; do
    jq -e --arg c "$root" 'any(.components[], .metadata.component; .name == $c)' "$sbom" >/dev/null ||
        fail "the SBOM does not name $root"
done
jq -e '[.components[]."bom-ref"] | length == (unique | length)' "$sbom" >/dev/null ||
    fail "the SBOM lists a component twice"
jq -e '([.metadata.component."bom-ref", (.components[] | ., (.components // [])[] | ."bom-ref")]) as $refs
    | all(.dependencies[]; ([.ref] + (.dependsOn // [])) - $refs == [])' "$sbom" >/dev/null ||
    fail "the SBOM's dependencies name something it does not list"
echo "ok: the SBOM is CycloneDX and names the crates that are built in"

mkdir "$tmp/unpacked"
tar -xzf "$dist/$name.tar.gz" -C "$tmp/unpacked"
# echo puts the names on one line, for the script in the container.
# shellcheck disable=SC2016,SC2086,SC2116
docker run --rm --platform "$platform" --volume "$tmp/unpacked/$name:/opt/lidi:ro" "$DEBIAN" sh -ec '
    apt-get update >/dev/null
    apt-get install -y --no-install-recommends openssl >/dev/null 2>&1
    for bin in '"$(echo $BINARIES)"'; do
        /opt/lidi/$bin --help >/tmp/help 2>&1 || { cat /tmp/help; echo "FAIL: $bin does not start"; exit 1; }
        [ -s /tmp/help ] || { echo "FAIL: $bin printed nothing"; exit 1; }
        echo "   starts: $bin"
    done' || fail "a binary does not start on plain Debian 12"
echo "ok: every binary starts on Debian 12 with the openssl package"
