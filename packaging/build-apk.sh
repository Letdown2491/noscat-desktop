#!/bin/sh
# Builds the Alpine package for a released version, inside an Alpine
# container (abuild refuses to run as root, so a builder user does it):
#
#   mkdir -p packaging/apk/out
#   podman run --rm -v "$PWD/packaging:/srv:ro,Z" -v "$PWD/packaging/apk/out:/out:Z" \
#     docker.io/library/alpine:3.22 sh /srv/build-apk.sh 0.11.0
#
# The release workflow runs the same command. abuild downloads the tag's
# source from GitHub, so the tag must already be pushed.
#
# The build runs every dependency's build script, so this container never
# holds the release key: it signs with a throwaway key, and sign-apk.sh,
# in a fresh container that runs nothing from the build, signs the result
# with the real one. The packaging folder is mounted read-only, so the
# build cannot change the script that signs it.
#
# Output: /out/noscat-desktop-<version>-r0-x86_64.apk
set -eu

VERSION="${1:?usage: build-apk.sh <version>, such as 0.11.0}"
WORK=/home/builder/pkg/noscat-desktop
OUT=/out
KEYNAME=noscat-desktop
# rustup-init and the toolchain, pinned so a tag builds the same later.
RUSTUP_VERSION=1.29.3
RUSTUP_SHA256=1552169aba2836777136ccff7a381e95c17233b5d8250cd5e10ae3cb971bfcfc
RUST_VERSION=1.100.1

apk add -q abuild build-base sudo curl openssl pkgconf fontconfig-dev \
	freetype-dev libxkbcommon-dev libxcb-dev wayland-dev \
	vulkan-loader-dev pipewire-dev perl nasm bash diffutils

# A build container, not a security boundary: the builder may use sudo,
# which abuild needs to install the build dependencies.
adduser -D builder 2>/dev/null || true
addgroup builder abuild 2>/dev/null || true
echo 'builder ALL=(ALL) NOPASSWD: ALL' > /etc/sudoers.d/builder
chmod 0440 /etc/sudoers.d/builder
mkdir -p /var/cache/distfiles "$WORK" "$OUT"
chown root:abuild /var/cache/distfiles
chmod g+w /var/cache/distfiles
sed "s/^pkgver=.*/pkgver=$VERSION/" /srv/apk/APKBUILD > "$WORK/APKBUILD"
chown -R builder:builder /home/builder

curl -fsSL -o /tmp/rustup-init \
	"https://static.rust-lang.org/rustup/archive/$RUSTUP_VERSION/x86_64-unknown-linux-musl/rustup-init"
echo "$RUSTUP_SHA256  /tmp/rustup-init" | sha256sum -c -
chmod 0755 /tmp/rustup-init
su builder -c "/tmp/rustup-init -y --default-toolchain $RUST_VERSION --profile minimal"

# The key's file name is part of each signature, so it stays
# noscat-desktop.rsa: people install the public half as
# /etc/apk/keys/noscat-desktop.rsa.pub.
# A throwaway key: sign-apk.sh replaces its signature with the release
# key's.
install -d -o builder -g builder -m 0700 /home/builder/.abuild
(umask 077 && openssl genrsa -out "/home/builder/.abuild/$KEYNAME.rsa" 4096 2>/dev/null)
openssl rsa -in "/home/builder/.abuild/$KEYNAME.rsa" -pubout \
	-out "/home/builder/.abuild/$KEYNAME.rsa.pub" 2>/dev/null
echo "PACKAGER_PRIVKEY=\"/home/builder/.abuild/$KEYNAME.rsa\"" > /home/builder/.abuild/abuild.conf
chown -R builder:builder /home/builder/.abuild
# abuild indexes the built package as the builder and checks its
# signature against /etc/apk/keys, so the copy there must be readable.
install -m 0644 "/home/builder/.abuild/$KEYNAME.rsa.pub" /etc/apk/keys/

su builder -c "cd $WORK && abuild checksum && abuild -r"

# The file name carries no architecture by default; add it.
ARCH=$(apk --print-arch)
find /home/builder/packages -name "noscat-desktop-$VERSION-*.apk" | while read -r f; do
	cp "$f" "$OUT/$(basename "$f" .apk)-$ARCH.apk"
done
ls -la "$OUT"
