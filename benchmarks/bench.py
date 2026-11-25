#!/usr/bin/env python3
"""Reproducible, explicit local benchmarks. Download, index, and run are separate operations."""

import argparse
import contextlib
import collections
import fcntl
import hashlib
import json
import os
import pathlib
import platform
import random
import resource
import re
import shutil
import signal
import socket
import sqlite3
import subprocess
import sys
import tempfile
import time
from acquire import acquire, save, space, TEXT_EXTENSIONS, digest
from metrics import score, average, quantiles, paired_ci

HERE = pathlib.Path(__file__).resolve().parent
PROJECT = HERE.parent
DATA = (
    pathlib.Path(os.environ.get("ROVE_BENCH_DATA", str(HERE / "data")))
    .expanduser()
    .resolve()
)
RESULTS = HERE / "results"
CONFIG = json.loads((HERE / "suite.json").read_text())
BIN = pathlib.Path(
    os.environ.get("ROVE_BIN", str(PROJECT / "target/release/rove"))
).resolve()
TOOLS = {
    "fd": shutil.which("fd"),
    "find": "/usr/bin/find",
    "rg": str(pathlib.Path("/opt/homebrew/bin/rg"))
    if pathlib.Path("/opt/homebrew/bin/rg").exists()
    else shutil.which("rg"),
    "rga": shutil.which("rga"),
    "mdfind": "/usr/bin/mdfind",
    "pdftotext": shutil.which("pdftotext"),
    "recollq": shutil.which("recollq"),
}


def provenance(name):
    db = state_dir(name, "rove") / "index.sqlite3"
    model = None
    if db.exists():
        with sqlite3.connect(f"file:{db}?mode=ro", uri=True) as c:
            row = c.execute("SELECT value FROM meta WHERE key='model'").fetchone()
            model = row[0] if row else None
    return {
        "corpus_manifest_sha256": digest(DATA / "corpora" / name / "manifest.json"),
        "rove_binary_sha256": digest(BIN),
        "platform": platform.platform(),
        "architecture": platform.machine(),
        "python": sys.version,
        "model_identity": model,
        "data_directory": str(DATA),
        "cache_policy": "warm OS/model/index, no query-result cache",
        "thread_policy": "Rove ONNX 2; Tantivy writer 1; serialized benchmark execution",
    }


