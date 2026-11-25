"""File-level retrieval metrics. Positive relevance means grade > 0."""

import math
import random
import statistics


def score(ranked, qrels):
    ranked = list(dict.fromkeys(ranked))[:10]
    positive = {k for k, v in qrels.items() if v > 0}
    relevant = [i + 1 for i, d in enumerate(ranked) if d in positive]
    gains = [2 ** qrels.get(d, 0) - 1 for d in ranked]
    dcg = sum(g / math.log2(i + 2) for i, g in enumerate(gains))
    ideal = sum(
        (2**v - 1) / math.log2(i + 2)
        for i, v in enumerate(sorted(qrels.values(), reverse=True)[:10])
    )
    return {
        "success@1": float(bool(relevant and relevant[0] == 1)),
        "success@3": float(bool(relevant and relevant[0] <= 3)),
        "mrr@10": 1 / relevant[0] if relevant else 0.0,
        "recall@10": len(relevant) / len(positive) if positive else 0.0,
        "ndcg@10": dcg / ideal if ideal else 0.0,
    }


def average(rows):
    return {k: statistics.mean(r[k] for r in rows) for k in rows[0]} if rows else {}


def quantiles(values):
    if not values:
        return None
    v = sorted(values)
    return {
        f"p{int(p * 100)}_ms": v[max(0, math.ceil(len(v) * p) - 1)]
        for p in [0.5, 0.95, 0.99]
    }


def paired_ci(a, b, metric="success@3", seed=42, iterations=2000):
    shared = sorted(set(a) & set(b))
    d = [a[q][metric] - b[q][metric] for q in shared]
    if not d:
        return None
    rng = random.Random(seed)
    means = sorted(statistics.mean(rng.choices(d, k=len(d))) for _ in range(iterations))
    return {
        "metric": metric,
        "queries": len(d),
        "mean_difference": statistics.mean(d),
        "ci95": [
            means[int(iterations * 0.025)],
            means[min(iterations - 1, int(iterations * 0.975))],
        ],
        "method": "paired query bootstrap; exploratory, no multiple-comparison correction",
    }
