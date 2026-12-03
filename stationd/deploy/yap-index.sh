#!/bin/sh
# Usage: sh yap-index.sh <lines "version sha256 url" on stdin >index.json
# Writes a yse/yapkg format 3 registry index. yse parses it line by line and
# installs the first entry for an id, so keep one key per line, newest first.
set -eu
sorted=$(sort -u -k1,1 | sort -t. -k1,1nr -k2,2nr -k3,3nr)
[ -n "$sorted" ] || { echo "yap-index.sh: no entries" >&2; exit 1; }
latest=${sorted%%[ 	]*}
printf '{\n  "format": 3,\n  "packages": [\n'
sep=
echo "$sorted" | while read -r ver sha url; do
	printf '%s    {\n' "$sep"
	printf '      "id": "stationd",\n      "version": "%s",\n      "name": "stationd",\n' "$ver"
	printf '      "description": "Голосовой ассистент без облака Яндекса",\n'
	printf '      "sha256": "%s",\n' "$sha"
	printf '      "models": [\n        "yandexmidi"\n      ],\n'
	printf '      "features": [\n        "arch.aarch64"\n      ],\n'
	printf '      "target": "any",\n      "url": "%s"\n    }' "$url"
	sep=",
"
done
printf '\n  ],\n  "latest": {\n    "stationd": "%s"\n  }\n}\n' "$latest"
