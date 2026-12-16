# The system every Buildroot make runs in (see ../src/root.rs): a compiler, the
# programs Buildroot asks its machine for, and nothing else. Some of those
# Buildroot can build itself (bison, cmake, flex, m4, zstd). They are here
# because a build without them downloads their sources, and a product's lock
# names every download. m4 is a later Debian's: Buildroot takes none older than
# 1.4.21. libssl-dev is for a kernel whose config asks for certificates and whose
# product does not ask Buildroot for its own OpenSSL.
#
# The same files on every machine: the base is pinned by digest, and the
# packages are Debian's as they were on the base's own date. Any change here
# moves every Buildroot step's key.
FROM docker.io/library/debian:trixie-slim@sha256:a72b4433de1cf7d6bae0c4cee74d0547f58601a643b3375f070c51600d63b6b2
RUN set -eu; \
    rm /etc/apt/sources.list.d/debian.sources; \
    for s in "debian trixie" "debian trixie-updates" "debian-security trixie-security" "debian sid"; do \
        set -- $s; \
        echo "deb [check-valid-until=no signed-by=/usr/share/keyrings/debian-archive-keyring.pgp] http://snapshot.debian.org/archive/$1/20261104T212339Z $2 main"; \
    done > /etc/apt/sources.list; \
    printf 'Package: *\nPin: release n=sid\nPin-Priority: 1\n' > /etc/apt/preferences; \
    export DEBIAN_FRONTEND=noninteractive; \
    apt-get -o Acquire::Retries=5 update; \
    apt-get -o Acquire::Retries=5 install -y --no-install-recommends \
        bc bison build-essential bzip2 ca-certificates cmake cpio file flex gawk git libssl-dev m4/sid \
        python3 rsync unzip wget xz-utils zstd; \
    rm -rf /etc/apt/preferences /var/lib/apt /var/cache /var/log /tmp/*; \
    mkdir -p /var/cache /var/log /var/lib/apt
