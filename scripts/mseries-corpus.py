#!/usr/bin/env python3
"""Writes a reproducible corpus for the Apple-silicon measurements (docs/BASELINE.md, "Apple silicon, 2026-12-12").

    python3 -I scripts/mseries-corpus.py <out-folder> [--files 460] [--seed 20261212]

Makes <out>/code (Rust, Python, TypeScript, C#) and <out>/docs (Markdown, plain text): invented projects, no real names,
a mix of short and long files like a source tree. The same seed gives the same bytes; the last line printed is a hash of
every path and file, so two people can check they have the same corpus. Every file differs from every other (a name and
numbers of its own go into each), so nothing is read once as a copy, and nothing is named like generated code.
"""
import argparse
import hashlib
import os
import random
import sys

DOMAINS = [
    ("inventory", ["stock", "warehouse", "shelf", "pallet", "sku", "reorder", "supplier", "shipment"]),
    ("billing", ["invoice", "ledger", "refund", "tax", "currency", "payment", "receipt", "balance"]),
    ("scheduling", ["calendar", "slot", "booking", "reminder", "timezone", "recurrence", "deadline", "shift"]),
    ("telemetry", ["sensor", "reading", "sample", "gauge", "threshold", "alarm", "window", "rollup"]),
    ("catalog", ["product", "category", "variant", "price", "discount", "bundle", "listing", "review"]),
    ("accounts", ["user", "session", "token", "role", "permission", "password", "profile", "invite"]),
    ("messaging", ["queue", "message", "topic", "subscriber", "retry", "dispatch", "template", "channel"]),
    ("routing", ["route", "stop", "driver", "vehicle", "distance", "depot", "leg", "dispatch"]),
    ("grading", ["student", "course", "grade", "exam", "rubric", "cohort", "attendance", "transcript"]),
    ("recipes", ["recipe", "ingredient", "pantry", "serving", "oven", "season", "menu", "allergen"]),
]
VERBS = ["compute", "load", "merge", "validate", "normalize", "schedule", "release", "reserve", "expire", "collect",
         "rebuild", "resolve", "apply", "revoke", "archive", "estimate", "match", "split", "rank", "refresh"]
ADJ = ["pending", "active", "stale", "primary", "partial", "weekly", "unused", "overdue", "shared", "default"]
WORDS = ("the a each every some any one two three several many old new small large quick slow careful strict loose "
         "first last next previous current final early late daily weekly monthly because when while until unless "
         "whenever before after during should must may can will needs wants keeps drops moves reads writes checks "
         "counts sorts joins groups limits caps retries skips waits fails passes reports logs stores returns").split()


def ident(rng, domain, nouns):
    return f"{rng.choice(VERBS)}_{rng.choice(ADJ)}_{rng.choice(nouns)}"


def camel(s):
    return "".join(p.capitalize() for p in s.split("_"))


def lcamel(s):
    c = camel(s)
    return c[0].lower() + c[1:]


def sentence(rng, nouns, n=None):
    n = n or rng.randint(7, 18)
    words = [rng.choice(WORDS if rng.random() < 0.6 else nouns) for _ in range(n)]
    return words[0].capitalize() + " " + " ".join(words[1:]) + "."


def paragraph(rng, nouns, sentences=None):
    return " ".join(sentence(rng, nouns) for _ in range(sentences or rng.randint(2, 6)))


def comment_line(rng, nouns):
    return sentence(rng, nouns, rng.randint(6, 14))


# ------------------------------------------------------------------------------------------------ code, per language

def rust_fn(rng, nouns, uid):
    name = ident(rng, None, nouns) + f"_{uid}"
    n1, n2 = rng.choice(nouns), rng.choice(nouns)
    lines = [f"/// {comment_line(rng, nouns)}", f"pub fn {name}({n1}s: &[{camel(n1)}], limit: usize) -> Result<Vec<{camel(n2)}>, Error> {{"]
    lines.append(f"    let mut out = Vec::with_capacity(limit.min({n1}s.len()));")
    for _ in range(rng.randint(3, 14)):
        k = rng.randint(0, 4)
        if k == 0:
            lines.append(f"    // {comment_line(rng, nouns)}")
        elif k == 1:
            lines.append(f"    for item in {n1}s.iter().filter(|x| x.{rng.choice(nouns)} > {rng.randint(1, 900)}) {{")
            lines.append(f"        if out.len() >= limit {{ break; }}")
            lines.append(f"        out.push({camel(n2)}::from_{n1}(item)?);")
            lines.append("    }")
        elif k == 2:
            lines.append(f"    let {rng.choice(nouns)}_{rng.randint(1, 99)} = {n1}s.len() as u64 * {rng.randint(2, 4000)};")
        elif k == 3:
            lines.append(f"    if {n1}s.is_empty() {{ return Err(Error::Empty(\"{rng.choice(nouns)} {rng.choice(ADJ)}\")); }}")
        else:
            lines.append(f"    tracing::debug!(count = out.len(), \"{comment_line(rng, nouns)[:40]}\");")
    lines += ["    Ok(out)", "}", ""]
    return "\n".join(lines)


