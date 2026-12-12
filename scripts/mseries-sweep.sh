#!/bin/bash
# The sweeps of the report, on the texts one governed run gave the encoder (mseries index --dump-prompts), through the raw
# probe: `batch` (batch size and texts per batch), `flags` (flash attention, micro-batch, KV type, weights, threads).
# Three rounds, interleaved. Everything lands in .dev/mseries/probe.
#   scripts/mseries-sweep.sh batch|flags <prompts.json> [rounds]
set -u
cd "$(dirname "$0")/.."
which=${1:?batch|flags}; prompts=${2:?prompts.json}; rounds=${3:-3}
OUT=$PWD/.dev/mseries; mkdir -p "$OUT/probe"
# Every `step`th text, in order: a subset is still a mix of short and long.
step=2; [ "$which" = flags ] && step=4
sub="$OUT/probe/prompts-$which.json"
python3 -I - "$prompts" "$sub" "$step" <<'PY'
import json, sys
a = json.load(open(sys.argv[1]))
json.dump(a[::int(sys.argv[3])], open(sys.argv[2], "w"))
PY
if [ "$which" = batch ]; then
  CONFIGS=(
    "cap512|--cap 512 --ctx 2048 --seqs 16"
    "cap1024|--cap 1024 --ctx 2048 --seqs 16"
    "cap2048|--cap 2048 --ctx 2048 --seqs 16"
    "cap4096|--cap 4096 --ctx 4096 --seqs 16"
    "cap4096s32|--cap 4096 --ctx 4096 --seqs 32"
    "cap8192s32|--cap 8192 --ctx 8192 --seqs 32"
    "cap8192s64|--cap 8192 --ctx 8192 --seqs 64"
    "seqs4|--cap 2048 --ctx 2048 --seqs 4"
    "seqs8|--cap 2048 --ctx 2048 --seqs 8"
    "seqs32|--cap 2048 --ctx 2048 --seqs 32"
    "ctx4096|--cap 2048 --ctx 4096 --seqs 16"
  )
else
  CONFIGS=(
    "default|"
    "fa_on|--flash on"
    "fa_off|--flash off"
    "kv_q8|--kv q8_0"
    "kv_f32|--kv f32"
    "load_none|--load none"
    "load_mlock|--load mlock"
    "load_direct|--load direct"
    "ub512|--ubatch 512"
    "ub1024|--ubatch 1024"
    "thr1|--threads 1"
    "thr4|--threads 4"
    "thr8|--threads 8"
    "no_op_offload|--no-op-offload"
    "no_offload_kqv|--no-offload-kqv"
  )
fi
for r in $(seq 1 "$rounds"); do
  for c in "${CONFIGS[@]}"; do
    name=${c%%|*}; flags=${c#*|}
    # shellcheck disable=SC2086
    VEC=1 scripts/mseries-probe.sh "$which-$name-r$r" "$sub" $flags
  done
done
