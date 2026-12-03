#!/bin/sh
# Installs or upgrades stationd on the speaker from a release tar.gz.
# Usage: sh install-stationd.sh [--version X.Y.Z] [--archive FILE [--sha256 HEX]]
# Without --archive it downloads the latest (or given) release. With --archive
# the checksum comes from --sha256 or a SHA256SUMS file next to FILE.
# config.json and keys/ are never touched.
set -eu
repo=${STATIOND_REPO:-janeblower/stationd}
ver=
archive=
sha=

die() { echo "install-stationd: $*" >&2; exit 1; }

while [ $# -gt 0 ]; do
	case $1 in
	--version) ver=${2#v}; shift 2 ;;
	--archive) archive=$2; shift 2 ;;
	--sha256) sha=$2; shift 2 ;;
	*) die "usage: $0 [--version X.Y.Z] [--archive FILE [--sha256 HEX]]" ;;
	esac
done

# Busybox wget on the speaker has no TLS; Entware's curl or wget does.
fetch() {
	if [ -x /opt/bin/curl ]; then
		LD_LIBRARY_PATH=/opt/lib /opt/bin/curl -fsSL --retry 2 -o "$2" "$1"
	elif command -v curl >/dev/null; then
		curl -fsSL --retry 2 -o "$2" "$1"
	elif [ -x /opt/bin/wget ]; then
		LD_LIBRARY_PATH=/opt/lib /opt/bin/wget -q -O "$2" "$1"
	else
		wget -q -O "$2" "$1"
	fi || die "cannot download $1; install curl (yse install curl) or copy the archive and use --archive"
}

sum_for() { awk -v n="$1" '{ f = $2; sub(/^\*/, "", f) } f == n { print $1 }' "$2"; }

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

if [ -z "$archive" ]; then
	if [ -n "$ver" ]; then
		base=https://github.com/$repo/releases/download/v$ver
	else
		base=https://github.com/$repo/releases/latest/download
	fi
	fetch "$base/SHA256SUMS" "$tmp/SHA256SUMS"
	name=$(awk '{ f = $2; sub(/^\*/, "", f) } f ~ /\.tar\.gz$/ { print f; exit }' "$tmp/SHA256SUMS")
	[ -n "$name" ] || die "no tar.gz in $base/SHA256SUMS"
	fetch "$base/$name" "$tmp/$name"
	archive=$tmp/$name
	sha=$(sum_for "$name" "$tmp/SHA256SUMS")
elif [ -z "$sha" ]; then
	sums=$(dirname "$archive")/SHA256SUMS
	[ -f "$sums" ] || die "no --sha256 and no $sums"
	sha=$(sum_for "$(basename "$archive")" "$sums")
fi
[ -n "$sha" ] || die "no checksum for $archive"
[ "$(sha256sum "$archive" | cut -d' ' -f1)" = "$sha" ] || die "sha256 mismatch for $archive"

mkdir "$tmp/x"
gunzip -c "$archive" | tar -xf - -C "$tmp/x"
set -- "$tmp"/x/stationd-*/bin/stationd-setup
[ -f "$1" ] || die "$archive is not a stationd release archive"
sh "$1"
