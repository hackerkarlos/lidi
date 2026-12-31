#!/usr/bin/env bash
# Put one of the tools that CI needs into a directory, at a fixed version, checked against its
# SHA-256 before anything of it is used.
#
#   ci/install-tool.sh <cargo-hack|cargo-deny|cargo-cyclonedx> <directory>
#
# Linux, x86_64 or aarch64. To change a version, take the new SHA-256 from the release page of
# the project.
set -euo pipefail

usage() {
    echo "usage: $0 <cargo-hack|cargo-deny|cargo-cyclonedx> <directory>" >&2
    exit 2
}
[ $# -eq 2 ] || usage
tool=$1
dir=$2
arch=$(uname -m)

case $tool-$arch in
    cargo-hack-x86_64)
        url=https://github.com/taiki-e/cargo-hack/releases/download/v0.6.48/cargo-hack-x86_64-unknown-linux-gnu.tar.gz
        sha256=45c033a88668a4ed9b38505c8ac13c60797d4db7a82a9eee240b4fb57c556eb9
        ;;
    cargo-hack-aarch64)
        url=https://github.com/taiki-e/cargo-hack/releases/download/v0.6.48/cargo-hack-aarch64-unknown-linux-gnu.tar.gz
        sha256=c8e0d91070b6abc5a408ede2ffbe79fcaf012034227a7278d66cf9dc4becd80f
        ;;
    cargo-deny-x86_64)
        url=https://github.com/EmbarkStudios/cargo-deny/releases/download/0.22.3/cargo-deny-0.22.3-x86_64-unknown-linux-musl.tar.gz
        sha256=f035cdae94653ba549241b4ef9e442b35649e9f7f5c1ee462381571763a9ff8c
        ;;
    cargo-deny-aarch64)
        url=https://github.com/EmbarkStudios/cargo-deny/releases/download/0.22.3/cargo-deny-0.22.3-aarch64-unknown-linux-musl.tar.gz
        sha256=7058ed596d0c395c793f8b9da2a5f9c1701bcf80988bead0e3774b30fc15b68d
        ;;
    cargo-cyclonedx-x86_64)
        url=https://github.com/CycloneDX/cyclonedx-rust-cargo/releases/download/cargo-cyclonedx-0.5.10/cargo-cyclonedx-x86_64-unknown-linux-gnu.tar.xz
        sha256=2e4ef64a53c0a38d4b7d805c593b5f47ecd29821e98d81e484d03abaa0edb95f
        ;;
    cargo-cyclonedx-aarch64)
        url=https://github.com/CycloneDX/cyclonedx-rust-cargo/releases/download/cargo-cyclonedx-0.5.10/cargo-cyclonedx-aarch64-unknown-linux-gnu.tar.xz
        sha256=6931b234914fa9be8686f46bd1ce71358b4be6d4cd3ce6b7082bec2313e59a8e
        ;;
    *) usage ;;
esac

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
archive=$tmp/${url##*/}

curl --proto '=https' --tlsv1.2 --fail --silent --show-error --location --retry 3 \
    --output "$archive" "$url"
echo "$sha256  $archive" | sha256sum --check --strict
mkdir "$tmp/unpacked"
tar -xf "$archive" -C "$tmp/unpacked"
binary=$(find "$tmp/unpacked" -type f -name "$tool" -print -quit)
[ -n "$binary" ] || { echo "no $tool in $url" >&2; exit 1; }
mkdir -p "$dir"
install -m 755 "$binary" "$dir/$tool"
