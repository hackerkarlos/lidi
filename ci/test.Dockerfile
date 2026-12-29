# Image for `just test-docker` (see ci/test-docker.sh). It holds the toolchain and
# the test tools only: the repository and the cargo target directory are mounted.

FROM ghcr.io/casey/just:1.58.0@sha256:1a55f946f0877f3ba79da79f1b848a4454401bb6d8fcdcdaf34df1999a929224 AS just

# The TLS scenarios create an expired certificate with `openssl x509 -not_before`,
# which needs OpenSSL >= 3.4. Bookworm has 3.0, where the test PKI is silently left
# incomplete, so take the command (with its own loader and libraries) from trixie.
FROM debian:trixie-slim@sha256:faa19aad47c2bab02ff384beff2e98af8a452d6a089015a639b502e123d48979 AS openssl
RUN apt-get update \
    && apt-get install -y --no-install-recommends openssl \
    && mkdir -p /opt/openssl/lib \
    && cp /usr/bin/openssl /opt/openssl/ \
    && ldd /usr/bin/openssl | grep -o '/[^ ]*' | xargs -I{} cp -L {} /opt/openssl/lib/ \
    && printf '#!/bin/sh\nexec /opt/openssl/lib/ld-linux-* --library-path /opt/openssl/lib /opt/openssl/openssl "$@"\n' \
        > /opt/openssl/run \
    && chmod 755 /opt/openssl/run

FROM rust:1.97-bookworm@sha256:0e2bcaef56d041a486784e54104a81aebe0da44bd03019bd70bc0401e42e4a97

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        iproute2 libcap2-bin libssl-dev pkg-config procps python3-venv valgrind \
    && rm -rf /var/lib/apt/lists/* \
    # lets the unprivileged test user shape traffic when run with --cap-add NET_ADMIN
    && setcap cap_net_admin+ep "$(readlink -f "$(command -v tc)")"

COPY --from=just /just /usr/local/bin/
COPY --from=openssl /opt/openssl /opt/openssl
RUN ln -s /opt/openssl/run /usr/local/bin/openssl \
    && openssl x509 -help 2>&1 | grep -q -- -not_before

RUN python3 -m venv /opt/venv \
    && /opt/venv/bin/pip install --no-cache-dir behave==1.3.3 psutil==7.2.2
ENV PATH=/opt/venv/bin:$PATH PYTHONDONTWRITEBYTECODE=1

# Like upstream's CI, the tests do not run as root: root ignores the read-only
# directory permissions that some scenarios rely on. Named volumes mounted on these
# directories take over their owner.
RUN useradd --uid 1000 --create-home tester \
    && mkdir -p /src/target /usr/local/cargo/registry \
    && chown -R tester: /src /usr/local/cargo/registry
USER tester
WORKDIR /src
