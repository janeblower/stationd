#!/bin/sh
# Usage: sh package.sh <aarch64 stationd binary> <out dir>
# Writes the release assets: stationd-<ver>-aarch64.yap (yse package),
# stationd-<ver>-aarch64.tar.gz, the bare binary with its .sha256,
# install-stationd.sh and SHA256SUMS; <ver> comes from Cargo.toml.
set -eu
d=$(cd "$(dirname "$0")" && pwd)
bin=$1
out=$2
ver=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$d/../Cargo.toml" | head -n 1)
name=stationd-$ver-aarch64
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
p=$stage/$name
mkdir -p "$p/bin" "$p/deploy" "$out"
cp "$bin" "$p/bin/stationd"
cp "$d/stationd-setup" "$p/bin/"
cp "$d/install.sh" "$d/S71netblock" "$d/S95nomaind" "$d/S96stationd" "$d/S98watchdog" "$d/yandex-nets" "$d/README.md" "$p/deploy/"
cp -r "$d/regdb" "$p/deploy/"
chmod 755 "$p/bin/stationd" "$p/bin/stationd-setup" "$p/deploy/install.sh" "$p/deploy/S71netblock" "$p/deploy/S95nomaind" "$p/deploy/S96stationd" "$p/deploy/S98watchdog"
cat >"$p/plugin.toml" <<EOF
id = "stationd"
name = "stationd"
version = "$ver"
entry = "bin/stationd-setup"
description = "Голосовой ассистент без облака Яндекса"
permissions = ["exec"]

[launch]
kind = "binary"
mode = "oneshot"
path = "bin/stationd-setup"

[compatibility]
models = ["yandexmidi"]
features = ["arch.aarch64"]
EOF
tarc() { tar --sort=name --owner=0 --group=0 --numeric-owner -cf - "$@" | gzip -n -9; }
# yse wants plugin.toml at the archive root, without a "./" prefix.
(cd "$p" && tarc plugin.toml bin deploy) >"$out/$name.yap"
rm "$p/plugin.toml"
cp "$d/../../README.md" "$p/"
(cd "$stage" && tarc "$name") >"$out/$name.tar.gz"
cp "$bin" "$out/$name-linux-musl"
cp "$d/install-stationd.sh" "$out/"
cd "$out"
sha256sum "$name-linux-musl" >"$name-linux-musl.sha256"
sha256sum "$name.yap" "$name.tar.gz" "$name-linux-musl" install-stationd.sh >SHA256SUMS
cd - >/dev/null
echo "$out/$name.yap"
