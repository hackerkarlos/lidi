# NOTE: use Google's "distroless with libgcc1" base image, see:
#       https://github.com/GoogleContainerTools/distroless/blob/6755e21ccd99ddead6edc8106ba03888cbeed41a/cc/README.md
ARG BASE_IMAGE_FINAL_STAGES="gcr.io/distroless/cc:nonroot@sha256:147226966a55b5d45e282d5c504872f2b0abcc2ef2a3a7eba44f8e175f872bdd"

FROM rust:1.97-bookworm@sha256:0e2bcaef56d041a486784e54104a81aebe0da44bd03019bd70bc0401e42e4a97 AS builder

COPY --from=ghcr.io/casey/just:1.58.0@sha256:1a55f946f0877f3ba79da79f1b848a4454401bb6d8fcdcdaf34df1999a929224 /just /usr/local/bin/

WORKDIR /usr/src/lidi
COPY . .
RUN just release

FROM ${BASE_IMAGE_FINAL_STAGES} AS send

COPY --from=builder --chown=root:root --chmod=755 /usr/src/lidi/target/release/lidi-send /usr/local/bin/
ENTRYPOINT ["lidi-send"]

FROM ${BASE_IMAGE_FINAL_STAGES} AS receive

COPY --from=builder --chown=root:root --chmod=755 /usr/src/lidi/target/release/lidi-receive /usr/local/bin/
ENTRYPOINT ["lidi-receive"]
