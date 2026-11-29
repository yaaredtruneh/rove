"""Time what a person feels on a realistic synthetic home folder.

    python3 scripts/home.py --files 50000            # a few minutes to an hour
    python3 scripts/home.py --files 500000 --keep    # a heavy home, hours

The tree looks like a home folder: photos and music by year and album, code projects
(with skipped node_modules and .git), and documents by area and year as real PDF,
DOCX, Markdown and text files, plus a downloads folder. Only PDF, DOCX, Markdown, text
and Python/C sources have contents to embed; everything else is indexed by name.

Measured, in order:
- first index: time until a known PDF is findable by name (polled every 0.5 s through
  the real CLI, as a person typing would), time until the index run finishes;
- after `rove stop`: wall time of the first name search (which starts the daemon) and
  of the hybrid search right after it;
- warm search latency per mode, the daemon's resident memory, and index size.
"""

import argparse
import io
import json
import os
import random
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import zipfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from stress import MODEL_FILES, ROOT, disk_mb, rove, timed  # noqa: E402

PROSE = (
    "the a of to and in for on with as by at from that this we our you your it is was be "
    "will can should please note budget invoice contract travel recipe garden thesis "
    "draft report summary meeting notes passport insurance mortgage salary project "
    "roadmap design review launch quarterly annual family wedding holiday flight hotel "
    "receipt tax medical lease payment deadline schedule agreement policy account bank "
    "statement transfer refund warranty appointment doctor school course lecture exam "
    "grade research paper experiment results method analysis data model network energy "
    "climate water city house rent landlord tenant repair kitchen dinner chicken bread"
).split()
AREAS = ["Work", "Taxes", "Medical", "House", "School", "Travel", "Finance", "Recipes"]
CODE_TEXT = ["py", "c", "h"]
CODE_NAME_ONLY = ["js", "ts", "rs", "json", "go", "swift", "yaml", "toml"]


def sentence(rng, words=(8, 20)):
    return " ".join(rng.choice(PROSE) for _ in range(rng.randint(*words))).capitalize() + "."


def paragraph(rng):
    return " ".join(sentence(rng) for _ in range(rng.randint(2, 6)))


def pdf_bytes(pages):
    """A minimal valid PDF: one Helvetica text page per list of lines."""
    objects = [b"<< /Type /Catalog /Pages 2 0 R >>", None, b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"]
    kids = []
    for lines in pages:
        text = "".join(
            "(" + line.replace("\\", "\\\\").replace("(", "\\(").replace(")", "\\)") + ") Tj T* " for line in lines
        )
        stream = f"BT /F1 10 Tf 13 TL 50 760 Td {text}ET".encode()
        objects.append(b"<< /Length %d >>\nstream\n%s\nendstream" % (len(stream), stream))
        content = len(objects)
        objects.append(
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] "
            b"/Resources << /Font << /F1 3 0 R >> >> /Contents %d 0 R >>" % content
        )
        kids.append(len(objects))
    objects[1] = b"<< /Type /Pages /Kids [%s] /Count %d >>" % (
        b" ".join(b"%d 0 R" % k for k in kids),
        len(kids),
    )
    out = io.BytesIO()
    out.write(b"%PDF-1.4\n")
    offsets = []
    for i, body in enumerate(objects, 1):
        offsets.append(out.tell())
        out.write(b"%d 0 obj\n%s\nendobj\n" % (i, body))
    xref = out.tell()
    out.write(b"xref\n0 %d\n0000000000 65535 f \n" % (len(objects) + 1))
    out.write(b"".join(b"%010d 00000 n \n" % o for o in offsets))
    out.write(b"trailer\n<< /Size %d /Root 1 0 R >>\nstartxref\n%d\n%%%%EOF\n" % (len(objects) + 1, xref))
    return out.getvalue()


def docx_bytes(paragraphs):
    body = "".join(f"<w:p><w:r><w:t>{p}</w:t></w:r></w:p>" for p in paragraphs)
    out = io.BytesIO()
    with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED) as z:
        z.writestr(
            "[Content_Types].xml",
            '<?xml version="1.0"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/'
            'content-types"><Default Extension="xml" ContentType="application/xml"/></Types>',
        )
        z.writestr(
            "word/document.xml",
            '<?xml version="1.0"?><w:document xmlns:w="http://schemas.openxmlformats.org/'
            f'wordprocessingml/2006/main"><w:body>{body}</w:body></w:document>',
        )
    return out.getvalue()


