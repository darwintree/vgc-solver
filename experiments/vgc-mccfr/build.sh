#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
dir=.pruning-cache/vgc-mccfr
src=native/vgc-core/src
# The sampler is crate-private. Compile an isolated copy without exporting it
# from the engine or changing the rule hash of an existing proof store.
mkdir -p "$dir/src"
cp "$src/abi.rs" "$src/context.rs" "$src/state.rs" "$dir/src/"
cp -R "$src/engine" "$src/state" "$dir/src/"
cp experiments/vgc-mccfr/train.rs "$dir/src/main.rs"
sed 's/name = "vgc_core"/name = "vgc-mccfr"/' native/vgc-core/Cargo.lock > "$dir/Cargo.lock"
cat > "$dir/Cargo.toml" <<'TOML'
[package]
name = "vgc-mccfr"
version = "0.1.0"
edition = "2021"
publish = false
[dependencies]
rustc-hash = "2.1"
smallvec = "1.15"
[profile.release]
codegen-units = 1
TOML
cargo build --manifest-path "$dir/Cargo.toml" --release --offline --locked -j1
