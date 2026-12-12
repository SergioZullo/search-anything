#!/bin/bash
# One run of the raw llama.cpp probe (rust/crates/llama/examples/mseries_probe.rs) on a file of texts, under the same
# wrapping as the governed runs. Results: .dev/mseries/probe/<label>.json (one line, with the peak footprint
# `/usr/bin/time -l` saw added) and <label>.vec (the vectors, when VEC=1; PROBE picks another binary).
#   [VEC=1] [PROBE=path] scripts/mseries-probe.sh <label> <prompts.json> [probe options ...]
set -u
cd "$(dirname "$0")/.."
label=${1:?label}; prompts=${2:?prompts.json}; shift 2
PROBE=${PROBE:-$PWD/rust/target/release/examples/mseries_probe}
MODEL="${MSERIES_MODEL:-$HOME/Library/Application Support/DigUp/Models/embeddinggemma-2-Q8_0.gguf}"
OUT=$PWD/.dev/mseries/probe; mkdir -p "$OUT"
vec=(); [ "${VEC:-0}" = 1 ] && vec=(--out "$OUT/$label.vec")
caffeinate -i /usr/bin/time -l -o "$OUT/$label.time" taskpolicy -c utility "$PROBE" run --model "$MODEL" \
  --prompts "$prompts" ${vec[@]+"${vec[@]}"} "$@" > "$OUT/$label.json" 2> "$OUT/$label.err"
rc=$?
peak=$(awk '/peak memory footprint/ {print $1}' "$OUT/$label.time")
python3 -I - "$OUT/$label.json" "$label" "$rc" "$peak" <<'PY'
import json, sys
path, label, rc, peak = sys.argv[1:]
try:
    d = json.loads(open(path).read().strip().splitlines()[-1])
except Exception as e:
    d = {"error": str(e)}
d.update(label=label, exit=int(rc), peak_footprint_time_mb=round(int(peak or 0) / 1e6, 1))
open(path, "w").write(json.dumps(d))
print(json.dumps({k: d.get(k) for k in ("label", "exit", "tokens_per_s_best", "peak_footprint_time_mb", "error")}))
PY
