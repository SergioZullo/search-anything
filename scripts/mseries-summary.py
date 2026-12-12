#!/usr/bin/env python3
"""Tables for docs/BASELINE.md from what scripts/mseries-run.sh, mseries-sweep.sh and mseries-probe.sh left in
.dev/mseries: the median of the runs of each setting, and their spread (smallest to largest).

    python3 -I scripts/mseries-summary.py governed|probe [prefix]
"""
import glob
import json
import os
import re
import statistics
import sys

ROOT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", ".dev", "mseries")


def spread(values, fmt="{:.1f}"):
    values = [v for v in values if v is not None]
    if not values:
        return "n/a"
    return (fmt + " ({}-{})").format(statistics.median(values), fmt.format(min(values)), fmt.format(max(values)))


def groups(pattern, key):
    out = {}
    for path in sorted(glob.glob(pattern)):
        d = json.load(open(path))
        out.setdefault(key(d), []).append(d)
    return out


def governed():
    g = groups(os.path.join(ROOT, "results", "g-*.summary.json"), lambda d: d["label"].rsplit("-", 1)[0])
    fields = [
        ("outer wall s", "outer_wall_s"), ("meaning wall s", "meaning_wall_s"), ("busy (decode) s", "busy_process_s"),
        ("embed prep s", "embed_prep_s"), ("token_count s", "token_count_s"), ("commit s", "commit_s"),
        ("after-commit (read owed) s", "after_commit_s"), ("rest slept s", "sleep_s"), ("other s", "other_s"),
        ("busy / meaning", "busy_share_of_meaning"), ("tokens / busy s", "tokens_per_busy_s"),
        ("tokens / batch", "tokens_per_batch"), ("texts / batch", "texts_per_batch"), ("batches", "batches"),
        ("embed cpu s", "embed_cpu_s"), ("peak MB (time -l)", "peak_footprint_time_mb"),
    ]
    names = sorted(g, key=lambda k: ["g-quiet", "g-balanced", "g-full"].index(k) if k in ("g-quiet", "g-balanced", "g-full") else 9)
    print("| | " + " | ".join(f"{n[2:]} ({len(g[n])} runs, valid {sum(1 for d in g[n] if d.get('valid') and d.get('agree'))})" for n in names) + " |")
    print("|---|" + "---|" * len(names))
    for title, key in fields:
        fmt = "{:.2f}" if key.endswith("share_of_meaning") else "{:.1f}"
        print(f"| {title} | " + " | ".join(spread([d.get(key) for d in g[n]], fmt) for n in names) + " |")


def probe(prefix):
    g = groups(os.path.join(ROOT, "probe", f"{prefix}*-r[0-9]*.json"), lambda d: re.sub(r"-r\d+$", "", d["label"]))
    print("| setting | runs | tokens/s | process s | tokens/batch | texts/batch | peak MB | after open MB |")
    print("|---|---|---|---|---|---|---|---|")
    for name, ds in g.items():
        ok = [d for d in ds if d.get("exit") == 0]
        if not ok:
            print(f"| {name} | 0/{len(ds)} | failed: {ds[0].get('error')} | | | | | |")
            continue
        print(f"| {name} | {len(ok)} | {spread([d['tokens_per_s_best'] for d in ok], '{:.0f}')} | "
              f"{spread([min(d['pass_process_s']) for d in ok], '{:.1f}')} | {ok[0]['tokens_per_batch']:.0f} | "
              f"{ok[0]['texts_per_batch']:.1f} | {spread([d['peak_footprint_time_mb'] for d in ok], '{:.0f}')} | "
              f"{ok[0]['footprint_after_open_mb']:.0f} |")


if __name__ == "__main__":
    if sys.argv[1] == "governed":
        governed()
    else:
        probe(sys.argv[2] if len(sys.argv) > 2 else "")
