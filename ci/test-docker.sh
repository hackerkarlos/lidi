#!/usr/bin/env bash
# Run the behave tests in Docker.
#
#   ci/test-docker.sh                  the full suite, one container per feature file
#   ci/test-docker.sh [behave args]    behave --tags=~fail <behave args>, in one container
#
# TEST_DOCKER_SHARDS (default 4) is the number of containers running at a time. Each has
# its own network, process list and /dev/shm, because scenarios use fixed ports and paths.
# The logs of a full run are in target/test-docker/.
set -euo pipefail
cd "$(dirname "$0")/.."

SHARDS=${TEST_DOCKER_SHARDS:-4}
LOGS=target/test-docker

# Named after the checkout: cargo trusts file times, so two checkouts must not share a target.
ID=lidi-test-$(pwd -P | cksum | cut -d' ' -f1)
RUN_LABEL=lidi-test-run=$ID-$$
export ID RUN_LABEL LOGS

in_container() {
    docker run --rm --init --label "$RUN_LABEL" --cap-add NET_ADMIN --shm-size 2g \
        --volume "$PWD:/src:ro" \
        --volume "$ID-target:/src/target" \
        --volume "$ID-registry:/usr/local/cargo/registry" \
        "$ID" "$@"
}

run_shard() {
    local name start=$SECONDS rc=0
    name=$(basename "$1" .feature)
    in_container behave --tags=~fail "$1" >"$LOGS/$name.log" 2>&1 || rc=$?
    echo "$rc $((SECONDS - start))" >"$LOGS/$name.result"
}
export -f in_container run_shard

# Total of behave's "N scenarios passed, N failed, ..." line, 0 without such a line.
count_scenarios() {
    awk '/^[0-9]+ scenarios? / { n = 0; gsub(/[^0-9]+/, " "); for (i = 1; i <= NF; i++) n += $i }
         END { print n + 0 }' "$1"
}

remove_containers() {
    local left
    left=$(docker ps --quiet --filter "label=$RUN_LABEL")
    # shellcheck disable=SC2086  # one id per word
    [ -z "$left" ] || docker rm --force $left >/dev/null
}
trap remove_containers EXIT

mkdir -p target # the mount point of the volume, in a read-only mount
docker build --tag "$ID" --file ci/test.Dockerfile ci

# The builds of before_all in features/environment.py. It ignores a failed build, and would
# then test the binaries of an earlier run; here a failure stops the run.
in_container bash -euc '
    just release
    cargo build --release --package lidi-clients --no-default-features \
        --features hash,log4rs,tcp,tls,unix --target-dir target/no-inotify
    just release_no_mimalloc'

if [ $# -gt 0 ]; then
    in_container behave --tags=~fail "$@"
    exit
fi

rm -rf "$LOGS"
mkdir -p "$LOGS"
in_container behave --dry-run --tags=~fail --format null features >"$LOGS/dry-run.txt" 2>&1
expected=$(count_scenarios "$LOGS/dry-run.txt")

# Largest file first, so that a long one does not start last.
# shellcheck disable=SC2011,SC2012  # feature files have plain names
ls -S features/*.feature | xargs -P "$SHARDS" -I{} bash -c 'run_shard "$1"' _ {}

failed=0
total=0
for feature in features/*.feature; do
    name=$(basename "$feature" .feature)
    read -r rc seconds <"$LOGS/$name.result"
    count=$(count_scenarios "$LOGS/$name.log")
    total=$((total + count))
    status=ok
    if [ "$rc" -ne 0 ]; then
        status=FAILED
        failed=$((failed + 1))
        grep -A50 -E '^(Failing|Errored) scenarios:' "$LOGS/$name.log" || tail -n 30 "$LOGS/$name.log"
    fi
    printf '%-6s %-28s %4ss  %s\n' "$status" "$name" "$seconds" \
        "$(grep -E '^[0-9]+ scenarios? ' "$LOGS/$name.log" || echo 'no summary')"
done

echo "$total of $expected scenarios accounted for, $failed feature files failed"
[ "$failed" -eq 0 ] && [ "$expected" -gt 0 ] && [ "$total" -eq "$expected" ]
