#!/usr/bin/env bash
# Builds the Linux dedicated server's engine with profile-guided optimisation, over BIN/sunrise-client:
#   tools/ci/pgo_server.sh BIN    the folder of this commit's release sunrise-prepare and sunrise-server
# An instrumented engine plays the walk and explore passes of tools/server_bench.py, and the release build reads the
# profile that wrote. Needs the llvm-tools component. Mojang's files stay in .local/ and a temporary folder.
set -euo pipefail

bin=$1
# Named even on the same machine: Cargo then keeps the profile flags off build scripts and proc macros.
target=x86_64-unknown-linux-gnu
profdata="$(rustc --print sysroot)/lib/rustlib/$target/bin/llvm-profdata"
version=$(python3 -c 'import json; print(json.load(open("research-lock.json"))["minecraft"]["version"])')
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

engine() {
  CARGO_ENCODED_RUSTFLAGS="$1" cargo build --release --locked --timings --target "$target" \
    -p sunrise-game --no-default-features --features sunrise-extras --bin sunrise-client
}

# The layout sunrise-server looks for its engine and game files in.
mkdir "$work/bin" "$work/raw"
engine "-Cprofile-generate=$work/raw"
cp "target/$target/release/sunrise-client" "$work/bin/"
cargo build --release --locked ${TARGET:+--target "$TARGET"} -p sunrise-bots --bin sunrise-bots
cp "$bin/sunrise-prepare" "$bin/sunrise-server" "$bin/sunrise-bots" "$work/bin/"
"$work/bin/sunrise-prepare" --server --root "$PWD" --output "$work/game-files/sunrise-client/$version-server"

SUNRISE_BENCH_BIN="$work/bin" SUNRISE_HOME="$work/home" python3 tools/server_bench.py --servers sunrise --no-profile \
  --seed 90210 --bots 10 --explore-speed 5.6 --warmup 30 --seconds 150 --out "$work/training.json"
# The benchmark reports a failed pass and carries on; a profile of half the work must not ship.
python3 - "$work/training.json" <<'PY'
import json, sys
for run in json.load(open(sys.argv[1]))['runs']:
    if 'error' in run or run['bots_joined'] != run['bots']:
        sys.exit(f'::error::The {run["behaviour"]} training pass failed: {run}')
PY

"$profdata" merge -o "$work/server.profdata" "$work/raw"
engine "-Cprofile-use=$work/server.profdata"
# A cross-compiling leg's BIN is that folder already.
[[ "target/$target/release" -ef "$bin" ]] || cp "target/$target/release/sunrise-client" "$bin/"
