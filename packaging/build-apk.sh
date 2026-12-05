#!/bin/sh
# Builds the Alpine package for a released version, inside an Alpine
# container (abuild refuses to run as root, so a builder user does it):
#
#   podman run --rm -v "$PWD:/srv:Z" -w /srv -e APK_SIGN_PRIVATE_KEY \
#     docker.io/library/alpine:3.22 sh packaging/build-apk.sh 0.10.0
#
# The release workflow runs the same command. abuild downloads the tag's
# source from GitHub, so the tag must already be pushed.
#
# APK_SIGN_PRIVATE_KEY is the private half of packaging/apk/
# noscat-desktop.rsa.pub (a repository secret in CI). Every release is
# signed with it, so people trust the public key once. Without it, the
# build signs with a throwaway key, for local testing only.
#
# Output: packaging/apk/out/noscat-desktop-<version>-r0-x86_64.apk
set -eu

VERSION="${1:?usage: build-apk.sh <version>, such as 0.10.0}"
WORK=/home/builder/pkg/noscat-desktop
OUT=/srv/packaging/apk/out
KEYNAME=noscat-desktop

apk add -q abuild build-base sudo curl openssl pkgconf fontconfig-dev \
	freetype-dev libxkbcommon-dev libxcb-dev wayland-dev \
	vulkan-loader-dev dbus-dev clang-dev

# A build container, not a security boundary: the builder may use sudo,
# which abuild needs to install the build dependencies.
adduser -D builder 2>/dev/null || true
addgroup builder abuild 2>/dev/null || true
echo 'builder ALL=(ALL) NOPASSWD: ALL' > /etc/sudoers.d/builder
chmod 0440 /etc/sudoers.d/builder
mkdir -p /var/cache/distfiles "$WORK" "$OUT"
chown root:abuild /var/cache/distfiles
chmod g+w /var/cache/distfiles
sed "s/^pkgver=.*/pkgver=$VERSION/" /srv/packaging/apk/APKBUILD > "$WORK/APKBUILD"
chown -R builder:builder /home/builder

su builder -c "curl -fsSL https://sh.rustup.rs | sh -s -- -y --default-toolchain stable --profile minimal"

# The key's file name is part of each signature, so it stays
# noscat-desktop.rsa: people install the public half as
# /etc/apk/keys/noscat-desktop.rsa.pub.
install -d -o builder -g builder -m 0700 /home/builder/.abuild
if [ -n "${APK_SIGN_PRIVATE_KEY:-}" ]; then
	(umask 077 && printf '%s\n' "$APK_SIGN_PRIVATE_KEY" > "/home/builder/.abuild/$KEYNAME.rsa")
	openssl rsa -in "/home/builder/.abuild/$KEYNAME.rsa" -pubout \
		-out "/home/builder/.abuild/$KEYNAME.rsa.pub" 2>/dev/null
	# The key in the secret must be the one the repo publishes.
	if ! cmp -s "/home/builder/.abuild/$KEYNAME.rsa.pub" /srv/packaging/apk/noscat-desktop.rsa.pub; then
		echo "APK_SIGN_PRIVATE_KEY does not match packaging/apk/noscat-desktop.rsa.pub" >&2
		exit 1
	fi
else
	echo "No APK_SIGN_PRIVATE_KEY: signing with a throwaway key (local testing only)" >&2
	(umask 077 && openssl genrsa -out "/home/builder/.abuild/$KEYNAME.rsa" 4096 2>/dev/null)
	openssl rsa -in "/home/builder/.abuild/$KEYNAME.rsa" -pubout \
		-out "/home/builder/.abuild/$KEYNAME.rsa.pub" 2>/dev/null
fi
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
