#!/bin/bash
# The governed runs of the report: Quiet, Balanced and Full, three rounds, interleaved (a round runs each once, so a
# change in the Mac's mood over the hour touches every setting alike). About 30 minutes. Results: .dev/mseries/results.
#   scripts/mseries-matrix.sh [rounds]
cd "$(dirname "$0")/.."
for r in $(seq 1 "${1:-3}"); do
  for s in quiet balanced full; do
    KEEP=$([ "$s" = full ] && echo 1 || echo 0) scripts/mseries-run.sh "g-$s-$r" "$s" 400
  done
done
