#!/bin/sh
# Usage: sh fetch-lib64.sh [out dir, default ./lib64] [cache dir, default ./lib64-debs]
# Downloads the 64-bit NPU runtime for asr-golos and wake-verify: Khadas
# aml-npu (VeriSilicon/Amlogic libraries of the speaker's galcore build,
# not redistributable, so not in this repository) and the glibc it needs
# from Debian bookworm. Every package is checked against its sha256.
# Needs curl, sha256sum, ar and tar with xz. The result goes to
# /data/opt/stationd/lib64 on the speaker (docs/operations.md).
set -eu
out=${1:-lib64}
cache=${2:-lib64-debs}
khadas=https://dl.khadas.com/repos/vim3/pool/main
# The snapshot keeps these exact builds after bookworm moves on.
debian=https://snapshot.debian.org/archive/debian/20261212T000000Z/pool/main
mkdir -p "$cache" "$out"
x=$(mktemp -d)
trap 'rm -rf "$x"' EXIT

while read -r sum url; do
	f=$cache/$(basename "$url" | sed 's/%2B/+/g')
	if [ ! -f "$f" ]; then
		curl -fsSL -o "$f.part" "$url"
		mv "$f.part" "$f"
	fi
	echo "$sum  $f" | sha256sum -c - >/dev/null || { echo "sha256 mismatch: $f" >&2; exit 1; }
	ar p "$f" data.tar.xz | tar -xJ -C "$x"
done <<EOF
923f63ad234f808bb660c46576ef91f7e3f3cdf9370c449fc4f21f846deef25c $khadas/a/aml-npu/aml-npu_6.4.8.7.7.1.1-2_arm64.deb
01f4330719fd4f65580e16ea5a0527f372fca750e8f588d26deaf09f2d3b1cf4 $debian/g/glibc/libc6_2.36-9%2Bdeb12u14_arm64.deb
576926b283613db80168ddf76380a3bd877602778cf0d226caa7bfbfa71eacf3 $debian/g/gcc-12/libgcc-s1_12.2.0-14%2Bdeb12u1_arm64.deb
26e138c677a985775331373828a6c286c551ff397cb735d00e2383cb273d1cb2 $debian/g/gcc-12/libstdc%2B%2B6_12.2.0-14%2Bdeb12u1_arm64.deb
52b8b8a145bbe1956bba82034f77022cbef0c3d0885c9e32d9817a7932fe1913 $debian/z/zlib/zlib1g_1.2.13.dfsg-1_arm64.deb
EOF

for l in ld-linux-aarch64.so.1 libc.so.6 libm.so.6 libdl.so.2 librt.so.1 libpthread.so.0 libgcc_s.so.1 libz.so.1; do
	cp -L "$x/lib/aarch64-linux-gnu/$l" "$out/"
done
cp -L "$x/usr/lib/aarch64-linux-gnu/libstdc++.so.6" "$out/"
for l in GAL OpenVX OpenVXU VSC_Lite ArchModelSw NNArchPerf ovxlib nnsdk; do
	cp "$x/lib/lib$l.so" "$out/"
done
chmod 755 "$out"/*
echo "$out: $(ls "$out" | wc -l) libraries"
