"""Exercise the actual release receipt publisher without building or running the app."""
import hashlib
import importlib.util
import json
from pathlib import Path
import shutil
import tempfile
import unittest
from unittest.mock import patch


ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location("release_receipt", ROOT / "build-support/release_receipt.py")
RELEASE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(RELEASE)
WORKSPACE = RELEASE.load_module("minimal_workspace", ROOT / "build-support/minimal_workspace.py")
COMPONENTS = ("applicationlauncher", "applicationlauncherd")
COMMAND = ["cargo", "build", "--offline", "--locked", "--release", "--bins"]


def sha256(data):
    return hashlib.sha256(data).hexdigest()


class CargoOutputTests(unittest.TestCase):
    def test_requires_both_freshly_linked_selected_outputs(self):
        expected = {name: Path("/build/release") / name for name in COMPONENTS}
        for fault in (None, "cached", "wrong-path", "missing"):
            with self.subTest(fault=fault):
                outputs = RELEASE.CargoOutputs(expected)
                for name, path in expected.items():
                    daemon = name == COMPONENTS[1]
                    if daemon and fault == "missing":
                        continue
                    line = (json.dumps(dict(
                        reason="compiler-artifact", target=dict(name=name, kind=["bin"]),
                        executable=str(Path("/wrong") / name if daemon and fault == "wrong-path" else path),
                        fresh=daemon and fault == "cached",
                    )) + "\n").encode()
                    outputs.feed(line[:15])
                    outputs.feed(line[15:])
                if fault:
                    with self.assertRaises(ValueError):
                        outputs.verify()
                else:
                    outputs.verify()


class ReleaseReceiptTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.common = Path(temporary.name)
        self.root = self.common / "application/applicationlauncher"
        self.artifacts = self.root / "target/release-profiles/release-observable"
        self.dist = self.root / "target/release"
        self.fuzzy = self.common / "fuzzy-rank"
        self.metadata = self.common / "application/program-metadata"
        self.write(self.root / "Cargo.toml", b'''[dependencies]
fuzzy-rank = { path = "../../fuzzy-rank" }
program-metadata = { version = "0.1.0", path = "../program-metadata" }
''')
        for name in ("APP-VERSION", "Cargo.lock", "build.rs", "debuggability.toml", ".cargo/config.toml",
                     "build-support/artifact_manifest.rs", "src/main.rs", "src/bin/applicationlauncherd.rs",
                     "kwin/feed.js"):
            self.write(self.root / name, name.encode())
        self.write(self.root / "src/__pycache__/old.pyc", b"not a source")
        for name in ("APP-VERSION", "Cargo.toml", "build.rs", "build-support/app_version.py", "src/lib.rs"):
            self.write(self.fuzzy / name, name.encode())
        for name in ("Cargo.toml", "src/lib.rs"):
            self.write(self.metadata / name, name.encode())
        source_helper = WORKSPACE.local_dependencies(ROOT)["program-metadata"][1] / "build-support/build_receipt.py"
        helper = self.metadata / "build-support/build_receipt.py"
        helper.parent.mkdir()
        shutil.copyfile(source_helper, helper)

        for name in COMPONENTS:
            self.write(self.dist / name, f"old {name}".encode())
            sidecar = self.dist / (name + ".program-build.json")
            self.write(sidecar, f"old receipt for {name}".encode())
            sidecar.chmod(0o600)
            self.write(self.artifacts / name, f"compressed {name}".encode())
        self.snapshot = self.final_contents()
        self.baseline = RELEASE.ReleaseReceipt(self.root, WORKSPACE.local_dependencies, COMMAND, COMPONENTS)
        self.verification = self.gate_output()

    @staticmethod
    def write(path, content):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(content)

    def final_contents(self):
        return {path.name: path.read_bytes() for path in self.dist.iterdir()}

    def gate_output(self):
        observed = {item["path"]: item["sha256"] for item in self.baseline.before.files}
        identity = dict(artifact_profile="release-observable", actual_lock_sha256=sha256((self.root / "Cargo.lock").read_bytes()),
                        source_inputs=[dict(path=str(self.common / name), sha256=digest) for name, digest in observed.items()])
        return dict(profile="release-observable", artifacts=[
            dict(path=str(path), sha256=sha256(path.read_bytes()), identity=dict(identity))
            for path in (self.artifacts / name for name in COMPONENTS)
        ])

    def test_receipts_bind_exact_published_pair_and_respective_byte_sizes(self):
        self.write(self.root / "src/__pycache__/updated.pyc", b"not a source either")
        self.baseline.publish(self.artifacts, self.verification)
        for name in COMPONENTS:
            path = self.dist / name
            receipt = self.baseline.shared.old_receipt(self.dist / (name + self.baseline.shared.SUFFIX))
            self.assertEqual(path.read_bytes(), (self.artifacts / name).read_bytes())
            self.assertEqual(receipt["artifact_sha256"], sha256(path.read_bytes()))
            self.assertEqual(receipt["artifact_size"], path.stat().st_size)
            self.assertEqual(receipt["input_root_depth"], 4)
            self.assertEqual(receipt["command_sha256"], self.baseline.shared.command_identity(COMMAND))
            paths = {item["path"] for item in receipt["files"]}
            self.assertIn("fuzzy-rank/src/lib.rs", paths)
            self.assertIn("application/program-metadata/src/lib.rs", paths)
            self.assertFalse(any("__pycache__" in path for path in paths))

    def test_rejects_a_wrong_compressed_daemon_before_replacing_either_output(self):
        self.write(self.artifacts / COMPONENTS[1], b"wrong daemon after gate")
        with self.assertRaisesRegex(ValueError, "verified release artifact changed"):
            self.baseline.publish(self.artifacts, self.verification)
        self.assertEqual(self.final_contents(), self.snapshot)

    def test_rejects_a_mixed_source_baseline_even_if_artifact_hashes_still_match(self):
        self.verification["artifacts"][1]["identity"]["source_inputs"] = []
        with self.assertRaisesRegex(ValueError, "linked inputs differ"):
            self.baseline.publish(self.artifacts, self.verification)
        self.assertEqual(self.final_contents(), self.snapshot)

    def test_rejects_new_source_between_build_and_publication(self):
        self.write(self.root / "src/new_source.rs", b"source added after Cargo")
        with self.assertRaisesRegex(ValueError, "declared release inputs changed"):
            self.baseline.publish(self.artifacts, self.verification)
        self.assertEqual(self.final_contents(), self.snapshot)

    def test_rejects_independent_destination_replacement(self):
        self.write(self.dist / COMPONENTS[0], b"separate Cargo build")
        actual = self.final_contents()
        with self.assertRaisesRegex(ValueError, "outputs changed independently"):
            self.baseline.publish(self.artifacts, self.verification)
        self.assertEqual(self.final_contents(), actual)

    def test_minimal_workspace_keeps_both_local_dependencies_at_the_actual_paths(self):
        import tomllib

        with patch.object(WORKSPACE, "ROOT", self.root):
            generated = WORKSPACE.prepare(self.root / "target/release-minimal-source")
        dependencies = tomllib.loads((generated / "Cargo.toml").read_text())["dependencies"]
        self.assertEqual(dependencies["fuzzy-rank"]["path"], str(self.fuzzy))
        self.assertEqual(dependencies["program-metadata"]["path"], str(self.metadata))


if __name__ == "__main__":
    unittest.main()
