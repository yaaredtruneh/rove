"""Bounded public-corpus acquisition. No source documents are executed or opened in GUI apps."""

import csv
import hashlib
import json
import pathlib
import shutil
import stat
import tarfile
import urllib.request
import zipfile

TEXT_EXTENSIONS = {".txt", ".md", ".markdown", ".py", ".rst", ".c", ".h"}


def save(path, value):
    path.parent.mkdir(parents=True, exist_ok=True)
    temp = path.with_suffix(path.suffix + ".tmp")
    temp.write_text(json.dumps(value, indent=2, ensure_ascii=False) + "\n")
    temp.replace(path)


def space(root, config, additional=0):
    root.mkdir(parents=True, exist_ok=True)
    free = shutil.disk_usage(root).free
    if free - additional < config["minimum_free_gib"] * 2**30:
        raise RuntimeError("Would leave less than minimum free disk headroom")
    used = sum(p.stat().st_size for p in root.rglob("*") if p.is_file())
    if used + additional > config["maximum_data_gib"] * 2**30:
        raise RuntimeError("Benchmark data budget exceeded")


def digest(path, algorithm="sha256"):
    h = hashlib.new(algorithm)
    with path.open("rb") as f:
        for block in iter(lambda: f.read(1024 * 1024), b""):
            h.update(block)
    return h.hexdigest()


def download(url, target, root, config, md5=None, sha256=None):
    if target.exists():
        if sha256 and digest(target) != sha256:
            raise RuntimeError("Existing archive SHA256 mismatch")
        if md5 and digest(target, "md5") != md5:
            raise RuntimeError(f"Existing archive checksum mismatch: {target}")
        return
    target.parent.mkdir(parents=True, exist_ok=True)
    temp = target.with_suffix(".download")
    request = urllib.request.Request(url, headers={"User-Agent": "RoveBench/1.0"})
    try:
        with (
            urllib.request.urlopen(request, timeout=60) as response,
            temp.open("wb") as f,
        ):
            length = int(response.headers.get("Content-Length", 0))
            space(root, config, length)
            total = 0
            while block := response.read(1024 * 1024):
                total += len(block)
                if total > 1024**3:
                    raise RuntimeError("Archive exceeds 1 GiB download cap")
                if total % (64 * 1024 * 1024) < 1024 * 1024:
                    space(root, config)
                f.write(block)
        if sha256 and digest(temp) != sha256:
            raise RuntimeError("Downloaded archive SHA256 mismatch")
        if md5 and digest(temp, "md5") != md5:
            raise RuntimeError("Downloaded archive checksum mismatch")
        temp.replace(target)
    except BaseException:
        temp.unlink(missing_ok=True)
        raise


