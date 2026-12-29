#!/usr/bin/env bash
# Run the behave tests in Docker.
#
#   ci/test-docker.sh                  the full suite, one container per feature file
#   ci/test-docker.sh [behave args]    `just test <behave args>`, in one container
#
# TEST_DOCKER_SHARDS (1 to 4; 4 when unset or empty) is the number of containers running at
# a time. Each has its own network, process list and /dev/shm, because scenarios use fixed
# ports and paths. A full run writes its logs to a new directory in target/test-docker/ and
# keeps those of the last 10 finished runs.
#
# Runs on Linux only: it needs flock(1).
set -euo pipefail
cd "$(dirname "$0")/.."

SHARDS=${TEST_DOCKER_SHARDS:-4}
case $SHARDS in
    [1-4]) ;;
    *)
        echo "TEST_DOCKER_SHARDS must be an integer from 1 to 4, not '$SHARDS'" >&2
        exit 2
        ;;
esac

LOGS_ROOT=target/test-docker
KEEP_RUNS=10

# Named after the checkout: cargo trusts file times, so two checkouts must not share a target.
ID=lidi-test-$(pwd -P | cksum | cut -d' ' -f1)
RUN_LABEL=lidi-test-run=$ID-$$
export ID RUN_LABEL

in_container() {
    docker run --rm --init --label "$RUN_LABEL" --cap-add NET_ADMIN --shm-size 2g \
        --volume "$PWD:/src:ro" \
        --volume "$ID-target:/src/target" \
        --volume "$ID-registry:/usr/local/cargo/registry" \
        "$ID" "$@"
}

# The tests to select are defined in one place, the `test` recipe.
just_test() {
    in_container just test "$@"
}

run_shard() {
    local name start=$SECONDS rc=0
    name=$(basename "$1" .feature)
    just_test "$1" >"$LOGS/$name.log" 2>&1 || rc=$?
    echo "$rc $((SECONDS - start))" >"$LOGS/$name.result"
}
export -f in_container just_test run_shard

# count_scenarios <status> <log>: the number for one status in behave's summary line
# "N scenarios passed, N failed, N skipped, N untested", 0 when it is not there.
count_scenarios() {
    awk -v status="$1" '
        /^[0-9]+ scenarios? passed/ {
            n = 0
            sub(/ scenarios?/, "")
            parts = split($0, part, ", ")
            for (i = 1; i <= parts; i++) {
                split(part[i], word, " ")
                if (word[2] == status) n = word[1]
            }
        }
        END { print n + 0 }' "$2"
}

# Creates this run's log directory and locks it (descriptor 9) until the run ends, however
# it ends. Called with the lock on LOGS_ROOT held, so no other run sees it unlocked.
create_logs() {
    LOGS=$(mktemp -d "$LOGS_ROOT/$(date +%Y%m%d-%H%M%S.%3N)-XXXXXX")
    export LOGS
    exec 9>"$LOGS/lock"
    flock 9
}

# Removes the oldest logs of finished runs: those whose lock is free. The names sort by
# start time. Called with the lock on LOGS_ROOT held.
remove_old_logs() {
    local dir excess finished=()
    for dir in "$LOGS_ROOT"/*/; do
        if flock --nonblock "$dir/lock" true; then
            finished+=("$dir")
        fi
    done
    excess=$((${#finished[@]} - KEEP_RUNS))
    [ "$excess" -le 0 ] || rm -rf "${finished[@]:0:excess}"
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
    just_test "$@"
    exit
fi

mkdir -p "$LOGS_ROOT"
{
    flock 8
    create_logs
    remove_old_logs
} 8>"$LOGS_ROOT/lock"
echo "logs: $PWD/$LOGS"

# A dry run leaves every selected scenario "untested", and "skipped" those the tags exclude.
just_test --dry-run --format null features >"$LOGS/dry-run.txt" 2>&1
expected=$(count_scenarios untested "$LOGS/dry-run.txt")
excluded=$(count_scenarios skipped "$LOGS/dry-run.txt")

# Largest file first, so that a long one does not start last.
# shellcheck disable=SC2011,SC2012  # feature files have plain names
ls -S features/*.feature | xargs -P "$SHARDS" -I{} bash -c 'run_shard "$1"' _ {}

failed=0
passed=0
skipped=0
for feature in features/*.feature; do
    name=$(basename "$feature" .feature)
    read -r rc seconds <"$LOGS/$name.result"
    passed=$((passed + $(count_scenarios passed "$LOGS/$name.log")))
    skipped=$((skipped + $(count_scenarios skipped "$LOGS/$name.log")))
    status=ok
    if [ "$rc" -ne 0 ]; then
        status=FAILED
        failed=$((failed + 1))
        grep -A50 -E '^(Failing|Errored) scenarios:' "$LOGS/$name.log" || tail -n 30 "$LOGS/$name.log"
    fi
    printf '%-6s %-28s %4ss  %s\n' "$status" "$name" "$seconds" \
        "$(grep -E '^[0-9]+ scenarios? ' "$LOGS/$name.log" || echo 'no summary')"
done

echo "$passed of $expected selected scenarios passed, $failed feature files failed," \
    "$((skipped - excluded)) unexpected skips"
[ "$failed" -eq 0 ] && [ "$expected" -gt 0 ] && [ "$passed" -eq "$expected" ] \
    && [ "$skipped" -eq "$excluded" ]