def code(rng, ext):
    comment = "#" if ext == "py" else "//"
    lines = []
    for i in range(rng.randint(20, 150)):
        if i % 6 == 0:
            lines.append(f"{comment} {sentence(rng, (4, 12))}")
        elif ext == "py":
            lines.append(f"def {rng.choice(PROSE)}_{i}(x):\n    return x + {i}")
        else:
            lines.append(f"int {rng.choice(PROSE)}_{i}(int x) {{ return x + {i}; }}")
    return "\n".join(lines)


def document(path, rng):
    """Writes one document by its extension."""
    match path.suffix:
        case ".pdf":
            pages = [[sentence(rng, (6, 12)) for _ in range(25)] for _ in range(rng.randint(1, 3))]
            path.write_bytes(pdf_bytes(pages))
        case ".docx":
            path.write_bytes(docx_bytes([paragraph(rng) for _ in range(rng.randint(2, 6))]))
        case ".md" | ".txt":
            path.write_text(f"# {sentence(rng, (2, 6))}\n\n" + "\n\n".join(paragraph(rng) for _ in range(rng.randint(1, 3))))
        case _:
            path.write_bytes(os.urandom(rng.randint(0, 256)))


def build_home(root, files, rng):
    """Writes about `files` files; returns one PDF, to look for by name."""
    probe = None
    shares = [("photos", 0.45), ("music", 0.10), ("code", 0.20), ("documents", 0.17), ("downloads", 0.08)]
    for kind, share in shares:
        for i in range(int(files * share)):
            match kind:
                case "photos":
                    folder = root / "Pictures" / str(rng.randint(2012, 2026)) / f"{rng.randint(1, 12):02}"
                    path = folder / f"IMG_{i:05}.{rng.choice(['jpg', 'jpg', 'heic', 'png', 'mov'])}"
                case "music":
                    folder = root / "Music" / f"Artist {i // 120}" / f"Album {i // 12}"
                    path = folder / f"{i % 12 + 1:02} {sentence(rng, (1, 4))[:-1]}.mp3"
                case "code":
                    project = root / "Projects" / f"{rng.choice(PROSE)}-{i // 300}"
                    folder = project / rng.choice(["src", "src/core", "tests", "docs", "scripts"])
                    ext = rng.choice(CODE_TEXT) if rng.random() < 0.3 else rng.choice(CODE_NAME_ONLY)
                    path = folder / f"{rng.choice(PROSE)}_{i}.{ext}"
                case "documents":
                    folder = root / "Documents" / rng.choice(AREAS) / str(rng.randint(2016, 2026))
                    ext = rng.choices(["pdf", "docx", "md", "txt", "xlsx", "pptx"], [30, 15, 25, 15, 10, 5])[0]
                    path = folder / f"{sentence(rng, (2, 5))[:-1]} {i}.{ext}"
                case _:
                    folder = root / "Downloads"
                    ext = rng.choice(["zip", "dmg", "pkg", "pdf", "png", "csv"])
                    path = folder / f"{rng.choice(PROSE)}-{rng.choice(PROSE)}-{i}.{ext}"
            folder.mkdir(parents=True, exist_ok=True)
            if kind == "code" and path.suffix[1:] in CODE_TEXT:
                path.write_text(code(rng, path.suffix[1:]))
            elif kind in ("documents", "downloads"):
                document(path, rng)
                if path.suffix == ".pdf" and kind == "documents":
                    probe = path
            else:
                path.write_bytes(os.urandom(rng.randint(0, 64)))
    for project in (root / "Projects").iterdir():
        for skipped in ["node_modules/left-pad", ".git/objects"]:
            (project / skipped).mkdir(parents=True, exist_ok=True)
            for j in range(20):
                (project / skipped / f"{j}.js").write_text("module.exports = 1;")
    return probe


def search(binary, data, query, mode):
    """Wall seconds and results of one CLI search, or None while nothing is indexed."""
    started = time.monotonic()
    proc = subprocess.run(rove(binary, data, "--json", "--mode", mode, query), capture_output=True, text=True)
    if proc.returncode:
        return time.monotonic() - started, None
    return time.monotonic() - started, json.loads(proc.stdout)["results"]


