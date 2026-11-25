"""Single entry point: list, status, explicit index preparation, then run tests."""

import argparse
import json
import subprocess
import sys
import bench
from acquire import save

CASES = json.loads((bench.HERE / "cases.json").read_text())


def run_child(*args):
    result = subprocess.run(
        [sys.executable, str(bench.HERE / "bench.py"), *map(str, args)]
    )
    if result.returncode:
        raise RuntimeError("Command failed: " + " ".join(map(str, args)))


def missing(cases, override=None):
    missing = []
    for case in cases:
        for dataset in [override] if override else case["datasets"]:
            if dataset not in bench.CONFIG["datasets"]:
                missing.append(f"{case['id']}: unknown dataset {dataset}")
                continue
            if not (bench.DATA / "corpora" / dataset / "manifest.json").exists():
                missing.append(f"{dataset}: downloaded corpus")
                continue
            if (
                case["id"] in ["T1", "T2", "T3", "T4", "T5", "T7"]
                and not (bench.state_dir(dataset, "rove") / "ready.json").exists()
            ):
                missing.append(f"{dataset}: Rove index")
            if (
                case["id"] in ["T3", "T4", "T5"]
                and not (bench.state_dir(dataset, "tantivy") / "ready.json").exists()
            ):
                missing.append(f"{dataset}: Tantivy BM25 index")
            if case["id"] in ["T1", "T2"]:
                p = bench.DATA / "corpora" / dataset / "probes.json"
                if not p.exists():
                    missing.append(f"{dataset}: filename/literal probes")
                else:
                    probes = json.loads(p.read_text())
                    if len(probes["literal"]) < 100:
                        missing.append(f"{dataset}: complete literal probes")
    return sorted(set(missing))


def status():
    result = {
        "data_directory": str(bench.DATA),
        "results_directory": str(bench.RESULTS),
        "free_gib": round(__import__("shutil").disk_usage(bench.DATA).free / 2**30, 2),
        "tests": [],
    }
    for case in CASES:
        if not case["automated"]:
            continue
        result["tests"].append(
            {
                "id": case["id"],
                "name": case["name"],
                "datasets": case["datasets"],
                "alternatives": case["alternatives"],
                "missing": missing([case]),
                "ready": not missing([case]),
            }
        )
    save(bench.DATA / "readiness.json", result)
    print(json.dumps(result, indent=2))


def main():
    p = argparse.ArgumentParser(description=__doc__)
    sub = p.add_subparsers(dest="action", required=True)
    sub.add_parser("list")
    sub.add_parser("status")
    sub.add_parser("doctor")
    fetch = sub.add_parser("fetch")
    fetch.add_argument(
        "--dataset", default="all", choices=["all", *bench.CONFIG["datasets"]]
    )
    prepare = sub.add_parser("prepare-indexes")
    prepare.add_argument(
        "--dataset", default="all", choices=["all", *bench.CONFIG["datasets"]]
    )
    prepare.add_argument("--threads", type=int, default=2)
    run = sub.add_parser("run")
    run.add_argument("--test", choices=[c["id"] for c in CASES if c["automated"]])
    run.add_argument("--all", action="store_true")
    run.add_argument("--dataset", choices=list(bench.CONFIG["datasets"]))
    run.add_argument("--count", type=int, default=1000)
    a = p.parse_args()
    if a.action == "list":
        for c in CASES:
            print(
                f"{c['id']}: {c['name']}\n  Dataset: {', '.join(c['datasets'])}\n  Alternatives: {', '.join(c['alternatives'])}\n  Measures: {', '.join(c['metrics'])}\n  {'Automated' if c['automated'] else 'Future manual study, excluded from --all'}\n"
            )
    elif a.action == "status":
        status()
    elif a.action == "doctor":
        bench.doctor()
    elif a.action == "fetch":
        run_child("fetch", "--dataset", a.dataset)
    elif a.action == "prepare-indexes":
        names = bench.selected(a.dataset)
        for name in names:
            if bench.CONFIG["datasets"][name]["kind"] == "govdocs":
                continue
            run_child(
                "index", "--dataset", name, "--engine", "both", "--threads", a.threads
            )
            if bench.CONFIG["datasets"][name]["kind"] == "github":
                run_child("spotlight", "--dataset", name)
    elif a.action == "run":
        if not a.test and not a.all:
            p.error("choose --test T1 or --all")
        if a.test and a.all:
            p.error("choose either --test or --all")
        cases = [c for c in CASES if c["automated"] and (a.all or c["id"] == a.test)]
        if a.dataset and any(a.dataset not in c["datasets"] for c in cases):
            p.error(
                "dataset is not part of the selected test; use --test with --dataset"
            )
        absent = missing(cases, a.dataset)
        if absent:
            print(
                "Not running any tests. Missing prerequisites:\n  "
                + "\n  ".join(absent),
                file=sys.stderr,
            )
            print(
                "Build indexes explicitly with ./benchmarks/run.sh prepare-indexes [--dataset NAME]. This may take hours; run does not create indexes.",
                file=sys.stderr,
            )
            raise SystemExit(2)
        for c in cases:
            for dataset in [a.dataset] if a.dataset else c["datasets"]:
                print(f"Running {c['id']}: {dataset}", flush=True)
                if c["id"] == "T1":
                    run_child("filename", "--dataset", dataset)
                elif c["id"] == "T2":
                    run_child("literal", "--dataset", dataset)
                elif c["id"] in ["T3", "T4", "T5"]:
                    run_child(
                        "quality",
                        "--dataset",
                        dataset,
                        "--repeats",
                        4 if c["id"] == "T5" else 1,
                    )
                elif c["id"] == "T6":
                    run_child("extraction", "--dataset", dataset, "--limit", 200)
                elif c["id"] == "T7":
                    run_child("latency", "--dataset", dataset, "--count", a.count)


if __name__ == "__main__":
    try:
        main()
    except RuntimeError as e:
        print(f"error: {e}", file=sys.stderr)
        raise SystemExit(1)
