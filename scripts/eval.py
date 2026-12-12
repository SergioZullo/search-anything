#!/usr/bin/env python3
"""Scores the Rust engine's search-service on an eval file (evals/*.json), by the rules of `digup eval` (Swift,
Sources/digup/main.swift, `evaluate`):

* A query "code: ..." is a code question: the prefix is cut (case-insensitive, leading space dropped, the rest trimmed)
  and the request has "code": true. Any other query searches the main index.
* The first `-n` (default 10) hits are looked at, in the order returned. Swift checks only `hit.path`, not the other
  copies in `paths`; so does this.
* An expected "path@first-last" is base + "/" + path, compared to the hit's path as exact strings (no case folding, no
  symlink resolution; only `~` in the base is expanded). A hit counts when its path is equal and, if there is a range,
  for a stretch of lines or cells: loc <= last and (loc_end or loc) >= first (the two ranges overlap, ends included);
  for any other segment: first <= loc <= last. A hit without a loc never matches a range.
  Where Swift is looser, this is stricter: Swift reads a range it can't parse as "no range" (any place in the file
  counts); here it is an error.
* Rank is the position (1-based) of the first matching hit; none is a miss. R@k is the share of queries with rank <= k,
  MRR the mean of 1/rank (0 for a miss). Tags default to "all"; "ALL" is every query. Added here: groups by `split`.

--per-query prints each query's number, rank and the score of that hit, never the query text or a path, so the output
of a .local eval can be kept.

    scripts/eval.py evals/code.json --index .dev/eval-testbed --testbed .dev/testbed
"""
import argparse
import json
import os
import subprocess
import sys
import threading

ENGINE = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "rust", "target", "release",
                      "search-anything-engine")
PREFIX = "code:"
KS = (1, 5, 10)


def code_text(q):
    """What follows "code:" (CodeQuery.text(of:) in Swift), or None for a query that isn't one of code."""
    t = q.lstrip()
    if len(t) >= len(PREFIX) and t[:len(PREFIX)].lower() == PREFIX:
        return t[len(PREFIX):].strip()
    return None


def parse_expect(entry, base):
    path, _, rng = entry.partition("@")
    if not rng:
        return base + "/" + path, None
    parts = rng.split("-")
    try:
        lo, hi = (float(p) for p in parts)
    except ValueError:
        raise SystemExit("an expected range can't be read (Swift would ignore it; this is stricter): query entry")
    return base + "/" + path, (lo, hi)


def at(hit, rng):
    loc = hit.get("loc")
    if loc is None:
        return False
    if hit.get("segment") in ("lines", "cells"):
        return loc <= rng[1] and (hit.get("loc_end") if hit.get("loc_end") is not None else loc) >= rng[0]
    return rng[0] <= loc <= rng[1]


def rank_of(hits, targets):
    for i, hit in enumerate(hits):
        for path, rng in targets:
            if hit.get("path") == path and (rng is None or at(hit, rng)):
                return i + 1
    return None


class Service:
    def __init__(self, index, models):
        env = dict(os.environ)
        if models:
            env["DIGUP_MODELS"] = models
        self.p = subprocess.Popen([ENGINE, "search-service", "--index", index], stdin=subprocess.PIPE,
                                  stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True, env=env)
        self.next_id = 0

    def ask(self, request):
        self.next_id += 1
        request = dict(request, id=self.next_id)
        self.p.stdin.write(json.dumps(request) + "\n")
        self.p.stdin.flush()
        while True:
            line = self.p.stdout.readline()
            if not line:
                raise SystemExit("the search service ended")
            try:
                reply = json.loads(line)
            except ValueError:
                continue
            if reply.get("id") == self.next_id:
                if reply.get("ok") is False:
                    raise SystemExit("the search service refused a request: " + str(reply.get("error"))[:200])
                return reply

    def close(self):
        try:
            self.p.stdin.write(json.dumps({"op": "quit"}) + "\n")
            self.p.stdin.flush()
            self.p.stdin.close()
        except OSError:
            pass
        try:
            self.p.wait(timeout=10)
        except subprocess.TimeoutExpired:
            self.p.kill()