@contextlib.contextmanager
def execution_lock():
    path = DATA / "execution.lock"
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("a") as f:
        try:
            fcntl.flock(f, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            raise RuntimeError(
                "Another benchmark preparation/measurement is active; run sequentially"
            )
        try:
            yield
        finally:
            fcntl.flock(f, fcntl.LOCK_UN)


def selected(name):
    return list(CONFIG["datasets"]) if name == "all" else [name]


def manifest(name):
    p = DATA / "corpora" / name / "manifest.json"
    if not p.exists():
        raise RuntimeError(f"{name} not downloaded: run fetch --dataset {name}")
    return json.loads(p.read_text())


def paths(name):
    m = manifest(name)
    base = DATA / "corpora" / name
    return m, {d["id"]: (base / d["path"]).resolve() for d in m["documents"]}


def state_dir(name, engine):
    return DATA / "indexes" / engine / name


def command(args, timeout=120, env=None):
    if env is None:
        env = dict(os.environ, PATH="/opt/homebrew/bin:" + os.environ.get("PATH", ""))
    t = time.perf_counter()
    p = subprocess.run(
        [str(a) for a in args], capture_output=True, timeout=timeout, env=env
    )
    return p, (time.perf_counter() - t) * 1000


def doctor():
    DATA.mkdir(exist_ok=True)
    free = shutil.disk_usage(DATA).free
    result = {
        "free_bytes": free,
        "minimum_free_gib": CONFIG["minimum_free_gib"],
        "data_budget_gib": CONFIG["maximum_data_gib"],
        "rove": str(BIN),
        "rove_exists": BIN.exists(),
        "python": sys.version,
        "tools": {},
        "datasets": {},
    }
    for name, path in TOOLS.items():
        version = None
        if path and pathlib.Path(path).exists():
            if name in ["find", "mdfind"]:
                version = ["macOS " + platform.mac_ver()[0] + " built-in"]
            else:
                p, _ = command([path, "--version"], 10)
                version = (
                    (p.stdout or p.stderr).decode(errors="replace").splitlines()[:1]
                )
        result["tools"][name] = {
            "path": path,
            "available": bool(path and pathlib.Path(path).exists()),
            "version": version,
        }
    for name in CONFIG["datasets"]:
        p = DATA / "corpora" / name / "manifest.json"
        m = json.loads(p.read_text()) if p.exists() else None
        result["datasets"][name] = {
            "downloaded": bool(m),
            "documents": m["document_count"] if m else None,
            "bytes": m["document_bytes"] if m else None,
            "indexes": {
                e: (state_dir(name, e) / "ready.json").exists()
                for e in ["rove", "tantivy"]
            },
        }
    print(json.dumps(result, indent=2))
    save(DATA / "doctor.json", result)


def share_model(target):
    source = PROJECT / ".rove/model"
    if not (source / "manifest.json").exists():
        raise RuntimeError(
            "Prepare local model explicitly with rove --data-dir .rove model fetch"
        )
    target.mkdir(parents=True, exist_ok=True)
    if not (target / "model").exists():
        (target / "model").symlink_to(source, target_is_directory=True)


def ready(name, engine):
    p = state_dir(name, engine) / "ready.json"
    if not p.exists():
        raise RuntimeError(
            f"{engine}/{name} not ready: run index --dataset {name} --engine {engine}"
        )
    state = json.loads(p.read_text())
    if state.get("manifest_sha256") and state["manifest_sha256"] != digest(
        DATA / "corpora" / name / "manifest.json"
    ):
        raise RuntimeError("Corpus changed: rebuild the index")
    return state


def index_rove(name, threads):
    m, docs = paths(name)
    target = state_dir(name, "rove")
    share_model(target)
    space(DATA, CONFIG)
    target.joinpath("ready.json").unlink(missing_ok=True)
    # BEIR materialization uses 1,000-file buckets to bound the product staging budget.
    root = DATA / "corpora" / name / "documents"
    roots = (
        sorted(p for p in root.iterdir() if p.is_dir())
        if m["kind"] == "beir"
        else [root]
    )
    reports = []
    start = time.perf_counter()
    for i, bucket in enumerate(roots):
        space(DATA, CONFIG)
        print(f"Indexing {name}: {i + 1}/{len(roots)} {bucket.name}", flush=True)
        args = [BIN, "--data-dir", target, "--threads", str(threads), "index", bucket]
        if m["kind"] == "govdocs":
            args = restricted(args, root, target, include_model=True)
        p, ms = command(args, 8 * 3600)
        log = DATA / "logs" / f"{name}-index-{i:04}.log"
        log.parent.mkdir(parents=True, exist_ok=True)
        log.write_bytes(p.stderr)
        text = p.stderr.decode(errors="replace")
        report = None
        for match in re.finditer(r"\{", text):
            try:
                value, _ = json.JSONDecoder().raw_decode(text[match.start() :])
                if isinstance(value, dict) and "files_seen" in value:
                    report = value
                    break
            except json.JSONDecodeError:
                pass
        if report is None:
            raise RuntimeError(f"Index command failed: {text[-2000:]}")
        if p.returncode and not report.get("failures"):
            raise RuntimeError(f"Index failed; inspect {log}")
        report["command_elapsed_ms"] = ms
        reports.append(report)
    result = {
        "ready": True,
        "dataset": name,
        "manifest_sha256": digest(DATA / "corpora" / name / "manifest.json"),
        "rove_binary_sha256": digest(BIN),
        "threads": threads,
        "preparation_ms": (time.perf_counter() - start) * 1000,
        "reports": reports,
        "extraction_failures": sum(len(r["failures"]) for r in reports),
    }
    save(target / "ready.json", result)
    return result


def index_tantivy(name):
    import tantivy

    m, docs = paths(name)
    target = state_dir(name, "tantivy")
    if (target / "ready.json").exists():
        return ready(name, "tantivy")
    if target.exists() and any(target.iterdir()):
        raise RuntimeError(
            "Tantivy index already exists. Select a new data directory or remove only this benchmark index explicitly."
        )
    target.mkdir(parents=True, exist_ok=True)
    b = tantivy.SchemaBuilder()
    b.add_text_field("docid", stored=True, tokenizer_name="raw")
    b.add_text_field("body", tokenizer_name="en_stem")
    index = tantivy.Index(b.build(), path=str(target))
    writer = index.writer(heap_size=64_000_000, num_threads=1)
    failed = []
    start = time.perf_counter()
    for docid, path in docs.items():
        if path.suffix.lower() not in TEXT_EXTENSIONS:
            continue
        try:
            body = path.read_text()
        except UnicodeError:
            failed.append(docid)
            continue
        writer.add_document(tantivy.Document(docid=[docid], body=[body]))
    writer.commit()
    writer.wait_merging_threads()
    result = {
        "ready": True,
        "manifest_sha256": digest(DATA / "corpora" / name / "manifest.json"),
        "preparation_ms": (time.perf_counter() - start) * 1000,
        "tantivy_version": tantivy.__version__,
        "analysis": "en_stem, default BM25, OR of analyzed query terms",
        "threads": 1,
        "failed_utf8": failed,
    }
    save(target / "ready.json", result)
    return result


class Tantivy:
    def __init__(self, name):
        import tantivy

        self.t = tantivy
        ready(name, "tantivy")
        self.index = tantivy.Index.open(str(state_dir(name, "tantivy")))
        self.searcher = self.index.searcher()
        self.analyzer = (
            tantivy.TextAnalyzerBuilder(tantivy.Tokenizer.simple())
            .filter(tantivy.Filter.lowercase())
            .filter(tantivy.Filter.stemmer("english"))
            .build()
        )

    def query(self, text):
        tokens = list(dict.fromkeys(self.analyzer.analyze(text)))
        if not tokens:
            return []
        query = self.t.Query.boolean_query(
            [
                (
                    self.t.Occur.Should,
                    self.t.Query.term_query(self.index.schema, "body", token, "freq"),
                )
                for token in tokens
            ]
        )
        return [
            self.searcher.doc(addr).to_dict()["docid"][0]
            for _, addr in self.searcher.search(query, limit=10).hits
        ]


class Rove:
    def __init__(self, name, threads=2):
        ready(name, "rove")
        self.name = name
        self.data = state_dir(name, "rove")
        self.reverse = {str(path): docid for docid, path in paths(name)[1].items()}
        self.temp = tempfile.TemporaryDirectory(prefix="rove-bench-")
        self.log = pathlib.Path(self.temp.name) / "daemon.log"
        self.output = self.log.open("wb")
        self.start = time.perf_counter()
        self.process = subprocess.Popen(
            [
                str(BIN),
                "--data-dir",
                str(self.data),
                "--threads",
                str(threads),
                "daemon",
            ],
            stdout=subprocess.DEVNULL,
            stderr=self.output,
        )
        try:
            for _ in range(1200):
                if self.process.poll() is not None:
                    raise RuntimeError(self.log.read_text())
                match = re.search(r"Rove ready: (\S+)", self.log.read_text())
                if match:
                    self.socket = match[1]
                    break
                time.sleep(0.05)
            else:
                raise RuntimeError("daemon startup exceeded 60 seconds")
        except BaseException:
            self.close()
            raise
        self.cold_start_ms = (time.perf_counter() - self.start) * 1000

    def query(self, text, mode="hybrid", cli=False):
        if cli:
            p, _ = command(
                [
                    BIN,
                    "--data-dir",
                    self.data,
                    "--mode",
                    mode,
                    "--limit",
                    "10",
                    "--json",
                    "--",
                    text,
                ]
            )
            if p.returncode:
                raise RuntimeError(p.stderr.decode(errors="replace"))
            response = json.loads(p.stdout)
        else:
            payload = (
                json.dumps(
                    {
                        "version": 1,
                        "query": text,
                        "mode": mode,
                        "limit": 10,
                        "directory": None,
                        "file_type": None,
                    }
                ).encode()
                + b"\n"
            )
            with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
                s.settimeout(120)
                s.connect(self.socket)
                s.sendall(payload)
                raw = s.makefile("rb").readline(2 * 1024 * 1024 + 1)
            envelope = json.loads(raw)
            if envelope.get("error"):
                raise RuntimeError(envelope["error"])
            response = envelope["response"]
        ranked = [
            self.reverse.get(r["path"], "unknown:" + r["path"])
            for r in response["results"]
        ]
        if any(p.startswith("unknown:") for p in ranked):
            raise RuntimeError(
                "Rove returned a path outside the selected corpus manifest"
            )
        return ranked, response["timings"]

    def close(self):
        if hasattr(self, "process") and self.process.poll() is None:
            self.process.send_signal(signal.SIGINT)
            self.process.wait(timeout=15)
        if hasattr(self, "output"):
            self.output.close()
        if hasattr(self, "temp"):
            self.temp.cleanup()

    def __enter__(self):
        return self

    def __exit__(self, *args):
        self.close()


def quality(name, limit=None, repeats=1):
    m = manifest(name)
    if not m["has_official_qrels"]:
        raise RuntimeError("No judged retrieval labels for this corpus")
    queries = json.loads((DATA / "corpora" / name / "queries.json").read_text())
    if limit:
        queries = queries[:limit]
    if not queries:
        raise RuntimeError("No queries")
    result = {
        "dataset": name,
        "official_test_queries": len(
            json.loads((DATA / "corpora" / name / "queries.json").read_text())
        ),
        "evaluated_queries": len(queries),
        "complete_official_test": not limit,
        "documents": m["document_count"],
        "systems": {},
        "rows": [],
        "comparison_scope": "Tantivy in-process native BM25 vs Rove socket/engine; latency transports differ and are labeled. Not a frontend speedup claim.",
    }
    systems = {}
    for system in ["tantivy-bm25", "rove-text", "rove-semantic", "rove-hybrid"]:
        metrics = {}
        times = []
        allrows = []
        bm = Tantivy(name) if system == "tantivy-bm25" else None
        ctx = Rove(name) if system.startswith("rove-") else contextlib.nullcontext(None)
        with ctx as engine:
            for warm in range(16):
                text = queries[warm % len(queries)]["query"]
                if engine:
                    engine.query(text, system.split("-")[1])
                else:
                    bm.query(text)
            for repeat in range(repeats):
                for q in queries:
                    t = time.perf_counter()
                    if engine:
                        ranked, stages = engine.query(q["query"], system.split("-")[1])
                    else:
                        ranked = bm.query(q["query"])
                        stages = None
                    ms = (time.perf_counter() - t) * 1000
                    times.append(ms)
                    values = score(ranked, q["qrels"])
                    metrics.setdefault(q["id"], values)
                    allrows.append(
                        {
                            "id": q["id"],
                            "repeat": repeat,
                            "query": q["query"],
                            "ranked_ids": ranked,
                            "metrics": values,
                            "elapsed_ms": ms,
                            "server_stages": stages,
                        }
                    )
            cold = engine.cold_start_ms if engine else None
        systems[system] = metrics
        result["systems"][system] = {
            "metrics": average(list(metrics.values())),
            "latency": quantiles(times),
            "measured_requests": len(times),
            "cold_daemon_ms": cold,
            "transport": "socket Python client"
            if system.startswith("rove-")
            else "in-process Python/native Tantivy",
            "rows": allrows,
        }
    result["provenance"] = provenance(name)
    result["paired_comparison_hybrid_minus_bm25"] = paired_ci(
        systems["rove-hybrid"], systems["tantivy-bm25"]
    )
    result["result_cache"] = False
    result["query_order"] = (
        "official query ID order; rerun with reversed system order before publication"
    )
    save(
        RESULTS
        / (f"quality-{name}-smoke-{limit}.json" if limit else f"quality-{name}.json"),
        result,
    )
    print(
        json.dumps(
            {k: v for k, v in result.items() if k not in ["systems", "rows"]}, indent=2
        )
    )
    print({k: v["metrics"] for k, v in result["systems"].items()})


def make_queries(name):
    m, docs = paths(name)
    rng = random.Random(42)
    entries = list(docs.items())
    rng.shuffle(entries)
    names = []
    seen = set()
    tokens = collections.defaultdict(set)
    confounded = set()
    view = DATA / "corpora" / name / "literal-view"
    eligible = 0
    for docid, path in entries:
        basename = path.name
        if re.fullmatch(r"[A-Za-z0-9_.-]{4,80}", basename) and basename not in seen:
            expected = [
                i for i, p in docs.items() if basename.lower() in str(p).lower()
            ]
            if len(expected) <= 10:
                names.append(
                    {
                        "id": f"name-{len(names):03}",
                        "query": basename,
                        "expected_ids": expected,
                    }
                )
            seen.add(basename)
        if path.suffix.lower() in TEXT_EXTENSIONS:
            try:
                body = path.read_text()
            except UnicodeError:
                continue
            if path.stat().st_size > 8 * 1024 * 1024:
                continue
            destination = view / path.relative_to(
                (DATA / "corpora" / name / "documents").resolve()
            )
            destination.parent.mkdir(parents=True, exist_ok=True)
            if not destination.exists() or destination.samefile(path):
                temp = destination.with_suffix(destination.suffix + ".copy")
                shutil.copy2(path, temp)
                temp.replace(destination)
            eligible += 1
            confounded.update(
                re.findall(r"(?<=_)[A-Za-z]{8,24}|[A-Za-z]{8,24}(?=_)", body.lower())
            )
            for word in set(re.findall(r"\b[A-Za-z]{8,24}\b", body.lower())):
                tokens[word].add(docid)
    candidates = [
        (word, ids)
        for word, ids in sorted(tokens.items())
        if 1 <= len(ids) <= 5 and word not in confounded
    ]
    rng.shuffle(candidates)
    literal = [
        {"id": f"text-{i:03}", "query": word, "expected_ids": sorted(ids)}
        for i, (word, ids) in enumerate(candidates[:100])
    ]
    names = names[:100]
    names += [
        {
            "id": "name-missing",
            "query": "rove_benchmark_absent_7e8b0f1a",
            "expected_ids": [],
        }
    ]
    literal += [
        {"id": "text-missing", "query": "rovebenchmarkabsentqzxwvu", "expected_ids": []}
    ]
    result = {
        "dataset": name,
        "seed": 42,
        "literal_root": "literal-view",
        "eligible_utf8_text_files": eligible,
        "filename": names,
        "literal": literal,
        "literal_scope": "Rare ASCII whole-word probes; full match-set parity checked, mismatches explicitly invalidate speed comparability. Not representative semantic questions.",
    }
    save(DATA / "corpora" / name / "probes.json", result)
    return result


def lexical(name, kind, repeats):
    m, docs = paths(name)
    root = DATA / "corpora" / name / "documents"
    reverse = {str(p): i for i, p in docs.items()}
    p = DATA / "corpora" / name / "probes.json"
    probes = json.loads(p.read_text()) if p.exists() else make_queries(name)
    queries = probes[kind]
    if kind == "literal":
        root = DATA / "corpora" / name / probes["literal_root"]
        reverse = {
            str(
                (
                    root
                    / p.relative_to((DATA / "corpora" / name / "documents").resolve())
                ).resolve()
            ): docid
            for docid, p in docs.items()
            if p.suffix.lower() in TEXT_EXTENSIONS
        }
    systems = (
        ["rove", "fd", "find", "spotlight"]
        if kind == "filename"
        else ["rove", "rg", "rga", "spotlight"]
    )
    result = {
        "dataset": name,
        "kind": kind,
        "warmup_queries": 16,
        "query_count": len(queries),
        "repeats": repeats,
        "output_limit": 10,
        "systems": {},
        "notes": [
            "Rove returns ranked top 10. Probe oracle permits <=10 known matches. External results are unranked native file lists.",
            "Exact set parity is required before any speed-ratio claim. Spotlight candidate lists are not Spotlight GUI rankings.",
            "Warm means model/OS caches are warm; rga extracted-text cache is also warmed. No query-result cache.",
        ],
    }
    for tool in systems:
        if tool == "spotlight":
            check = DATA / "corpora" / name / "spotlight.json"
            if not check.exists() or not json.loads(check.read_text()).get("ready"):
                result["systems"][tool] = {
                    "status": "index_not_verified",
                    "reason": "Run prepare-indexes or bench.py spotlight; no speed/coverage claim until verified",
                }
                continue
        if tool != "rove" and not TOOLS.get("mdfind" if tool == "spotlight" else tool):
            result["systems"][tool] = {"status": "unavailable"}
            continue
        state = []
        ctx = Rove(name) if tool == "rove" else contextlib.nullcontext(None)
        with ctx as engine:
            for i in range(16 + len(queries) * repeats):
                q = (
                    queries[(i - 16) % len(queries)]
                    if i >= 16
                    else queries[i % len(queries)]
                )
                term = q["query"]
                t = time.perf_counter()
                error = None
                if engine:
                    ranked, _ = engine.query(
                        term, "name" if kind == "filename" else "text", cli=True
                    )
                else:
                    if tool == "fd":
                        args = [
                            TOOLS["fd"],
                            "-F",
                            "-i",
                            "--no-ignore",
                            "--type",
                            "f",
                            "--print0",
                            term,
                            root,
                        ]
                    elif tool == "find":
                        args = [
                            TOOLS["find"],
                            root,
                            "-type",
                            "f",
                            "-iname",
                            "*" + term + "*",
                            "-print0",
                        ]
                    elif tool == "spotlight":
                        escaped = term.replace("\\", "\\\\").replace('"', '\\"')
                        field = (
                            "kMDItemFSName"
                            if kind == "filename"
                            else "kMDItemTextContent"
                        )
                        args = [
                            TOOLS["mdfind"],
                            "-0",
                            "-onlyin",
                            root,
                            f'{field} == "*{escaped}*"cd',
                        ]
                    else:
                        args = [
                            TOOLS[tool],
                            "-a",
                            "-i",
                            "-F",
                            "-w",
                            "-l",
                            "-0",
                            "--no-ignore",
                            "--iglob",
                            "*.py",
                            "--iglob",
                            "*.c",
                            "--iglob",
                            "*.h",
                            "--iglob",
                            "*.rst",
                            "--iglob",
                            "*.txt",
                            "--iglob",
                            "*.md",
                            "--iglob",
                            "*.markdown",
                            term,
                            root,
                        ]
                    proc, _ = command(args, 120)
                    if proc.returncode not in [0, 1]:
                        error = proc.stderr.decode(errors="replace")[:1000]
                    ranked = [
                        reverse.get(
                            str(pathlib.Path(os.fsdecode(x)).resolve()),
                            "unknown:" + os.fsdecode(x),
                        )
                        for x in proc.stdout.split(b"\0")
                        if x
                    ]
                elapsed = (time.perf_counter() - t) * 1000
                if i >= 16:
                    state.append(
                        {
                            "id": q["id"],
                            "query": term,
                            "elapsed_ms": elapsed,
                            "returned_ids": ranked[:10],
                            "total_returned": len(ranked),
                            "expected_ids": q["expected_ids"],
                            "set_parity": set(ranked) == set(q["expected_ids"]),
                            "error": error,
                        }
                    )
        result["systems"][tool] = {
            "status": "measured",
            "latency": quantiles([r["elapsed_ms"] for r in state]),
            "set_parity_queries": sum(
                r["set_parity"] and not r["error"] for r in state
            ),
            "measured_queries": len(state),
            "all_queries_comparable": all(
                r["set_parity"] and not r["error"] for r in state
            ),
            "rows": state,
        }
    result["provenance"] = provenance(name)
    save(RESULTS / f"{kind}-{name}.json", result)
    print(
        json.dumps(
            {
                k: {a: b for a, b in v.items() if a != "rows"}
                for k, v in result["systems"].items()
            },
            indent=2,
        )
    )


def restricted(args, source, output, include_model=False):
    # Raw Govdocs material is never opened in a GUI or allowed general user-data reads.
    reads = [
        str(source.resolve()),
        str(BIN),
        "/System",
        "/usr",
        "/Library",
        "/opt/homebrew",
        "/dev",
    ]
    writes = [str(output.resolve()), "/dev/null"]
    if include_model:
        reads += [str((PROJECT / ".rove/model").resolve()), str(output.resolve())]
    reads += ["/private/preboot", "/private/var/db/dyld"]
    # Preserve normal system-call permissions while denying networking and all
    # user-home reads outside the input allowlist and writes outside the output allowlist.
    profile = "(version 1) (allow default) (deny network*) "
    profile += (
        '(deny file-read-data (require-all (subpath "/Users") '
        + " ".join("(require-not (subpath " + json.dumps(p) + "))" for p in reads)
        + ")) "
    )
    profile += (
        "(deny file-write* (require-all "
        + " ".join("(require-not (subpath " + json.dumps(p) + "))" for p in writes)
        + "))"
    )
    return ["/usr/bin/sandbox-exec", "-p", profile, *args]


def extraction(name, limit):
    m, docs = paths(name)
    rows = []
    tempdir = DATA / "extraction-tmp"
    tempdir.mkdir(exist_ok=True)
    for docid, path in list(docs.items())[:limit]:
        if path.suffix.lower() != ".pdf":
            continue
        for tool in ["rove", "poppler"]:
            output = tempdir / "extracted.json"
            output.unlink(missing_ok=True)
            args = (
                [BIN, "__extract", path, output]
                if tool == "rove"
                else [TOOLS["pdftotext"], "-enc", "UTF-8", path, output]
            )
            try:

                def limits():
                    resource.setrlimit(
                        resource.RLIMIT_FSIZE, (16 * 1024 * 1024, 16 * 1024 * 1024)
                    )
                    resource.setrlimit(resource.RLIMIT_CPU, (10, 10))

                started = time.perf_counter()
                with (
                    tempfile.TemporaryFile(dir=tempdir) as stderr,
                    tempfile.TemporaryFile(dir=tempdir) as stdout,
                ):
                    proc = subprocess.run(
                        [str(a) for a in restricted(args, path.parent, tempdir)],
                        stdout=stdout,
                        stderr=stderr,
                        timeout=15,
                        preexec_fn=limits,
                    )
                    stderr.seek(0)
                    error_bytes = stderr.read(16384)
                ms = (time.perf_counter() - started) * 1000
                proc.stderr = error_bytes
                proc.stdout = b""
                if tool == "rove" and proc.returncode == 0:
                    value = json.loads(output.read_text())
                    text = value["text"]
                    pages = len(value["pages"])
                else:
                    text = (
                        output.read_text(errors="replace")
                        if output.exists() and output.stat().st_size <= 8 * 1024 * 1024
                        else ""
                    )
                    pages = None
                rows.append(
                    {
                        "id": docid,
                        "tool": tool,
                        "bytes": path.stat().st_size,
                        "elapsed_ms": ms,
                        "exit_code": proc.returncode,
                        "characters": len(text),
                        "pages": pages,
                        "empty": not text.strip(),
                        "text_sha256": hashlib.sha256(text.encode()).hexdigest(),
                        "error": proc.stderr.decode(errors="replace")[:2000],
                    }
                )
            except subprocess.TimeoutExpired:
                rows.append(
                    {
                        "id": docid,
                        "tool": tool,
                        "error": "15-second timeout",
                        "exit_code": None,
                    }
                )
    result = {
        "dataset": name,
        "rows": rows,
        "scope": "Native bounded PDF sample. Coverage/latency comparison only; Poppler is a reference extractor, not gold text. No semantic relevance labels. Restricted subprocesses; never open raw forensic files in GUI apps.",
    }
    result["provenance"] = provenance(name)
    save(RESULTS / f"extraction-{name}.json", result)
    print(
        {
            "files": len({r["id"] for r in rows}),
            "attempts": len(rows),
            "successful_nonempty": {
                t: sum(
                    r.get("exit_code") == 0 and not r.get("empty")
                    for r in rows
                    if r["tool"] == t
                )
                for t in ["rove", "poppler"]
            },
        }
    )


def latency(name, count):
    m = manifest(name)
    qfile = DATA / "corpora" / name / "queries.json"
    queries = (
        json.loads(qfile.read_text())
        if qfile.exists()
        else make_queries(name)["filename"]
    )
    rows = []
    with Rove(name) as engine:
        for mode in ["name", "text", "semantic", "hybrid"]:
            for transport in ["socket", "cli"]:
                for i in range(16 + count):
                    q = queries[i % len(queries)]
                    t = time.perf_counter()
                    _, stages = engine.query(q["query"], mode, cli=transport == "cli")
                    ms = (time.perf_counter() - t) * 1000
                    if i >= 16:
                        rows.append(
                            {
                                "query_id": q["id"],
                                "mode": mode,
                                "transport": transport,
                                "elapsed_ms": ms,
                                "stages": stages,
                            }
                        )
        cold = engine.cold_start_ms
    with sqlite3.connect(f"file:{engine.data}/index.sqlite3?mode=ro", uri=True) as c:
        chunks = c.execute("SELECT count(*) FROM chunks").fetchone()[0]
    report = {
        "dataset": name,
        "documents": m["document_count"],
        "chunks": chunks,
        "requests_per_mode_transport": count,
        "warmups_per_mode_transport": 16,
        "cold_daemon_ms": cold,
        "result_cache": False,
        "rows": rows,
        "summary": {
            mode: {
                transport: quantiles(
                    [
                        r["elapsed_ms"]
                        for r in rows
                        if r["mode"] == mode and r["transport"] == transport
                    ]
                )
                for transport in ["socket", "cli"]
            }
            for mode in ["name", "text", "semantic", "hybrid"]
        },
    }
    report["provenance"] = provenance(name)
    save(RESULTS / f"latency-{name}.json", report)
    print(json.dumps(report["summary"], indent=2))


def spotlight(name):
    m, docs = paths(name)
    root = DATA / "corpora" / name / "documents"
    p, ms = command(["/usr/bin/mdimport", "-i", root], 300)
    view = DATA / "corpora" / name / "literal-view"
    if view.exists():
        command(["/usr/bin/mdimport", "-i", view], 300)
    view = DATA / "corpora" / name / "literal-view"
    if view.exists():
        command(["/usr/bin/mdimport", "-i", view], 300)
    candidates = [p for p in docs.values() if re.fullmatch(r"[A-Za-z0-9_.-]+", p.name)][
        :10
    ]
    checks = []
    for path in candidates:
        result, _ = command(
            [TOOLS["mdfind"], "-onlyin", root, f'kMDItemFSName == "{path.name}"cd']
        )
        checks.append(
            {
                "file": str(path),
                "visible": str(path).encode() in result.stdout.splitlines(),
            }
        )
    result = {
        "import_exit_code": p.returncode,
        "import_ms": ms,
        "checks": checks,
        "ready": bool(checks) and all(c["visible"] for c in checks),
        "note": "mdfind is an unranked API candidate baseline; GUI ranking/user timing is a separate manual test. No global index rebuild requested.",
    }
    save(DATA / "corpora" / name / "spotlight.json", result)
    print(json.dumps(result, indent=2))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="action", required=True)
    sub.add_parser("doctor")
    for action in [
        "fetch",
        "index",
        "queries",
        "quality",
        "filename",
        "literal",
        "extraction",
        "latency",
        "spotlight",
    ]:
        p = sub.add_parser(action)
        p.add_argument("--dataset", choices=["all", *CONFIG["datasets"]], required=True)
        if action == "index":
            p.add_argument(
                "--engine", choices=["rove", "tantivy", "both"], default="both"
            )
            p.add_argument("--threads", type=int, default=2)
        if action in ["quality", "extraction"]:
            p.add_argument(
                "--limit", type=int, default=None if action == "quality" else 200
            )
        if action in ["quality", "filename", "literal"]:
            p.add_argument(
                "--repeats", type=int, default=1 if action == "quality" else 3
            )
        if action == "latency":
            p.add_argument("--count", type=int, default=200)
    args = parser.parse_args()
    RESULTS.mkdir(exist_ok=True)
    DATA.mkdir(exist_ok=True)
    if args.action == "doctor":
        doctor()
        return
    names = selected(args.dataset)
    if args.dataset == "all":
        if args.action == "quality":
            names = [n for n in names if CONFIG["datasets"][n]["kind"] == "beir"]
        if args.action in ["filename", "literal", "queries", "spotlight"]:
            names = [n for n in names if CONFIG["datasets"][n]["kind"] == "github"]
        if args.action == "extraction":
            names = [n for n in names if CONFIG["datasets"][n]["kind"] == "govdocs"]
        if args.action == "index":
            names = [n for n in names if CONFIG["datasets"][n]["kind"] != "govdocs"]
    with execution_lock():
        for name in names:
            if args.action == "fetch":
                print(
                    acquire(name, CONFIG["datasets"][name], DATA, CONFIG)[
                        "document_count"
                    ]
                )
            elif args.action == "index":
                if args.engine in ["rove", "both"]:
                    print(index_rove(name, args.threads))
                if args.engine in ["tantivy", "both"]:
                    print(index_tantivy(name))
            elif args.action == "queries":
                print(
                    {
                        k: len(v) if isinstance(v, list) else v
                        for k, v in make_queries(name).items()
                    }
                )
            elif args.action == "quality":
                quality(name, args.limit, args.repeats)
            elif args.action in ["filename", "literal"]:
                lexical(name, args.action, args.repeats)
            elif args.action == "extraction":
                extraction(name, args.limit)
            elif args.action == "latency":
                latency(name, args.count)
            elif args.action == "spotlight":
                spotlight(name)


if __name__ == "__main__":
    try:
        main()
    except (RuntimeError, subprocess.TimeoutExpired) as error:
        print(f"error: {error}", file=sys.stderr)
        raise SystemExit(1)
