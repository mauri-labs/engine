#!/usr/bin/env bash
set -euo pipefail
umask 077
root=$(cd "$(dirname "$0")/../.." && pwd)
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
cd "$stage"
mkdir -p engine/{tools,web} games/portable data
sed 's/, "examples\/rust2d"//' "$root/Cargo.toml" >engine/Cargo.toml
for crate in animation interaction time streaming persistence; do
  dir=crates/$crate
  mkdir -p engine/$dir
  cp -R "$root/$dir"/{Cargo.toml,src} engine/$dir/
done
cp "$root/tools/content-pack.mjs" engine/tools/
cp "$root/web/package-catalog.mjs" engine/web/
cp -R "$root/examples/portable"/{Cargo.lock,src} games/portable/
sed 's|../../crates/|../../engine/crates/|g' "$root/examples/portable/Cargo.toml" >games/portable/Cargo.toml
unset DISPLAY WAYLAND_DISPLAY MAURI_ENGINE_DIR
export CARGO_NET_OFFLINE=true CARGO_TARGET_DIR="$PWD/target"
features=()
play() {
  cargo run --quiet --offline --locked --manifest-path games/portable/Cargo.toml ${features[@]+"${features[@]}"} -- "$@"
}
build() {
  cargo test --offline --locked --manifest-path games/portable/Cargo.toml "$@"
  cargo build --offline --locked --manifest-path games/portable/Cargo.toml "$@"
}
node --input-type=module <<'JS'
import {generateKeyPairSync} from 'node:crypto'
import {writeFileSync} from 'node:fs'
const {privateKey,publicKey}=generateKeyPairSync('ed25519')
writeFileSync('key.pem',privateKey.export({type:'pkcs8',format:'pem'}))
writeFileSync('public.pem',publicKey.export({type:'spki',format:'pem'}))
JS
pack() { node engine/tools/content-pack.mjs "$@"; }
build
for version in 1 2; do
  echo "$version.0" >data/speed.txt
  cat >recipe.json <<JSON
{"format":1,"id":"harbor","version":"$version","requires":[],"packages":[
{"id":"dock","kind":"rules","quality":"base","access":"public","depends":[],"files":["speed.txt"]}]}
JSON
  pack create --key key.pem --root data --recipe recipe.json --out "v$version"
  pack verify --key public.pem --package "v$version"
  play --scene v"$version"/blocks/* | tee "$version.json"
done
pack diff v1 v2 --key public.pem
if cmp -s 1.json 2.json; then echo "scene update had no effect" >&2; exit 1; fi
features=(--features checkpoint,presentation)
build "${features[@]}"
play --scene v2/blocks/* >replay.json
cmp 2.json replay.json
echo 9 >v2/blocks/*
if pack verify --key public.pem --package v2; then exit 1; fi
if play --scene v2/blocks/*; then exit 1; fi
