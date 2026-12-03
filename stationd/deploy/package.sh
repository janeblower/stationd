#!/bin/sh
# Usage: sh package.sh <aarch64 stationd binary> <out dir>
# Writes stationd-<ver>-aarch64.yap (yse package), stationd-<ver>-aarch64.tar.gz
# and SHA256SUMS; <ver> comes from Cargo.toml.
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
cp "$d/install.sh" "$d/S71netblock" "$d/S96stationd" "$d/yandex-nets" "$d/README.md" "$p/deploy/"
chmod 755 "$p/bin/stationd" "$p/bin/stationd-setup" "$p/deploy/install.sh" "$p/deploy/S71netblock" "$p/deploy/S96stationd"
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
(cd "$out" && sha256sum "$name.yap" "$name.tar.gz" >SHA256SUMS)
echo "$out/$name.yap"
