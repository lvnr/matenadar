#!/bin/sh
# Builds Matenadar for WebAssembly into dist/ and stages packages/wasm/dist/
# for publishing @matenadar/wasm: matenadar.wasm, the engine wrappers, worker,
# client, types, and REVISION (the commit built). With --test, also runs it in
# Node: the API test, zero-arg load test, the client and its worker, and a
# sample through PDF and EPUB.
#
#   scripts/wasm.sh [--test] [--embedded-fonts]
set -eu
cd "$(dirname "$0")/.."

test=0
features=""
for arg in "$@"; do
  case "$arg" in
    --test) test=1 ;;
    --embedded-fonts) features="--features embedded-fonts" ;;
    *) echo "unknown option: $arg" >&2; exit 2 ;;
  esac
done

CARGO_INCREMENTAL=0 RUSTFLAGS="-C target-feature=+simd128 --remap-path-prefix=${HOME}=/ --remap-path-prefix=$(pwd)=/matenadar ${RUSTFLAGS:-}" cargo build --profile wasm --target wasm32-unknown-unknown -p matenadar-wasm $features
mkdir -p dist packages/wasm/dist
built=target/wasm32-unknown-unknown/wasm/matenadar_wasm.wasm
if command -v wasm-opt >/dev/null; then
  # Functions called from one place go into it only when they are small: engines compile
  # a function when it is first called, so its rare parts are better left outside.
  wasm-opt -Oz --one-caller-inline-max-function-size=100 --enable-simd --enable-bulk-memory --enable-nontrapping-float-to-int --enable-sign-ext --enable-mutable-globals --strip-debug --strip-producers "$built" -o dist/matenadar.wasm
else
  cp "$built" dist/matenadar.wasm
fi
cp crates/matenadar-wasm/js/core.js \
  crates/matenadar-wasm/js/io-browser.js \
  crates/matenadar-wasm/js/io-node.js \
  crates/matenadar-wasm/js/matenadar.js \
  crates/matenadar-wasm/js/matenadar.browser.js \
  crates/matenadar-wasm/js/client.js \
  crates/matenadar-wasm/js/matenadar.d.ts \
  crates/matenadar-wasm/js/client.d.ts \
  dist/
# The worker and all it imports go into one file, so that a page has to ask for
# one script before the engine, not for three in a row.
(
  cd crates/matenadar-wasm/js
  echo "// worker.js with what it imports: core.js, io-browser.js and matenadar.browser.js."
  sed 's/^export //' core.js io-browser.js
  echo "const io = { $(sed -n 's/^export .*function \([a-zA-Z]*\).*/\1/p' io-browser.js | paste -sd , - | sed 's/,/, /g') };"
  sed -e '/^import /d' -e 's/^export //' matenadar.browser.js worker.js
) > dist/worker.js
git rev-parse HEAD > dist/REVISION
if [ -n "$(git status --porcelain -- crates Cargo.toml Cargo.lock)" ]; then echo "+uncommitted" >> dist/REVISION; fi

rm -rf packages/wasm/dist/*
cp dist/* packages/wasm/dist/
cp LICENSE packages/wasm/LICENSE
ls -l dist/matenadar.wasm

if [ "$test" = 1 ]; then
  fonts=$(ls "${CARGO_HOME:-$HOME/.cargo}"/registry/src/*/typst-assets-*/files/fonts/LibertinusSerif-*.otf 2>/dev/null)
  if [ -z "${MATENADAR_BIN:-}" ] && [ -x target/debug/matenadar ]; then MATENADAR_BIN=target/debug/matenadar; export MATENADAR_BIN; fi
  # shellcheck disable=SC2086
  node crates/matenadar-wasm/tests/node.mjs dist/matenadar.wasm $fonts
  # Verify zero-arg Matenadar.load() from staged npm package.
  node -e 'import("./packages/wasm/dist/matenadar.js").then(async ({ Matenadar }) => { const mt = await Matenadar.load(); if (!Array.isArray(mt.fonts())) throw new Error("fonts() failed"); console.log("zero-arg @matenadar/wasm load ok"); })'
  # The client and its worker, over HTTP.
  # shellcheck disable=SC2086
  node crates/matenadar-wasm/tests/worker.mjs dist $fonts
  # A sample from its folder through layout, PDF and both EPUBs, with times and peak memory.
  node crates/matenadar-wasm/tests/smoke.mjs dist/matenadar.wasm samples/nonfiction-figures --fonts "$(dirname "$(echo "$fonts" | head -1)")"
fi
