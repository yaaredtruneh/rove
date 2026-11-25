import json
import pathlib
import tarfile
import tempfile
import unittest
import zipfile
import io
from unittest.mock import patch
import acquire
import bench
from metrics import score, paired_ci


class MetricsTest(unittest.TestCase):
    def test_graded_ranking_and_file_deduplication(self):
        labels = {"a": 2, "b": 1}
        ideal = score(["a", "a", "b"], labels)
        self.assertEqual(ideal["success@1"], 1)
        self.assertEqual(ideal["recall@10"], 1)
        self.assertAlmostEqual(ideal["ndcg@10"], 1)
        wrong = score(["x", "b", "a"], labels)
        self.assertEqual(wrong["mrr@10"], 0.5)
        self.assertLess(wrong["ndcg@10"], 1)
        self.assertEqual(score([], labels)["success@3"], 0)

    def test_paired_query_bootstrap(self):
        a = {str(i): {"success@3": 1} for i in range(20)}
        b = {str(i): {"success@3": 0} for i in range(20)}
        result = paired_ci(a, b, iterations=100)
        self.assertEqual(result["mean_difference"], 1)
        self.assertEqual(result["ci95"], [1, 1])
        self.assertIsNone(paired_ci({}, {}))


class AcquisitionTest(unittest.TestCase):
    def test_beir_labels_materialization_and_checksums(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "downloads").mkdir()
            archive = root / "downloads/sample.zip"
            with zipfile.ZipFile(archive, "w") as z:
                z.writestr(
                    "sample/corpus.jsonl",
                    '{"_id":"a/../id","title":"Title","text":"Original body"}\n{"_id":"b","title":"Other","text":"Text"}\n',
                )
                z.writestr("sample/queries.jsonl", '{"_id":"q","text":"find body"}\n')
                z.writestr(
                    "sample/qrels/test.tsv",
                    "query-id\tcorpus-id\tscore\nq\ta/../id\t2\n",
                )
            spec = {
                "kind": "beir",
                "url": "https://unused.invalid",
                "expected_documents": 2,
                "md5": acquire.digest(archive, "md5"),
            }
            config = {"minimum_free_gib": 0, "maximum_data_gib": 1}
            result = acquire.acquire("sample", spec, root, config)
            self.assertEqual(result["document_count"], 2)
            body = (
                root / "corpora/sample" / result["documents"][0]["path"]
            ).read_text()
            self.assertEqual(body, "Title\n\nOriginal body\n")
            self.assertNotIn("..", pathlib.Path(result["documents"][0]["path"]).parts)
            labels = json.loads((root / "corpora/sample/queries.json").read_text())
            self.assertEqual(labels[0]["qrels"], {"a/../id": 2})
            self.assertEqual(result["archive_sha256"], acquire.digest(archive))

    def test_tar_traversal_and_links_are_not_extracted(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            (root / "downloads").mkdir()
            (root / "pins").mkdir()
            acquire.save(root / "pins/repo.json", {"sha": "pinned"})
            with tarfile.open(root / "downloads/repo.tar.gz", "w:gz") as tar:
                for name in ["repo/good.py", "repo/../escape.py"]:
                    info = tarfile.TarInfo(name)
                    data = b"print(1)"
                    info.size = len(data)
                    tar.addfile(info, io.BytesIO(data))
                link = tarfile.TarInfo("repo/link.py")
                link.type = tarfile.SYMTYPE
                link.linkname = "/etc/passwd"
                tar.addfile(link)
            result = acquire.acquire(
                "repo",
                {"kind": "github", "repository": "x/y", "ref": "tag"},
                root,
                {"minimum_free_gib": 0, "maximum_data_gib": 1},
            )
            self.assertEqual([d["id"] for d in result["documents"]], ["good.py"])
            self.assertFalse((root / "corpora/escape.py").exists())

    def test_disk_headroom_guard(self):
        with tempfile.TemporaryDirectory() as tmp:
            with patch(
                "acquire.shutil.disk_usage",
                return_value=type("Usage", (), {"free": 1024})(),
            ):
                with self.assertRaises(RuntimeError):
                    acquire.space(
                        pathlib.Path(tmp),
                        {"minimum_free_gib": 1, "maximum_data_gib": 1},
                    )


class BaselineTest(unittest.TestCase):
    def test_independent_bm25_uses_word_stemming_and_original_ids(self):
        with tempfile.TemporaryDirectory() as tmp:
            data = pathlib.Path(tmp)
            folder = data / "corpora/tiny"
            docs = folder / "documents"
            docs.mkdir(parents=True)
            (docs / "a.txt").write_text("Birds are running through the forest.")
            (docs / "b.txt").write_text("Financial statements and taxation.")
            acquire.save(
                folder / "manifest.json",
                {
                    "kind": "beir",
                    "documents": [
                        {"id": "original-a", "path": "documents/a.txt"},
                        {"id": "original-b", "path": "documents/b.txt"},
                    ],
                },
            )
            with patch.object(bench, "DATA", data):
                bench.index_tantivy("tiny")
                baseline = bench.Tantivy("tiny")
                self.assertEqual(baseline.query("run bird")[0], "original-a")
                self.assertEqual(baseline.query("???"), [])

    def test_probe_generation_has_positive_queries_and_excludes_invalid_text(self):
        with tempfile.TemporaryDirectory() as tmp:
            data = pathlib.Path(tmp)
            folder = data / "corpora/tiny"
            docs = folder / "documents"
            docs.mkdir(parents=True)
            (docs / "a.py").write_text(
                "independentretrieval quasarfield underscoreunique"
            )
            (docs / "b.py").write_bytes(b"\xff")
            (docs / "c.py").write_text("prefix_underscoreunique")
            acquire.save(
                folder / "manifest.json",
                {
                    "kind": "github",
                    "documents": [
                        {"id": n, "path": "documents/" + n}
                        for n in ["a.py", "b.py", "c.py"]
                    ],
                },
            )
            with patch.object(bench, "DATA", data):
                q = bench.make_queries("tiny")
                words = {r["query"] for r in q["literal"]}
                self.assertIn("independentretrieval", words)
                self.assertNotIn("underscoreunique", words)
                self.assertEqual(q["eligible_utf8_text_files"], 2)
                self.assertTrue((folder / "literal-view/a.py").exists())
                self.assertEqual(
                    (folder / "literal-view/a.py").read_text(),
                    (docs / "a.py").read_text(),
                )
                self.assertFalse((folder / "literal-view/a.py").samefile(docs / "a.py"))
                self.assertFalse((folder / "literal-view/b.py").exists())

    @unittest.skipUnless(
        bench.BIN.exists() and bench.TOOLS["pdftotext"],
        "requires local built Rove and Poppler",
    )
    def test_restricted_native_extraction_on_benign_pdf(self):
        import shutil

        with tempfile.TemporaryDirectory() as tmp:
            data = pathlib.Path(tmp)
            folder = data / "corpora/native"
            docs = folder / "documents"
            docs.mkdir(parents=True)
            shutil.copy2(
                bench.PROJECT / "tests/fixtures/documents/archive-017.pdf",
                docs / "sample.pdf",
            )
            acquire.save(
                folder / "manifest.json",
                {
                    "kind": "govdocs",
                    "documents": [{"id": "sample", "path": "documents/sample.pdf"}],
                },
            )
            with (
                patch.object(bench, "DATA", data),
                patch.object(bench, "RESULTS", data / "results"),
            ):
                bench.extraction("native", 1)
            result = json.loads((data / "results/extraction-native.json").read_text())
            self.assertEqual(len(result["rows"]), 2)
            for row in result["rows"]:
                self.assertEqual(row["exit_code"], 0, row)
                self.assertGreater(row["characters"], 0)

    def test_restricted_profile_blocks_unselected_user_files_and_writes(self):
        import subprocess

        secret = bench.HERE / "data/profile-test-read.txt"
        forbidden = bench.HERE / "data/profile-test-write.txt"
        secret.write_text("benign profile test sentinel")
        try:
            with tempfile.TemporaryDirectory() as tmp:
                source = pathlib.Path(tmp) / "public"
                output = pathlib.Path(tmp) / "output"
                source.mkdir()
                output.mkdir()
                read = subprocess.run(
                    list(
                        map(str, bench.restricted(["/bin/cat", secret], source, output))
                    ),
                    capture_output=True,
                )
                self.assertNotEqual(read.returncode, 0)
                self.assertNotIn(b"benign profile test sentinel", read.stdout)
                write = subprocess.run(
                    list(
                        map(
                            str,
                            bench.restricted(
                                ["/usr/bin/touch", forbidden], source, output
                            ),
                        )
                    ),
                    capture_output=True,
                )
                self.assertNotEqual(write.returncode, 0)
                self.assertFalse(forbidden.exists())
        finally:
            secret.unlink(missing_ok=True)
            forbidden.unlink(missing_ok=True)

    def test_suite_preflight_does_not_build_missing_indexes(self):
        import suite
        import contextlib
        import sys

        with tempfile.TemporaryDirectory() as tmp:
            data = pathlib.Path(tmp)
            folder = data / "corpora/scifact"
            folder.mkdir(parents=True)
            (folder / "manifest.json").write_text("{}")
            with (
                patch.object(bench, "DATA", data),
                patch.object(sys, "argv", ["suite.py", "run", "--test", "T3"]),
                patch.object(suite, "run_child") as child,
                contextlib.redirect_stderr(io.StringIO()),
            ):
                with self.assertRaises(SystemExit) as stopped:
                    suite.main()
                self.assertEqual(stopped.exception.code, 2)
                child.assert_not_called()
                self.assertFalse((data / "indexes").exists())

    @unittest.skipUnless(
        (bench.PROJECT / ".rove/index.sqlite3").exists(),
        "requires prepared public demo cache; never builds an index",
    )
    def test_rove_adapter_reuses_existing_demo_without_indexing(self):
        import sqlite3
        import os

        source = bench.PROJECT / ".rove"
        with tempfile.TemporaryDirectory() as tmp:
            data = pathlib.Path(tmp).resolve()
            folder = data / "corpora/demo"
            folder.mkdir(parents=True)
            target = data / "indexes/rove/demo"
            target.mkdir(parents=True)
            with sqlite3.connect(
                f"file:{source}/index.sqlite3?mode=ro", uri=True
            ) as conn:
                documents = [
                    {"id": os.fsdecode(row[0]), "path": os.fsdecode(row[0])}
                    for row in conn.execute("SELECT path FROM files")
                ]
            acquire.save(folder / "manifest.json", {"documents": documents})
            (target / "index.sqlite3").symlink_to(source / "index.sqlite3")
            (target / "model").symlink_to(source / "model", target_is_directory=True)
            acquire.save(target / "ready.json", {"ready": True})
            with patch.object(bench, "DATA", data):
                with bench.Rove("demo") as engine:
                    ids, _ = engine.query("Princeton", "text")
                    self.assertTrue(any(i.endswith("resume.docx") for i in ids))
                    ids, _ = engine.query("profile.md", "name", cli=True)
                    self.assertEqual(len(ids), 1)
                    self.assertTrue(ids[0].endswith("profile.md"))
                    ids, _ = engine.query("index", "name", cli=True)
                    self.assertEqual(ids, [])

    def test_execution_lock_prevents_overlapping_measurements(self):
        with (
            tempfile.TemporaryDirectory() as tmp,
            patch.object(bench, "DATA", pathlib.Path(tmp)),
        ):
            with bench.execution_lock():
                with self.assertRaises(RuntimeError):
                    with bench.execution_lock():
                        pass


if __name__ == "__main__":
    unittest.main()
