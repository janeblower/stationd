#!/bin/sh
# Usage: sh fetch-hostapd.sh [out dir, default ./hostapd] [cache dir, default ./hostapd-debs]
# Downloads hostapd and the libraries it needs from Debian bookworm, for
# the Wi-Fi setup network: the speaker's wpa_supplicant is built without
# AP mode. It runs on the glibc of fetch-lib64.sh. Every package is checked
# against its sha256. Needs curl, sha256sum, ar and tar with xz. The result
# goes to /data/opt/stationd/hostapd on the speaker (docs/operations.md).
set -eu
out=${1:-hostapd}
cache=${2:-hostapd-debs}
# The snapshot keeps these exact builds after bookworm moves on.
debian=https://snapshot.debian.org/archive/debian/20261212T000000Z/pool/main
mkdir -p "$cache" "$out"
x=$(mktemp -d)
trap 'rm -rf "$x"' EXIT

while read -r sum url; do
	f=$cache/$(basename "$url" | sed 's/%2B/+/g; s/%7E/~/g')
	if [ ! -f "$f" ]; then
		curl -fsSL -o "$f.part" "$url"
		mv "$f.part" "$f"
	fi
	echo "$sum  $f" | sha256sum -c - >/dev/null || { echo "sha256 mismatch: $f" >&2; exit 1; }
	ar p "$f" data.tar.xz | tar -xJ -C "$x"
done <<LIST
876643852816092cfc9a4190cc83f54e2a7cba72bc18728c53c159941dd20c13 $debian/w/wpa/hostapd_2.10-12%2Bdeb12u3_arm64.deb
72b85c8d07ddfd135a9a372f156500961f95ce109474e95a76e4de2a96f94401 $debian/libn/libnl3/libnl-3-200_3.7.0-0.2%2Bb1_arm64.deb
5e8a3d1881f003badc7ba25cfe022798f3c3498493056a404ea17423b7b7432d $debian/libn/libnl3/libnl-genl-3-200_3.7.0-0.2%2Bb1_arm64.deb
1131eb75cce6f3942e67e0461f88ed507d43442ec1307c10ab75bcf3e2f7dcab $debian/libn/libnl3/libnl-route-3-200_3.7.0-0.2%2Bb1_arm64.deb
a256e03cc3abd7243ac5c6ee91a9deb56478221ef0d3c2b0748551e13140c0bf $debian/o/openssl/libssl3_3.0.20-1%7Edeb12u2_arm64.deb
LIST

cp "$x/usr/sbin/hostapd" "$out/"
# Debian puts some of these under /lib and some under /usr/lib.
for l in libnl-3.so.200 libnl-genl-3.so.200 libnl-route-3.so.200 libssl.so.3 libcrypto.so.3; do
	for d in lib usr/lib; do
		[ -e "$x/$d/aarch64-linux-gnu/$l" ] && cp -L "$x/$d/aarch64-linux-gnu/$l" "$out/"
	done
	[ -e "$out/$l" ] || { echo "missing $l" >&2; exit 1; }
done
chmod 755 "$out"/*
echo "$out: $(ls "$out" | wc -l) files"