def summarise(rows, ks=KS):
    n = len(rows)
    out = {"n": n}
    for k in ks:
        out[f"R@{k}"] = sum(1 for r in rows if r["rank"] and r["rank"] <= k) / n
    out["MRR"] = sum(1 / r["rank"] for r in rows if r["rank"]) / n
    out["misses"] = sum(1 for r in rows if not r["rank"])
    out["empty"] = sum(1 for r in rows if r["hits"] == 0)
    return out


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("eval")
    ap.add_argument("--index", required=True)
    ap.add_argument("-n", type=int, default=10, help="hits looked at (default 10; R@10 needs 10)")
    ap.add_argument("--json", action="store_true", help="machine output")
    ap.add_argument("--per-query", action="store_true", help="one line a query: number, rank, score; no text")
    ap.add_argument("--testbed", help="stands for ~/DigUpTestbed in the eval's base (like DIGUP_TESTBED in Swift)")
    ap.add_argument("--models", default=os.environ.get("DIGUP_MODELS"))
    ap.add_argument("--purpose", action="store_true",
                    help="send purpose: true (code queries), so the best 50 are re-ranked by the methods' descriptions")
    ap.add_argument("--symbols", action="store_true",
                    help="send symbols: true (code queries), so the structure level's keyword channel is fused in")
    ap.add_argument("--file-only", action="store_true",
                    help="measurement only: a hit counts when its path equals an expected path, lines ignored "
                         "(not Swift's rule). With -n 50 the table also shows R@50")
    ap.add_argument("--split", help="only the queries of this split (tune or held-out): the others are not asked at all")
    args = ap.parse_args()

    with open(args.eval) as f:
        eval_ = json.load(f)
    base = os.path.expanduser(eval_["base"])
    if args.testbed and eval_["base"].startswith("~/DigUpTestbed"):
        base = os.path.abspath(os.path.expanduser(args.testbed)) + eval_["base"][len("~/DigUpTestbed"):]

    service = Service(args.index, args.models)
    # A service that hangs must not stay: end it after 40 minutes.
    timer = threading.Timer(2400, service.p.kill)
    timer.daemon = True
    timer.start()
    rows = []
    try:
        for number, query in enumerate(eval_["queries"], 1):
            if args.split and query.get("split") != args.split:
                continue
            text = code_text(query["q"])
            request = {"op": "search", "q": text if text is not None else query["q"], "code": text is not None,
                       "limit": args.n}
            if query.get("kind"):
                request["kinds"] = [query["kind"]]
            if args.symbols:
                request["symbols"] = True
            if args.purpose:
                request["purpose"] = True
            reply = service.ask(request)
            if reply.get("index_state") != "ready":
                raise SystemExit(f"query {number}: index is {reply.get('index_state')}")
            hits = reply["hits"][:args.n]
            targets = [parse_expect(e, base) for e in query["expect"]]
            if args.file_only:
                targets = [(path, None) for path, _ in targets]
            rank = rank_of(hits, targets)
            rows.append({"number": number, "tag": query.get("tag") or "all", "split": query.get("split"),
                         "rank": rank, "score": hits[rank - 1].get("score") if rank else None, "hits": len(hits),
                         "top_score": hits[0].get("score") if hits else None})
    finally:
        timer.cancel()
        service.close()

    groups = {"ALL": rows}
    for r in rows:
        groups.setdefault("tag:" + r["tag"], []).append(r)
        if r["split"]:
            groups.setdefault("split:" + r["split"], []).append(r)
    ks = KS + (50,) if args.n >= 50 else KS
    summary = {name: summarise(rs, ks) for name, rs in sorted(groups.items(), key=lambda kv: (kv[0] == "ALL", kv[0]))}
    summary = {"ALL": summary.pop("ALL"), **summary}
    if args.json:
        out = {"eval": os.path.basename(args.eval), "depth": args.n, "summary": summary}
        if args.per_query:
            out["queries"] = [{k: r[k] for k in ("number", "tag", "split", "rank", "score", "hits", "top_score")}
                              for r in rows]
        print(json.dumps(out, indent=1))
        return
    if args.per_query:
        for r in rows:
            print(f"{r['number']:3d}  " + (f"#{r['rank']:<3d} score {r['score']:.4f}" if r["rank"] else "miss"))
        print()
    print(f"{'group':22s} {'n':>3s}  {'R@1':>5s} {'R@5':>5s} {'R@10':>5s} {'MRR':>5s}  {'miss':>4s} {'empty':>5s}"
          + (f" {'R@50':>5s}" if 50 in ks else ""))
    for name, s in summary.items():
        print(f"{name:22s} {s['n']:3d}  {s['R@1']:5.2f} {s['R@5']:5.2f} {s['R@10']:5.2f} {s['MRR']:5.2f}  "
              f"{s['misses']:4d} {s['empty']:5d}" + (f" {s['R@50']:5.2f}" if 50 in ks else ""))


if __name__ == "__main__":
    sys.exit(main())
