#!/usr/bin/env bash
# Prepare immich's dev container for its CI workloads. The image has node,
# libvips and the native build deps; mise would provide the rest.
set -euo pipefail

export PATH=/root/.cargo/bin:$PATH
apt-get update -qq
apt-get install -y -qq time curl binaryen
git config --global --add safe.directory "*"

if ! command -v pnpm > /dev/null; then
	npm install -g pnpm@12.29.0
fi

if ! command -v extism-js > /dev/null; then
	curl -fsSL -o /tmp/extism-js.gz \
		https://github.com/extism/js-pdk/releases/download/v1.7.0/extism-js-x86_64-linux-v1.7.0.gz
	curl -fsSL -o /tmp/extism-js.sha256 \
		https://github.com/extism/js-pdk/releases/download/v1.7.0/extism-js-x86_64-linux-v1.7.0.gz.sha256
	echo "$(cat /tmp/extism-js.sha256)  /tmp/extism-js.gz" | sha256sum -c -
	gunzip -f /tmp/extism-js.gz
	install -m 0755 /tmp/extism-js /usr/local/bin/extism-js
fi

command -v pnpm extism-js wasm-merge
