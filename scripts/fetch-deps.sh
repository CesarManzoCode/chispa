#!/usr/bin/env bash
# Downloads the external dependencies of the acceptance scripts to
# .cache/deps/ and checks each download against the sha256 pinned in
# vault/RESEARCH.md. Idempotent: a dependency already in place is left as
# it is. Each dependency has its own function; add new ones next to it and
# call them at the bottom.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
deps="$root/.cache/deps"
mkdir -p "$deps"

# fetch <url> <sha256> <file>: leaves the download in $deps/<file>, unless a
# file with that hash is there already. A download with another hash is
# deleted and the script fails.
fetch() {
	local url=$1 sha=$2 out="$deps/$3"
	if [ -f "$out" ] && echo "$sha  $out" | sha256sum --check --status; then
		return
	fi
	curl -fL --retry 3 -o "$out.part" "$url"
	if ! echo "$sha  $out.part" | sha256sum --check --status; then
		rm -f "$out.part"
		echo "fetch-deps: sha256 mismatch for $url" >&2
		exit 1
	fi
	mv "$out.part" "$out"
}

# OpenTelemetry Collector Contrib v0.166.0 -> .cache/deps/otelcol-contrib
otelcol_contrib() {
	if [ -x "$deps/otelcol-contrib" ]; then
		return
	fi
	local version=0.166.0
	local tarball="otelcol-contrib_${version}_linux_amd64.tar.gz"
	fetch "https://github.com/open-telemetry/opentelemetry-collector-releases/releases/download/v${version}/${tarball}" \
		928cb39c115d428c53211818b7e33cd8b26810b8896dc74e0bd13b8d1457c391 "$tarball"
	local unpacked
	unpacked="$(mktemp -d "$deps/otelcol-contrib.XXXXXX")"
	tar -xzf "$deps/$tarball" -C "$unpacked"
	local binary
	binary="$(find "$unpacked" -type f -name otelcol-contrib | head -n 1)"
	if [ -z "$binary" ]; then
		rm -rf "$unpacked"
		echo "fetch-deps: no otelcol-contrib inside $tarball" >&2
		exit 1
	fi
	chmod +x "$binary"
	mv "$binary" "$deps/otelcol-contrib"
	rm -rf "$unpacked"
}

# SmolLM2-135M-Instruct Q8_0 (vault/RESEARCH.md section 7)
# -> .cache/deps/SmolLM2-135M-Instruct-Q8_0.gguf
smollm2() {
	local revision=09816acd5d99df7be770d85ea30822623dab342c
	local file=SmolLM2-135M-Instruct-Q8_0.gguf
	fetch "https://huggingface.co/bartowski/SmolLM2-135M-Instruct-GGUF/resolve/${revision}/${file}" \
		5a1395716f7913741cc51d98581b9b1228d80987a9f7d3664106742eb06bba83 "$file"
}

otelcol_contrib
smollm2
