"""Stress Rove on a large synthetic file tree and report what it cost.

    python3 scripts/stress.py --files 50000            # a laptop, a few minutes
    python3 scripts/stress.py --files 5000000 --keep   # a server, hours

The tree is built to be hostile as well as big: very wide and very deep folders, long,
Unicode and newline-containing names, empty and oversized files, binary data under text
extensions, symlink loops, unreadable folders, and build folders that must be skipped.
Most files are of types Rove indexes by name only, as on a real disk; --text sets the
share of text files, which are what make indexing slow, because every passage is
embedded.

Measured: first index, a no-change reindex, a reindex after changing 1% of files,
search latency per mode, peak memory of each step, and index size on disk. The tree and
index live in --work (default: a temporary folder) and are removed unless --keep.
"""

import argparse
import json
import os
import random
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
NAME_ONLY = ["jpg", "png", "mov", "zip", "xlsx", "psd", "mp3", "dmg", "sketch", "key"]
WORDS = (
    "budget invoice contract travel recipe garden thesis draft report summary meeting "
    "notes passport insurance mortgage salary project roadmap design review launch "
    "quarterly annual family wedding holiday flight hotel receipt tax medical lease"
).split()
MODEL_FILES = [
    "onnx/model.onnx",
    "tokenizer.json",
    "tokenizer_config.json",
    "special_tokens_map.json",
    "config.json",
    "manifest.json",
]


def sentence(rng):
    return " ".join(rng.choice(WORDS) for _ in range(rng.randint(8, 30))).capitalize() + "."


def build_tree(root, files, text_share, rng):
    """Writes `files` ordinary files plus the hostile cases; returns the text files."""
    texts = []
    made = 0
    # Ordinary files: folders of 1 to 200 entries, 1 to 8 levels deep.
    while made < files:
        depth = rng.randint(1, 8)
        folder = root.joinpath(*(f"{rng.choice(WORDS)}-{rng.randint(0, 999)}" for _ in range(depth)))
        folder.mkdir(parents=True, exist_ok=True)
        for _ in range(min(rng.randint(1, 200), files - made)):
            stem = f"{rng.choice(WORDS)} {rng.choice(WORDS)} {made}"
            if rng.random() < text_share:
                path = folder / f"{stem}.{rng.choice(['txt', 'md'])}"
                path.write_text("\n\n".join(sentence(rng) for _ in range(rng.randint(1, 6))))
                texts.append(path)
            else:
                path = folder / f"{stem}.{rng.choice(NAME_ONLY)}"
                path.write_bytes(os.urandom(rng.randint(0, 64)))
            made += 1
    hostile(root, rng)
    return texts


def hostile(root, rng):
    odd = root / "hostile"
    odd.mkdir()
    wide = odd / "wide"
    wide.mkdir()
    for i in range(20000):
        (wide / f"w{i}.dat").touch()
    deep = odd
    for i in range(200):
        deep = deep / f"d{i}"
    deep.mkdir(parents=True)
    (deep / "bottom of the well.txt").write_text("The deepest file says hello from the bottom.")
    names = ["ünïcödé 文件 📄.txt", "new\nline.txt", "tab\there.txt", "x" * 250 + ".txt", " leading space.txt"]
    for name in names:
        (odd / name).write_text(f"An awkwardly named file called {name!r}.")
    (odd / "empty.txt").touch()
    (odd / "binary.txt").write_bytes(os.urandom(4096))
    (odd / "invalid utf8.md").write_bytes(b"r\xe9sum\xe9 \xff\xfe text")
    # Written in pieces: a child's peak memory on Linux starts at this process's peak.
    with (odd / "huge.txt").open("wb") as huge:
        for _ in range(300):
            huge.write(b"a" * 2**20)
        huge.write(b"a")
    (odd / "fake.pdf").write_bytes(b"%PDF-1.7 not really")
    (odd / "fake.docx").write_bytes(b"PK\x03\x04 not really")
    os.symlink(odd, odd / "loop")
    os.symlink("/nonexistent/target", odd / "dangling.txt")
    locked = odd / "locked"
    locked.mkdir()
    (locked / "secret.txt").write_text("unreachable")
    locked.chmod(0)
    skipped = odd / "app" / "node_modules" / "left-pad"
    skipped.mkdir(parents=True)
    for i in range(1000):
        (skipped / f"index{i}.js").write_text("module.exports = 1;")


def churn(texts, rng, share=0.01):
    """Edits, renames and deletes `share` of the text files, a third each."""
    chosen = rng.sample(texts, max(3, int(len(texts) * share)))
    for i, path in enumerate(chosen):
        match i % 3:
            case 0:
                path.write_text(path.read_text() + "\n\n" + sentence(rng))
            case 1:
                path.rename(path.with_name("renamed " + path.name))
            case 2:
                path.unlink()
    return len(chosen)


