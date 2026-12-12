#!/bin/bash
# Samples the graphics chip's load once a second, without sudo, until it is killed or the optional second argument is
# reached: seconds since the start, Device / Renderer / Tiler Utilization % from `ioreg -r -c IOAccelerator`.
#   scripts/mseries-gpu.sh out.csv [seconds]
# Other programs' work counts too: sample a still Mac first to know the floor.
out=${1:?out.csv}; limit=${2:-86400}
echo "t_s,device_pct,renderer_pct,tiler_pct" > "$out"
start=$(date +%s)
while :; do
  now=$(date +%s); t=$((now - start)); [ "$t" -ge "$limit" ] && break
  line=$(ioreg -r -c IOAccelerator -w0 | grep -o '"PerformanceStatistics" = {[^}]*}' | head -1)
  d=$(echo "$line" | sed -n 's/.*"Device Utilization %"=\([0-9]*\).*/\1/p')
  r=$(echo "$line" | sed -n 's/.*"Renderer Utilization %"=\([0-9]*\).*/\1/p')
  ti=$(echo "$line" | sed -n 's/.*"Tiler Utilization %"=\([0-9]*\).*/\1/p')
  echo "$t,${d:-},${r:-},${ti:-}" >> "$out"
  sleep 1
done