def first_index(binary, data, tree, probe, report):
    """Indexes `tree` while polling for `probe` by name, as someone waiting would."""
    found = {}
    started = time.monotonic()

    def poll():
        while "names" not in found and "done" not in found:
            _, results = search(binary, data, probe.stem, "name")
            if results and results[0]["path"] == str(probe):
                found["names"] = time.monotonic() - started
            time.sleep(0.5)

    poller = threading.Thread(target=poll)
    poller.start()
    seconds, rss, proc = timed(rove(binary, data, "index", str(tree)))
    found["done"] = seconds
    poller.join()
    stats = json.loads(proc.stderr[proc.stderr.index("{") : proc.stderr.rindex("}") + 1])
    report["first_index"] = {
        "name_findable_s": round(found.get("names", seconds), 1),
        "finished_s": round(seconds, 1),
        "peak_rss_mb": rss // 2**20,
        "files_seen": stats["files_seen"],
        "chunks": stats["chunks"],
        "failures": len(stats["failures"]),
    }
    print(f"first_index: {report['first_index']}", file=sys.stderr)


def daemon_rss_mb(data):
    ps = subprocess.run(["ps", "-axo", "rss=,command="], capture_output=True, text=True).stdout
    for line in ps.splitlines():
        rss, _, command = line.strip().partition(" ")
        if str(data) in command and command.endswith(" daemon"):
            return int(rss) // 1024
    return None


def after_restart(binary, data, probe, report):
    subprocess.run(rove(binary, data, "stop"), capture_output=True)
    name_s, _ = search(binary, data, probe.stem, "name")
    hybrid_s, _ = search(binary, data, "landlord repair kitchen", "hybrid")
    report["after_restart"] = {"first_name_search_ms": round(name_s * 1000), "then_hybrid_ms": round(hybrid_s * 1000)}
    print(f"after_restart: {report['after_restart']}", file=sys.stderr)


def warm_search(binary, data, report):
    queries = ["tax receipt", "landlord kitchen repair", "IMG_00042", "flight hotel schedule", "budget"]
    report["warm_search_ms"] = {}
    for mode in ["name", "text", "semantic", "hybrid"]:
        times = sorted(search(binary, data, q, mode)[0] * 1000 for q in queries * 10)
        report["warm_search_ms"][mode] = {"p50": round(times[len(times) // 2]), "p95": round(times[int(len(times) * 0.95)])}
    report["daemon_rss_mb"] = daemon_rss_mb(data)


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--files", type=int, default=50000)
    p.add_argument("--model", type=Path, help="model folder [default: .rove-demo/model]")
    p.add_argument("--binary", type=Path, default=ROOT / "target/release/rove")
    p.add_argument("--work", type=Path, help="where the tree and index go [default: temporary]")
    p.add_argument("--keep", action="store_true")
    p.add_argument("--seed", type=int, default=7)
    a = p.parse_args()
    binary, model = a.binary.resolve(), (a.model or ROOT / ".rove-demo/model").resolve()
    if not binary.exists():
        sys.exit("build first: cargo build --release")
    if not (model / "manifest.json").exists():
        sys.exit(f"no model at {model}; pass --model")
    work = a.work or Path(tempfile.mkdtemp(prefix="rove-home-"))
    tree, data = work / "home", work / "data"
    rng = random.Random(a.seed)
    report = {"files": a.files, "seed": a.seed, "machine": os.uname().machine, "cpus": os.cpu_count()}
    try:
        started = time.monotonic()
        probe = build_home(tree, a.files, rng)
        report["tree_seconds"] = round(time.monotonic() - started, 1)
        print(f"tree: {a.files} files in {report['tree_seconds']} s", file=sys.stderr)
        for f in MODEL_FILES:
            (data / "model" / f).parent.mkdir(parents=True, exist_ok=True)
            os.symlink(model / f, data / "model" / f)
        first_index(binary, data, tree, probe, report)
        after_restart(binary, data, probe, report)
        warm_search(binary, data, report)
        report["index_disk_mb"] = disk_mb(data) - disk_mb(data / "model")
    finally:
        subprocess.run(rove(binary, data, "stop"), capture_output=True)
        if not a.keep:
            shutil.rmtree(work, ignore_errors=True)
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
