#!/bin/bash
# One timed, governed indexing run of the Apple-silicon corpus (scripts/mseries-corpus.py) with the timing tool
# (rust/crates/app/examples/mseries.rs). Everything goes under .dev/mseries/results/<label>.*
#
#   [KEEP=1] scripts/mseries-run.sh <label> <quiet|balanced|full> [memory-mb] [mseries index options: --ctx --seqs ...]
#
# Wrapped in caffeinate (an idle sleep in the middle of a run once added 600 s), `/usr/bin/time -l` (peak footprint)
# and `taskpolicy -c utility` (how the app starts its indexer). The GPU load is sampled each second while it runs.
# The corpus must exist: python3 -I scripts/mseries-corpus.py .dev/mseries/corpus
set -u
cd "$(dirname "$0")/.."
label=${1:?label}; share=${2:?quiet|balanced|full}; mem=${3:-400}; shift 3 2>/dev/null || shift $#
EX=$PWD/rust/target/release/examples/mseries
MODELS="${DIGUP_MODELS:-$HOME/Library/Application Support/DigUp/Models}"
C=$PWD/.dev/mseries/corpus
OUT=$PWD/.dev/mseries/results; mkdir -p "$OUT"
IDX=$PWD/.dev/mseries/idx-$label
rm -rf "$IDX"
scripts/mseries-gpu.sh "$OUT/$label.gpu.csv" > /dev/null 2>&1 &
GPU=$!
t0=$(python3 -c 'import time; print(time.time())')
caffeinate -i /usr/bin/time -l -o "$OUT/$label.time" taskpolicy -c utility "$EX" index --index "$IDX" \
  --models "$MODELS" --limits "{\"share\":\"$share\",\"memoryMb\":$mem}" --csv "$OUT/$label.batches.csv" \
  --code-root "$C/code" "$C/docs" "$@" > "$OUT/$label.json" 2> "$OUT/$label.err"
rc=$?
t1=$(python3 -c 'import time; print(time.time())')
kill "$GPU" 2>/dev/null; wait "$GPU" 2>/dev/null
peak=$(awk '/peak memory footprint/ {print $1}' "$OUT/$label.time")
python3 -I - "$OUT/$label.json" "$label" "$rc" "$t0" "$t1" "$peak" <<'PY'
import json, sys
path, label, rc, t0, t1, peak = sys.argv[1:]
try:
    d = json.loads(open(path).read().strip().splitlines()[-1])
except Exception as e:
    d = {"error": str(e)}
outer = float(t1) - float(t0)
d.update(label=label, exit=int(rc), outer_wall_s=round(outer, 2), peak_footprint_time_mb=round(int(peak or 0) / 1e6, 1))
# A run counts only if it ended whole and the two clocks agree (a sleep in the middle makes the outer one longer).
d["agree"] = abs(outer - d.get("engine_wall_s", 0)) < 2.0 + 0.02 * outer
open(path.replace(".json", ".summary.json"), "w").write(json.dumps(d))
print(json.dumps({k: d.get(k) for k in ("label", "exit", "valid", "outer_wall_s", "engine_wall_s", "agree", "meaning_wall_s", "busy_process_s", "peak_footprint_time_mb", "tokens_per_busy_s")}))
PY
[ "${KEEP:-0}" = 1 ] || rm -rf "$IDX"   # KEEP=1 keeps the index, to compare vectors
