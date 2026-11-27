"""Sweep reciprocal-rank-fusion weights offline from each branch's top 50.

    uv run --project benchmarks python benchmarks/tune_fusion.py scifact fiqa trec-covid

Fetches the text and semantic rankings once per query from the daemon, then
scores every (text weight, k) pair with the same nDCG@10 the quality runs use.
"""

import json
import socket
import sys

import bench
from metrics import average, score

DEPTH = 50
TEXT_WEIGHTS = [0.0, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8, 1.0, 1.25, 1.5]
KS = [10, 20, 30, 60, 100]


def ranking(engine, text, mode):
    payload = {
        "version": 1,
        "query": text,
        "mode": mode,
        "limit": DEPTH,
        "directory": None,
        "file_type": None,
    }
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
        s.settimeout(120)
        s.connect(engine.socket)
        s.sendall(json.dumps(payload).encode() + b"\n")
        raw = s.makefile("rb").readline(2 * 1024 * 1024 + 1)
    results = json.loads(raw)["response"]["results"]
    return [engine.reverse[r["path"]] for r in results]


def fuse(lists, k):
    scores = {}
    for weight, ranked in lists:
        for rank, doc in enumerate(ranked):
            scores[doc] = scores.get(doc, 0.0) + weight / (k + rank + 1)
    return [d for d, _ in sorted(scores.items(), key=lambda x: (-x[1], x[0]))][:10]


STOP = set(
    "a about am an and are as at be been by did do does for from had has have how i in is it "
    "its me my of on or our should that the their this to was we were what when where which "
    "who why with you your".split()
)


def content_words(text):
    import re

    return len([w for w in re.findall(r"\w+", text.lower()) if w not in STOP])


def by_length(names, k, short, mid, long):
    for name in names:
        queries = json.loads((bench.DATA / "corpora" / name / "queries.json").read_text())
        with bench.Rove(name) as engine:
            rows = []
            for q in queries:
                n = content_words(q["query"])
                w = short if n <= 3 else mid if n == 4 else long
                t = ranking(engine, q["query"], "text")
                s = ranking(engine, q["query"], "semantic")
                rows.append(score(fuse([(w, t), (1.0, s)], k), q["qrels"]))
        print(name, round(average(rows)["ndcg@10"], 3))


def main(names):
    if names[0] == "--by-length":
        k, short, mid, long = map(float, names[1].split(","))
        return by_length(names[2:], k, short, mid, long)
    table = {}
    best = {}
    for name in names:
        queries = json.loads((bench.DATA / "corpora" / name / "queries.json").read_text())
        with bench.Rove(name) as engine:
            runs = [
                (q, ranking(engine, q["query"], "text"), ranking(engine, q["query"], "semantic"))
                for q in queries
            ]
        base = {
            mode: average([score(r[i][:10], r[0]["qrels"]) for r in runs])["ndcg@10"]
            for i, mode in [(1, "text"), (2, "semantic")]
        }
        print(name, {k: round(v, 3) for k, v in base.items()})
        best[name] = max(base.values())
        for k in KS:
            for w in TEXT_WEIGHTS:
                fused = [fuse([(w, t), (1.0, s)], k) for _, t, s in runs]
                ndcg = average([score(f, q["qrels"]) for f, (q, _, _) in zip(fused, runs)])[
                    "ndcg@10"
                ]
                table.setdefault((k, w), {})[name] = ndcg
    gain = {key: min(row[n] - best[n] for n in names) for key, row in table.items()}
    print("k     text_w  " + "  ".join(f"{n:>10}" for n in names) + "  worst gain over best branch")
    for key, row in sorted(table.items(), key=lambda x: -gain[x[0]])[:15]:
        k, w = key
        print(f"{k:<5} {w:<7} " + "  ".join(f"{row[n]:10.3f}" for n in names) + f"  {gain[key]:+.3f}")


if __name__ == "__main__":
    main(sys.argv[1:])
