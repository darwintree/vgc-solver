#!/bin/sh
# Build an optional profile-guided vgc-sided without replacing the normal
# release. Training modes affect subsequent inputs only. No search results
# from these runs are used by the final binary.
set -eu

profile_usage() {
  echo "usage: sh scripts/vgc-sided-bench/profile.sh NEW_OUT [--direct|--general|--both] PREPARED_DIR..." >&2
  exit 2
}

[ "$#" -ge 2 ] || profile_usage
out=$1
shift
need_input=0
for input in "$@"; do
  case "$input" in
    --direct|--general|--both)
      [ "$need_input" -eq 0 ] || profile_usage
      need_input=1
      continue
      ;;
    -*) profile_usage ;;
  esac
  if [ ! -f "$input/ctx.bin" ] || [ ! -f "$input/state.bin" ]; then
    echo "missing ABI input in $input" >&2
    exit 2
  fi
  need_input=0
done
[ "$need_input" -eq 0 ] || profile_usage
mkdir "$out"
out=$(cd "$out" && pwd)
mkdir "$out/raw"
export CARGO_TARGET_DIR="$out/target"
export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-4}"
profdata=${LLVM_PROFDATA:-llvm-profdata}
instrument="-Cprofile-generate=$out/raw"
if [ "$(uname -s)" = Darwin ]; then
  # Instrumentation keeps the otherwise dead Node-API exports in the binary.
  # Only the training build needs the addon's lazy symbol resolution.
  # Cargo separates encoded arguments by ASCII unit separator.
  instrument=$(printf '%s\037%s' '-Clink-arg=-Wl,-undefined,dynamic_lookup' "$instrument")
  if [ -z "${LLVM_PROFDATA:-}" ]; then
    profdata=$(xcrun -f llvm-profdata)
  fi
fi
"$profdata" --version
rustc -Vv
manifest=native/vgc-core/Cargo.toml
build_sided_profile() {
  CARGO_ENCODED_RUSTFLAGS=$1 cargo build --offline --release --manifest-path "$manifest" --bin vgc-sided
}

build_sided_profile "$instrument"
bin="$CARGO_TARGET_DIR/release/vgc-sided"
mode=--direct
for input in "$@"; do
  case "$input" in
    --direct|--general|--both) mode=$input; continue ;;
  esac
  printf '%s\n' "$input" >>"$out/inputs.txt"
  printf '%s\t%s\n' "${mode#--}" "$input" >>"$out/training.tsv"
  if [ "$mode" != --general ]; then
    "$bin" "$input/ctx.bin" "$input/state.bin" both 12 800 --direct 512 0 --parallel >/dev/null
  fi
  if [ "$mode" != --direct ]; then
    "$bin" "$input/ctx.bin" "$input/state.bin" both 12 800 >/dev/null
  fi
done
"$profdata" merge -o "$out/training.profdata" "$out/raw"
build_sided_profile "-Cprofile-use=$out/training.profdata"
printf '%s\n' "$bin"