def py_fn(rng, nouns, uid):
    name = ident(rng, None, nouns) + f"_{uid}"
    n1, n2 = rng.choice(nouns), rng.choice(nouns)
    lines = [f"def {name}({n1}s, limit=None):", f'    """{comment_line(rng, nouns)}"""', "    result = []"]
    for _ in range(rng.randint(3, 14)):
        k = rng.randint(0, 4)
        if k == 0:
            lines.append(f"    # {comment_line(rng, nouns)}")
        elif k == 1:
            lines.append(f"    for {n1} in {n1}s:")
            lines.append(f"        if {n1}.{rng.choice(nouns)} > {rng.randint(1, 900)}:")
            lines.append(f"            result.append(build_{n2}({n1}, retries={rng.randint(1, 9)}))")
        elif k == 2:
            lines.append(f"    {rng.choice(nouns)}_{rng.randint(1, 99)} = len({n1}s) * {rng.randint(2, 4000)}")
        elif k == 3:
            lines.append(f"    if not {n1}s:")
            lines.append(f"        raise ValueError('{rng.choice(nouns)} {rng.choice(ADJ)}')")
        else:
            lines.append(f"    log.info('%s {rng.choice(nouns)}', len(result))")
    lines += ["    return result[:limit] if limit else result", "", ""]
    return "\n".join(lines)


def ts_fn(rng, nouns, uid):
    name = lcamel(ident(rng, None, nouns)) + str(uid)
    n1, n2 = rng.choice(nouns), rng.choice(nouns)
    lines = [f"/** {comment_line(rng, nouns)} */",
             f"export async function {name}({n1}s: {camel(n1)}[], limit = {rng.randint(10, 500)}): Promise<{camel(n2)}[]> {{",
             "  const out: " + camel(n2) + "[] = [];"]
    for _ in range(rng.randint(3, 14)):
        k = rng.randint(0, 4)
        if k == 0:
            lines.append(f"  // {comment_line(rng, nouns)}")
        elif k == 1:
            lines.append(f"  for (const item of {n1}s) {{")
            lines.append(f"    if (item.{rng.choice(nouns)} > {rng.randint(1, 900)} && out.length < limit) {{")
            lines.append(f"      out.push(await to{camel(n2)}(item, {{ attempts: {rng.randint(1, 9)} }}));")
            lines.append("    }")
            lines.append("  }")
        elif k == 2:
            lines.append(f"  const {rng.choice(nouns)}{rng.randint(1, 99)} = {n1}s.length * {rng.randint(2, 4000)};")
        elif k == 3:
            lines.append(f"  if ({n1}s.length === 0) throw new Error('{rng.choice(nouns)} {rng.choice(ADJ)}');")
        else:
            lines.append(f"  console.debug('{rng.choice(nouns)}', out.length);")
    lines += ["  return out;", "}", ""]
    return "\n".join(lines)


def cs_method(rng, nouns, uid):
    name = camel(ident(rng, None, nouns)) + str(uid)
    n1, n2 = rng.choice(nouns), rng.choice(nouns)
    lines = [f"    /// <summary>{comment_line(rng, nouns)}</summary>",
             f"    public async Task<List<{camel(n2)}>> {name}Async(IEnumerable<{camel(n1)}> {n1}s, int limit, CancellationToken ct)",
             "    {",
             f"        var result = new List<{camel(n2)}>(limit);"]
    for _ in range(rng.randint(3, 14)):
        k = rng.randint(0, 4)
        if k == 0:
            lines.append(f"        // {comment_line(rng, nouns)}")
        elif k == 1:
            lines.append(f"        foreach (var item in {n1}s.Where(x => x.{camel(rng.choice(nouns))} > {rng.randint(1, 900)}))")
            lines.append("        {")
            lines.append(f"            if (result.Count >= limit) break;")
            lines.append(f"            result.Add(await _{n2}Service.BuildAsync(item, {rng.randint(1, 9)}, ct));")
            lines.append("        }")
        elif k == 2:
            lines.append(f"        var {rng.choice(nouns)}{rng.randint(1, 99)} = {n1}s.Count() * {rng.randint(2, 4000)};")
        elif k == 3:
            lines.append(f"        if (!{n1}s.Any()) throw new InvalidOperationException(\"{rng.choice(nouns)} {rng.choice(ADJ)}\");")
        else:
            lines.append(f"        _logger.LogDebug(\"{comment_line(rng, nouns)[:40]} {{Count}}\", result.Count);")
    lines += ["        return result;", "    }", ""]
    return "\n".join(lines)


