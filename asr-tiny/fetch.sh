#!/bin/sh
# Usage: sh fetch.sh [<model dir>]
# Downloads the tinyasr sources asr-tiny builds with, without the
# gigabytes of models in its repository; crates.io lags behind them.
# With an argument also the Russian model and Silero VAD, into that folder.
set -eu
rev=39021c5372df3d311c9968583c60331e03ab097b
cd "$(dirname "$0")"
[ $# -eq 0 ] || { mkdir -p "$1" && out=$(cd "$1" && pwd); }
if [ "$(cat tinyasr/.rev 2>/dev/null)" != $rev ]; then
	rm -rf tinyasr
	git init -q tinyasr
	git -C tinyasr remote add origin https://github.com/dkaraush/tinyasr
	git -C tinyasr fetch -q --depth 1 --filter=blob:none origin $rev
	git -C tinyasr sparse-checkout set --no-cone src/ include/ Cargo.toml README.md LICENSE
	git -C tinyasr checkout -q FETCH_HEAD
	echo $rev >tinyasr/.rev
fi
[ $# -gt 0 ] || exit 0
curl -fsSL "https://raw.githubusercontent.com/dkaraush/tinyasr/$rev/models/en-ru-uk.tzf.gz" | gunzip >"$out/ru.tzf"
curl -fsSL -o "$out/silero_vad.onnx" \
	https://raw.githubusercontent.com/snakers4/silero-vad/v5.1.2/src/silero_vad/data/silero_vad.onnx
cd "$out"
sha256sum -c - <<EOF
78ab8bfdf294829dcc804ec9403283bb9ce4e69483ea59812c49ea5934b7ee69  ru.tzf
2623a2953f6ff3d2c1e61740c6cdb7168133479b267dfef114a4a3cc5bdd788f  silero_vad.onnx
EOF
