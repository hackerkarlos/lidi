#!/usr/bin/env bash
# Test ci/install-tool.sh: every tool is downloaded, matches its checksum and runs, and a
# download that does not match its checksum installs nothing. Linux only; needs the network.
set -euo pipefail
cd "$(dirname "$0")/.."

# under target/: /tmp may be mounted noexec
mkdir -p target
tmp=$(mktemp -d "$PWD/target/test-install-XXXXXX")
trap 'rm -rf "$tmp"' EXIT

fail() {
    echo "FAIL: $*" >&2
    exit 1
}

for tool in cargo-hack cargo-deny cargo-cyclonedx; do
    ci/install-tool.sh "$tool" "$tmp/bin"
    [ -x "$tmp/bin/$tool" ] || fail "$tool was not installed"
    case $tool in
        cargo-hack) "$tmp/bin/$tool" hack --version ;;
        cargo-deny) "$tmp/bin/$tool" --version ;;
        cargo-cyclonedx) "$tmp/bin/$tool" cyclonedx --version ;;
    esac
done
echo "ok: every tool is installed and runs"

# the same script, expecting other bytes
sed -E 's/[0-9a-f]{64}/'"$(printf '0%.0s' {1..64})"'/' ci/install-tool.sh >"$tmp/install-tool.sh"
for tool in cargo-hack cargo-deny cargo-cyclonedx; do
    if bash "$tmp/install-tool.sh" "$tool" "$tmp/bad" >"$tmp/bad.log" 2>&1; then
        fail "$tool: a download with another checksum was accepted"
    fi
    grep -q 'FAILED' "$tmp/bad.log" || { cat "$tmp/bad.log"; fail "$tool: it failed for another reason"; }
    [ ! -e "$tmp/bad/$tool" ] || fail "$tool: installed despite the checksum"
done
echo "ok: a wrong checksum installs nothing"

status=0
ci/install-tool.sh no-such-tool "$tmp/bin" || status=$?
[ "$status" -eq 2 ] || fail "an unknown tool was not rejected (exit $status)"
echo "ok: an unknown tool is rejected"
