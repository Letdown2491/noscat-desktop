#!/bin/sh
# Signs the apk build-apk.sh made with the release key. Run it in a fresh
# Alpine container, never the one that built the package: the build ran
# every dependency's build script, and none of that may see the key. Only
# Alpine's own tools run here, and the apk is read as data.
#
#   podman run --rm -v "$PWD/packaging:/srv:ro,Z" -v "$PWD/packaging/apk/out:/out:Z" \
#     -e APK_SIGN_PRIVATE_KEY docker.io/library/alpine:3.22 sh /srv/sign-apk.sh
#
# APK_SIGN_PRIVATE_KEY is the private half of packaging/apk/
# noscat-desktop.rsa.pub (a repository secret in CI). Every release is
# signed with it, so people trust the public key once.
#
# An apk is three gzip streams: the signature, the control files (whose
# .PKGINFO holds the hash of the data) and the data. The throwaway
# signature is dropped, the control stream signed with abuild-sign, as
# abuild itself does, and the result checked with apk verify.
set -eu

KEYNAME=noscat-desktop
KEY=/root/.abuild/$KEYNAME.rsa
: "${APK_SIGN_PRIVATE_KEY:?APK_SIGN_PRIVATE_KEY is not set}"

apk add -q abuild openssl python3

install -d -m 0700 /root/.abuild
(umask 077 && printf '%s\n' "$APK_SIGN_PRIVATE_KEY" > "$KEY")
unset APK_SIGN_PRIVATE_KEY
openssl rsa -in "$KEY" -pubout -out "$KEY.pub" 2>/dev/null
# The key in the secret must be the one the repo publishes.
if ! cmp -s "$KEY.pub" /srv/apk/noscat-desktop.rsa.pub; then
	echo "APK_SIGN_PRIVATE_KEY does not match packaging/apk/noscat-desktop.rsa.pub" >&2
	exit 1
fi
cp "$KEY.pub" /etc/apk/keys/

TMP=$(mktemp -d)
found=0
for f in /out/*.apk; do
	[ -e "$f" ] || continue
	found=1
	python3 -I - "$f" "$TMP" <<'PY'
import sys, zlib
data = open(sys.argv[1], "rb").read()
streams, rest = [], data
while rest:
    d = zlib.decompressobj(31)
    d.decompress(rest)
    if not d.eof:
        sys.exit("an apk ends inside a gzip stream")
    streams.append(rest[: len(rest) - len(d.unused_data)])
    rest = d.unused_data
if len(streams) != 3:
    sys.exit(f"expected signature, control and data streams, found {len(streams)}")
open(sys.argv[2] + "/control.tar.gz", "wb").write(streams[1])
open(sys.argv[2] + "/data.tar.gz", "wb").write(streams[2])
PY
	abuild-sign -q -k "$KEY" -p "$KEYNAME.rsa.pub" "$TMP/control.tar.gz"
	cat "$TMP/control.tar.gz" "$TMP/data.tar.gz" > "$f"
	apk verify "$f"
done
rm -rf "$TMP"
[ "$found" = 1 ] || { echo "no apk in /out" >&2; exit 1; }
ls -la /out
