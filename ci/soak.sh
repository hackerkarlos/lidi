#!/usr/bin/env bash
# The soak test: lidi-send and lidi-receive under load over a lossy loopback, in a detached
# container with its own time and resource limits (see ci/soak.py and doc/ACCEPTANCE.md).
#
#   ci/soak.sh start [seconds [sample interval [soak.py options]]]
#                                                  default 28800 and 10: 8 hours
#   ci/soak.sh status                              state and last progress lines
#   ci/soak.sh stop                                end early (the verdict is then FAIL)
#   ci/soak.sh evaluate                            PASS or FAIL, after the run has ended
#   ci/soak.sh remove                              delete the container and its results
#
# SOAK_NAME (default lidi-soak) names the container and the volume with the results.
# start refuses to build when Docker's disk has too little room (SOAK_IMAGE_FREE_GB, 6,
# before the image and SOAK_BUILD_FREE_GB, 4, before the release build).
# Runs on Linux with Docker. Once started it needs neither this shell nor this checkout.
set -euo pipefail
cd "$(dirname "$0")/.."

NAME=${SOAK_NAME:-lidi-soak}
# The image and the cargo volumes of ci/test-docker.sh.
ID=lidi-test-$(pwd -P | cksum | cut -d' ' -f1)

# The free space, in KiB, of the disk that holds Docker's images and volumes, which may be
# inside a VM: seen from a container of an image the test image is built from anyway.
docker_free_kib() {
    local image
    image=$(sed -n 's/^FROM \(debian:[^ ]*\).*/\1/p' ci/test.Dockerfile)
    docker run --rm --network none "$image" df -Pk / | awk 'NR == 2 { print $4 }'
}

require_free() {
    local need=$1 before=$2 free
    free=$(docker_free_kib)
    if ! [ "$free" -ge "$((need * 1024 * 1024))" ]; then
        echo "soak: ${free:-unknown} KiB free on Docker's disk, $need GiB wanted before $before" >&2
        exit 1
    fi
}

image_of_container() {
    docker inspect --format '{{.Config.Image}}' "$NAME"
}

running() {
    [ "$(docker inspect --format '{{.State.Running}}' "$NAME" 2>/dev/null)" = true ]
}

start() {
    local duration=${1:-28800} interval=${2:-10}
    shift $(($# < 2 ? $# : 2))
    if docker inspect "$NAME" >/dev/null 2>&1 || docker volume inspect "$NAME" >/dev/null 2>&1; then
        echo "soak: $NAME exists: evaluate it, then 'ci/soak.sh remove'" >&2
        exit 1
    fi

    mkdir -p target
    require_free "${SOAK_IMAGE_FREE_GB:-6}" 'the image build'
    docker build --quiet --tag "$ID" --file ci/test.Dockerfile ci >/dev/null
    require_free "${SOAK_BUILD_FREE_GB:-4}" 'the release build'
    # The build the ansible playbook does: release, default features, the lock file.
    docker run --rm --init \
        --volume "$PWD:/src:ro" \
        --volume "$ID-target:/src/target" \
        --volume "$ID-registry:/usr/local/cargo/registry" \
        "$ID" cargo build --release --locked -p lidi-send -p lidi-receive \
        --target-dir target/no-mimalloc

    trap 'docker rm --force "$NAME" >/dev/null 2>&1; docker volume rm "$NAME" >/dev/null 2>&1' ERR
    docker volume create "$NAME" >/dev/null
    # The run gets copies, so that later builds and syncs of this checkout do not touch it.
    docker run --rm --network none --user 0 \
        --volume "$PWD:/src:ro" \
        --volume "$ID-target:/src/target:ro" \
        --volume "$NAME:/soak" \
        "$ID" sh -c 'cp /src/target/no-mimalloc/release/lidi-send \
            /src/target/no-mimalloc/release/lidi-receive \
            /src/ci/soak.py /src/ci/soak_verdict.py /soak/ && chown -R tester: /soak'
    docker run --detach --init --name "$NAME" --restart no \
        --network none --cap-add NET_ADMIN \
        --cpus 4 --memory 3g --memory-swap 3g --pids-limit 512 \
        --log-opt max-size=5m --log-opt max-file=2 \
        --volume "$NAME:/soak" \
        "$ID" timeout --kill-after=600 "$((duration + 900))" \
        python3 -B /soak/soak.py --results /soak/results --bin /soak \
        --duration "$duration" --interval "$interval" "$@" >/dev/null
    sleep 5
    if ! running; then
        docker logs "$NAME" >&2
        echo "soak: did not stay up" >&2
        false
    fi
    trap - ERR
    docker logs "$NAME" 2>&1 | grep WARNING || true
    echo "soak: $NAME started for $duration s; 'ci/soak.sh status' shows it"
}

status() {
    docker inspect --format \
        'state={{.State.Status}} exit={{.State.ExitCode}} oom={{.State.OOMKilled}} restarts={{.RestartCount}} started={{.State.StartedAt}} finished={{.State.FinishedAt}}' \
        "$NAME"
    docker logs --tail 5 "$NAME"
    if running; then
        docker stats --no-stream --format 'cpu={{.CPUPerc}} memory={{.MemUsage}}' "$NAME"
        docker exec "$NAME" sh -c 'du -sh /soak/results; df -h /soak | tail -n 1'
    fi
}

evaluate() {
    if running; then
        echo "soak: $NAME is still running" >&2
        exit 1
    fi
    local image out=target/soak-results/$NAME
    image=$(image_of_container)
    status
    mkdir -p target/soak-results
    rm -rf "$out"
    docker cp "$NAME:/soak/results" "$out"
    echo "results copied to $PWD/$out"
    local state
    state=$(docker inspect --format '{{.State.ExitCode}} {{.State.OOMKilled}} {{.RestartCount}}' "$NAME")
    local rc=0
    docker run --rm --network none --volume "$NAME:/soak:ro" "$image" \
        python3 -B /soak/soak_verdict.py /soak/results || rc=$?
    if [ "$state" != "0 false 0" ]; then
        echo "FAIL: the container did not exit cleanly (exit code, OOM killed, restarts: $state)"
        echo "VERDICT: FAIL"
        rc=1
    fi
    exit "$rc"
}

case ${1:-} in
    start) shift; start "$@" ;;
    status) status ;;
    stop) docker stop --time 600 "$NAME" >/dev/null && status ;;
    evaluate) evaluate ;;
    remove)
        docker rm --force "$NAME" >/dev/null 2>&1 || true
        docker volume rm "$NAME" >/dev/null 2>&1 || true
        ;;
    *)
        sed -n '2,15p' "$0" >&2
        exit 2
        ;;
esac
