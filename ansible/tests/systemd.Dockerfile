# Images for ansible/tests/run.sh: `target` is a Debian 12 server with systemd and
# sshd that the playbook is run against, `controller` runs ansible and ansible-lint.

FROM debian:12-slim@sha256:8fc23199a66929a35c183c2592c022cd5a99f07fd512fc0e1b9cee4b7329fe2c AS base

# The apt lists stay: the play installs a package on the target.
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        iproute2 openssh-client procps python3 python3-apt

FROM base AS controller

RUN apt-get install -y --no-install-recommends python3-venv \
    && python3 -m venv /opt/ansible \
    && /opt/ansible/bin/pip install --no-cache-dir ansible-core==2.19.3 ansible-lint==25.9.2
ENV PATH=/opt/ansible/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin \
    ANSIBLE_HOST_KEY_CHECKING=False ANSIBLE_NOCOLOR=1 LANG=C.UTF-8

FROM base AS target

# A privileged container shares the kernel of the Docker VM. Nothing in it may
# apply sysctls, load modules or drive devices at boot, and no distribution
# sysctl file may be left for a playbook's `sysctl --system` to apply.
RUN apt-get install -y --no-install-recommends openssh-server socat sudo systemd systemd-sysv \
    && rm -rf /etc/sysctl.conf /etc/sysctl.d/* /usr/lib/sysctl.d/* \
    && for unit in systemd-sysctl.service systemd-modules-load.service systemd-udevd.service \
        systemd-udev-trigger.service systemd-udevd-control.socket systemd-udevd-kernel.socket \
        systemd-binfmt.service proc-sys-fs-binfmt_misc.automount getty.target console-getty.service; do \
        ln -sf /dev/null "/etc/systemd/system/$unit"; \
    done \
    && mkdir -p /root/.ssh && chmod 700 /root/.ssh

# Before systemd starts: make /proc/sys read-only except the network namespace's
# own tree, and put a small stand-in file over net.core.rmem_max. The real value
# belongs to the Docker VM and cannot be written from a container; the stand-in
# shows whether, and when, the play raises it.
RUN printf '%s\n' '#!/bin/sh' 'set -eu' \
        'mount --bind /proc/sys /proc/sys' \
        'mount -o remount,ro,bind /proc/sys' \
        'mount --bind /proc/sys/net /proc/sys/net' \
        'mount -o remount,rw,bind /proc/sys/net' \
        'echo 212992 > /var/rmem_max' \
        'mount --bind /var/rmem_max /proc/sys/net/core/rmem_max' \
        'exec /sbin/init' > /usr/local/sbin/test-init \
    && chmod 755 /usr/local/sbin/test-init
STOPSIGNAL SIGRTMIN+3
CMD ["/usr/local/sbin/test-init"]