def timed(cmd):
    """Runs `cmd`; returns seconds, peak RSS in bytes, and the finished process."""
    with tempfile.TemporaryFile() as out, tempfile.TemporaryFile() as err:
        started = time.monotonic()
        proc = subprocess.Popen(cmd, stdout=out, stderr=err)
        _, status, usage = os.wait4(proc.pid, 0)
        elapsed = time.monotonic() - started
        proc.returncode = os.waitstatus_to_exitcode(status)
        out.seek(0)
        err.seek(0)
        stdout, stderr = out.read().decode(errors="replace"), err.read().decode(errors="replace")
    # ru_maxrss is in bytes on macOS and in kilobytes on Linux.
    rss = usage.ru_maxrss * (1 if sys.platform == "darwin" else 1024)
    return elapsed, rss, subprocess.CompletedProcess(cmd, proc.returncode, stdout, stderr)


def rove(binary, data, *args):
    return [str(binary), "--data-dir", str(data), *args]


def index_step(name, binary, data, tree, report):
    seconds, rss, proc = timed(rove(binary, data, "index", str(tree)))
    try:
        stats = json.loads(proc.stderr[proc.stderr.index("{") : proc.stderr.rindex("}") + 1])
    except ValueError:
        stats = {"error": proc.stderr[-2000:]}
    report[name] = {"seconds": round(seconds, 1), "peak_rss_mb": rss and rss // 2**20, "exit": proc.returncode}
    report[name].update({k: stats.get(k) for k in ["files_seen", "updated", "unchanged", "removed", "chunks"]})
    report[name]["failures"] = len(stats.get("failures", []))
    print(f"{name}: {report[name]}", file=sys.stderr)


def disk_mb(path):
    return sum(f.stat().st_size for f in Path(path).rglob("*") if f.is_file() and not f.is_symlink()) // 2**20


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--files", type=int, default=50000)
    p.add_argument("--text", type=float, default=0.02, help="share of files with text to embed")
    p.add_argument("--model", type=Path, help="model folder [default: .rove-demo/model]")
    p.add_argument("--work", type=Path, help="where the tree and index go [default: temporary]")
    p.add_argument("--keep", action="store_true")
    p.add_argument("--seed", type=int, default=7)
    a = p.parse_args()

    binary = ROOT / "target/release/rove"
    model = (a.model or ROOT / ".rove-demo/model").resolve()
    if not binary.exists():
        sys.exit("build first: cargo build --release")
    if not (model / "manifest.json").exists():
        sys.exit(f"no model at {model}; pass --model")
    work = a.work or Path(tempfile.mkdtemp(prefix="rove-stress-"))
    tree, data = work / "tree", work / "data"
    rng = random.Random(a.seed)
    report = {"files": a.files, "text_share": a.text, "seed": a.seed, "machine": os.uname().machine}
    try:
        started = time.monotonic()
        texts = build_tree(tree, a.files, a.text, rng)
        report["tree_seconds"] = round(time.monotonic() - started, 1)
        report["text_files"] = len(texts)
        print(f"tree: {a.files} files ({len(texts)} text) in {report['tree_seconds']} s", file=sys.stderr)
        for f in MODEL_FILES:
            (data / "model" / f).parent.mkdir(parents=True, exist_ok=True)
            os.symlink(model / f, data / "model" / f)

        index_step("first_index", binary, data, tree, report)
        index_step("no_change_reindex", binary, data, tree, report)
        report["churned_files"] = churn(texts, rng)
        index_step("reindex_after_1pct_churn", binary, data, tree, report)
        report["index_disk_mb"] = disk_mb(data) - disk_mb(data / "model")

        seconds, rss, proc = timed(rove(binary, data, "bench", "--engine", "--runs", "200"))
        bench = json.loads(proc.stdout) if proc.returncode == 0 else {"error": proc.stderr[-2000:]}
        report["search"] = {
            r["mode"]: {"p50_ms": round(r["engine"]["p50_ms"], 1), "p95_ms": round(r["engine"]["p95_ms"], 1)}
            for r in bench.get("reports", [])
        }
        report["search_cold_load_ms"] = bench.get("cold_engine_load_ms")
        report["search_peak_rss_mb"] = rss and rss // 2**20
    finally:
        subprocess.run(rove(binary, data, "stop"), capture_output=True)
        locked = tree / "hostile" / "locked"
        if locked.exists():
            locked.chmod(0o700)
        if not a.keep:
            shutil.rmtree(work, ignore_errors=True)
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
