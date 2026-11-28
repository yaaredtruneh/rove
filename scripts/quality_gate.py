"""Fail if search quality fell below the committed baseline.

Usage: quality_gate.py BASELINE.json EVALUATION.json

EVALUATION.json is the stdout of `rove evaluate --queries ...`. Every score of every mode
must be at least its baseline, and hybrid must be at least as good as each single
branch, which is the point of fusing them.
"""

import json
import sys

TOLERANCE = 1e-4


def main(baseline_path, evaluation_path):
    baseline = json.load(open(baseline_path))["scores"]
    scores = json.load(open(evaluation_path))["scores"]
    failures = []
    for mode, expected in baseline.items():
        for metric, floor in expected.items():
            got = scores[mode][metric]
            mark = "ok " if got >= floor - TOLERANCE else "LOW"
            print(f"{mark} {mode:<9} {metric:<13} {got:.4f}  (baseline {floor:.4f})")
            if mark == "LOW":
                failures.append(f"{mode} {metric} fell to {got:.4f} from {floor:.4f}")
    for metric in ["success_at_1", "success_at_3", "mrr_at_10"]:
        best = max(scores[m][metric] for m in ["name", "text", "semantic"])
        if scores["hybrid"][metric] < best - TOLERANCE:
            failures.append(f"hybrid {metric} is below the best single branch ({best:.4f})")
    if failures:
        print("\nsearch quality regressed:\n  " + "\n  ".join(failures), file=sys.stderr)
        sys.exit(1)
    better = [
        f"{mode} {metric}"
        for mode, expected in baseline.items()
        for metric, floor in expected.items()
        if scores[mode][metric] > floor + TOLERANCE
    ]
    if better:
        print(f"\nimproved: {', '.join(better)}. Update {baseline_path} to lock it in.")


if __name__ == "__main__":
    main(*sys.argv[1:])