def acquire(name, spec, root, config):
    dataset = root / "corpora" / name
    metadata = dataset / "manifest.json"
    if metadata.exists():
        value = json.loads(metadata.read_text())
        if spec.get("sha256") and value["archive_sha256"] != spec["sha256"]:
            raise RuntimeError("Prepared corpus does not match pinned archive")
        if any(
            not (dataset / d["path"]).is_file()
            or (dataset / d["path"]).stat().st_size != d["bytes"]
            for d in value["documents"]
        ):
            raise RuntimeError(
                "Prepared corpus has missing/changed files; use a fresh benchmark data directory"
            )
        return value
    dataset.mkdir(parents=True, exist_ok=True)
    archive = (
        root
        / "downloads"
        / (name + (".tar.gz" if spec["kind"] == "github" else ".zip"))
    )
    source = dict(spec)
    if spec["kind"] == "github":
        url = f"https://api.github.com/repos/{spec['repository']}/commits/{spec['ref']}"
        pinfile = root / "pins" / f"{name}.json"
        if spec.get("commit"):
            pin = {"sha": spec["commit"]}
        elif pinfile.exists():
            pin = json.loads(pinfile.read_text())
        else:
            pin = json.load(
                urllib.request.urlopen(
                    urllib.request.Request(
                        url, headers={"User-Agent": "RoveBench/1.0"}
                    ),
                    timeout=30,
                )
            )
            save(
                pinfile,
                {
                    "sha": pin["sha"],
                    "repository": spec["repository"],
                    "ref": spec["ref"],
                },
            )
        source["commit"] = pin["sha"]
        url = f"https://codeload.github.com/{spec['repository']}/tar.gz/{pin['sha']}"
    else:
        url = spec["url"]
    download(url, archive, root, config, spec.get("md5"), spec.get("sha256"))
    source["download_url"] = url
    source["archive_sha256"] = digest(archive)
    documents = []
    docs = dataset / "documents"
    docs.mkdir(exist_ok=True)
    if spec["kind"] == "beir":
        with zipfile.ZipFile(archive) as z:
            corpus = next(n for n in z.namelist() if n.endswith("/corpus.jsonl"))
            with z.open(corpus) as f:
                for i, line in enumerate(f):
                    row = json.loads(line)
                    docid = str(row["_id"])
                    key = hashlib.sha256(docid.encode()).hexdigest()
                    path = docs / f"{i // 1000:04d}" / (key + ".txt")
                    path.parent.mkdir(exist_ok=True)
                    body = (
                        str(row.get("title", "")) + "\n\n" + str(row.get("text", ""))
                    ).strip() + "\n"
                    path.write_text(body)
                    documents.append(
                        {
                            "id": docid,
                            "path": str(path.relative_to(dataset)),
                            "bytes": path.stat().st_size,
                        }
                    )
            queryfile = next(n for n in z.namelist() if n.endswith("/queries.jsonl"))
            queries = {}
            with z.open(queryfile) as f:
                for line in f:
                    row = json.loads(line)
                    queries[str(row["_id"])] = row["text"]
            qrelfile = next(n for n in z.namelist() if n.endswith("/qrels/test.tsv"))
            qrels = {}
            with z.open(qrelfile) as f:
                for row in csv.DictReader(
                    (line.decode() for line in f), delimiter="\t"
                ):
                    qrels.setdefault(row["query-id"], {})[row["corpus-id"]] = int(
                        row["score"]
                    )
            save(
                dataset / "queries.json",
                [
                    {"id": qid, "query": queries[qid], "qrels": rels, "split": "test"}
                    for qid, rels in sorted(qrels.items())
                ],
            )
        if len(documents) != spec["expected_documents"]:
            raise RuntimeError(f"Unexpected document count {name}: {len(documents)}")
    elif spec["kind"] == "github":
        with tarfile.open(archive, "r:gz") as tar:
            members = []
            for m in tar:
                parts = pathlib.PurePosixPath(m.name).parts[1:]
                if (
                    not parts
                    or not m.isfile()
                    or any(
                        p.startswith(".") or p in {"node_modules", "target"}
                        for p in parts
                    )
                ):
                    continue
                if ".." in parts or m.size > 20 * 1024 * 1024:
                    continue
                members.append((m, parts))
            space(root, config, sum(m.size for m, _ in members))
            for m, parts in members:
                path = docs.joinpath(*parts)
                path.parent.mkdir(parents=True, exist_ok=True)
                with tar.extractfile(m) as f, path.open("wb") as out:
                    shutil.copyfileobj(f, out)
                documents.append(
                    {
                        "id": "/".join(parts),
                        "path": str(path.relative_to(dataset)),
                        "bytes": m.size,
                    }
                )
    elif spec["kind"] == "govdocs":
        # Raw web/forensic corpus. Retain only bounded PDFs; never execute archive entries.
        with zipfile.ZipFile(archive) as z:
            entries = [
                m
                for m in z.infolist()
                if not m.is_dir()
                and pathlib.PurePosixPath(m.filename).suffix.lower() == ".pdf"
                and m.file_size <= spec["maximum_pdf_bytes"]
                and not stat.S_ISLNK(m.external_attr >> 16)
            ]
            entries = sorted(entries, key=lambda m: m.filename)[
                : spec["maximum_pdf_files"]
            ]
            space(root, config, sum(m.file_size for m in entries))
            for m in entries:
                key = pathlib.PurePosixPath(m.filename).name
                path = docs / key
                if path.exists():
                    raise RuntimeError("Duplicate native filename")
                with z.open(m) as f, path.open("wb") as out:
                    shutil.copyfileobj(f, out)
                path.chmod(0o600)
                documents.append(
                    {
                        "id": key,
                        "path": str(path.relative_to(dataset)),
                        "bytes": m.file_size,
                    }
                )
    source.update(
        {
            "name": name,
            "documents": documents,
            "document_count": len(documents),
            "document_bytes": sum(d["bytes"] for d in documents),
            "native_format": spec["kind"] != "beir",
            "has_official_qrels": spec["kind"] == "beir",
        }
    )
    save(metadata, source)
    space(root, config)
    return source