def make_code(rng, ext, nouns, uid, n_fns):
    domain_class = camel(rng.choice(nouns)) + camel(rng.choice(ADJ)) + f"{uid}"
    if ext == "rs":
        head = f"//! {comment_line(rng, nouns)}\nuse std::collections::HashMap;\n\n"
        body = "\n".join(rust_fn(rng, nouns, f"{uid}_{i}") for i in range(n_fns))
        return head + f"pub struct {domain_class} {{ cache: HashMap<u64, String> }}\n\n" + body
    if ext == "py":
        head = f'"""{comment_line(rng, nouns)}"""\nimport logging\n\nlog = logging.getLogger(__name__)\n\n\n'
        return head + "\n".join(py_fn(rng, nouns, f"{uid}_{i}") for i in range(n_fns))
    if ext == "ts":
        head = f"// {comment_line(rng, nouns)}\nimport {{ {camel(nouns[0])} }} from './types';\n\n"
        return head + "\n".join(ts_fn(rng, nouns, f"{uid}{i}") for i in range(n_fns))
    head = (f"using System;\nusing System.Collections.Generic;\nusing System.Linq;\n\nnamespace Acme.{camel(nouns[0])}.Services\n{{\n"
            f"    /// <summary>{comment_line(rng, nouns)}</summary>\n    public class {domain_class}Service\n    {{\n")
    return head + "\n".join(cs_method(rng, nouns, f"{uid}{i}") for i in range(n_fns)) + "    }\n}\n"


def make_md(rng, nouns, uid):
    title = f"{camel(rng.choice(nouns))} {rng.choice(ADJ)} notes {uid}"
    out = [f"# {title}", "", paragraph(rng, nouns), ""]
    for _ in range(rng.randint(1, 9)):
        out += [f"## {camel(rng.choice(VERBS))} the {rng.choice(nouns)}", "", paragraph(rng, nouns)]
        if rng.random() < 0.5:
            out += [""] + [f"- {sentence(rng, nouns, rng.randint(4, 10))}" for _ in range(rng.randint(2, 6))]
        if rng.random() < 0.25:
            out += ["", "```sh", f"tool {rng.choice(VERBS)} --{rng.choice(nouns)} {rng.randint(1, 99)}", "```"]
        out.append("")
    return "\n".join(out)


def make_txt(rng, nouns, uid):
    out = [f"{camel(rng.choice(nouns))} meeting {uid}", ""]
    for _ in range(rng.randint(1, 14)):
        out += [paragraph(rng, nouns), ""]
    return "\n".join(out)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("out")
    ap.add_argument("--files", type=int, default=460)
    ap.add_argument("--seed", type=int, default=20261212)
    a = ap.parse_args()
    rng = random.Random(a.seed)
    # File types and their share, like a source tree with its notes.
    mix = [("rs", 0.17), ("py", 0.17), ("ts", 0.2), ("cs", 0.2), ("md", 0.16), ("txt", 0.10)]
    files = {}
    for uid in range(a.files):
        r, acc = rng.random(), 0.0
        ext = mix[-1][0]
        for e, share in mix:
            acc += share
            if r < acc:
                ext = e
                break
        domain, nouns = rng.choice(DOMAINS)
        nouns = rng.sample(nouns, len(nouns))
        # Short and long: most files are small, some are big (up to about 45 functions or 15 sections).
        size = rng.choices([1, 3, 8, 20, 45], weights=[22, 36, 26, 12, 4])[0]
        if ext in ("md", "txt"):
            body = make_md(rng, nouns, uid) if ext == "md" else make_txt(rng, nouns, uid)
            if size > 8:
                body += "\n".join((make_md if ext == "md" else make_txt)(rng, nouns, f"{uid}x{i}") for i in range(size // 8))
            folder = f"docs/{domain}"
        else:
            body = make_code(rng, ext, nouns, uid, size)
            folder = f"code/{ext}/{domain}"
        name = f"{rng.choice(nouns)}_{rng.choice(ADJ)}_{uid}.{ext}"
        files[f"{folder}/{name}"] = body
    digest = hashlib.sha256()
    total = 0
    for rel in sorted(files):
        path = os.path.join(a.out, rel)
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w", encoding="utf-8", newline="\n") as f:
            f.write(files[rel])
        digest.update(rel.encode() + b"\0" + files[rel].encode() + b"\0")
        total += len(files[rel].encode())
    by = {}
    for rel in files:
        by[rel.rsplit(".", 1)[1]] = by.get(rel.rsplit(".", 1)[1], 0) + 1
    print(f"{len(files)} files, {total} bytes, by type {dict(sorted(by.items()))}", file=sys.stderr)
    print(f"corpus sha256 {digest.hexdigest()[:16]}")


if __name__ == "__main__":
    main()
