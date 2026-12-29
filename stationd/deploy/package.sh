#!/bin/sh
# Usage: sh package.sh <aarch64 stationd binary> <out dir>
# Writes stationd-<ver>-aarch64.tar.gz, the same files as a yse package (.yap),
# its registry index.json and SHA256SUMS; <ver> comes from Cargo.toml.
set -eu
deploy=$(cd "$(dirname "$0")" && pwd)
bin=$1
mkdir -p "$2"
out=$(cd "$2" && pwd)
ver=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$deploy/../Cargo.toml" | head -n 1)
name=stationd-$ver-aarch64
p=$(mktemp -d)
trap 'rm -rf "$p"' EXIT

mkdir "$p/bin" "$p/regdb"
install -m 755 "$bin" "$p/bin/stationd"
for f in service install.sh stock.sh S70zstationd; do install -m 755 "$deploy/$f" "$p/$f"; done
install -m 644 "$deploy/block.v4" "$p/"
install -m 644 "$deploy"/regdb/* "$p/regdb/"
echo "$ver" >"$p/VERSION"
cd "$p"
find . -type f ! -name SHA256SUMS | sed 's|^\./||' | LC_ALL=C sort | xargs sha256sum >SHA256SUMS
tarc() { tar --sort=name --owner=0 --group=0 --numeric-owner -cf - "$@" | gzip -n -9; }
tarc -- * >"$out/$name.tar.gz"

cat >plugin.toml <<EOT
id = "stationd"
name = "stationd"
version = "$ver"
entry = "install.sh"
description = "Голосовой ассистент без облака Яндекса"
permissions = ["exec"]

[launch]
kind = "binary"
mode = "oneshot"
path = "install.sh"

[compatibility]
models = ["yandexmidi", "yandexmicro"]
features = ["arch.aarch64"]
EOT
# yse wants plugin.toml at the archive root, without a "./" prefix.
tarc -- * >"$out/$name.yap"

cd "$out"
sha=$(sha256sum "$name.yap" | cut -d' ' -f1)
# yse reads this line by line: one key per line.
cat >index.json <<EOT
{
  "format": 3,
  "packages": [
    {
      "id": "stationd",
      "version": "$ver",
      "name": "stationd",
      "description": "Голосовой ассистент без облака Яндекса",
      "sha256": "$sha",
      "models": [
        "yandexmidi",
        "yandexmicro"
      ],
      "features": [
        "arch.aarch64"
      ],
      "target": "any",
      "url": "https://github.com/${GITHUB_REPOSITORY:-janeblower/stationd}/releases/download/v$ver/$name.yap"
    }
  ],
  "latest": {
    "stationd": "$ver"
  }
}
EOT
sha256sum "$name.tar.gz" "$name.yap" >SHA256SUMS
echo "$out/$name.tar.gz"
