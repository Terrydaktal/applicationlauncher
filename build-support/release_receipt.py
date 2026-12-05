"""Bind the gated observable builds to the shared declared-input receipt."""
import importlib.util
import json
import os
from pathlib import Path
import stat
import sys
import tempfile


REBUILD_TOKEN = "APPLICATIONLAUNCHER_RELEASE_BUILD_TOKEN"
BUILD_ENVIRONMENT = [
    "APP_VERSION_PYTHON", "AR", "CARGO_ENCODED_RUSTFLAGS", "CARGO_HOME", "CC", "CFLAGS",
    "CXX", "CXXFLAGS", "LD", "RUSTC", "RUSTC_WORKSPACE_WRAPPER", "RUSTC_WRAPPER",
    "RUSTFLAGS", "RUSTUP_TOOLCHAIN", "SOURCE_DATE_EPOCH",
]


def load_module(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    no_bytecode = sys.dont_write_bytecode
    try:
        sys.dont_write_bytecode = True
        spec.loader.exec_module(module)
    finally:
        sys.dont_write_bytecode = no_bytecode
    return module


class CargoOutputs:
    """Keep only the two relevant Cargo artifact events and readable diagnostics."""

    def __init__(self, expected):
        self.expected = expected
        self.outputs = {}
        self.pending = b""

    def feed(self, chunk):
        lines = (self.pending + chunk).split(b"\n")
        self.pending = lines.pop()
        if max(map(len, [*lines, self.pending])) > 2 * 1024 * 1024:
            raise ValueError("Cargo build output exceeds the line limit")
        diagnostic = bytearray()
        for line in lines:
            if not line.startswith(b'{"reason":'):
                diagnostic.extend(line + b"\n")
                continue
            event = json.loads(line)
            if event["reason"] == "compiler-message":
                diagnostic.extend((event["message"].get("rendered") or "").encode())
            elif event["reason"] == "compiler-artifact":
                name = event["target"]["name"]
                if name in self.expected and event["target"]["kind"] == ["bin"]:
                    if name in self.outputs:
                        raise ValueError(f"duplicate Cargo binary output: {name}")
                    self.outputs[name] = (event["executable"], event["fresh"])
        return diagnostic

    def verify(self):
        if self.pending or self.outputs.keys() != self.expected.keys():
            raise ValueError("Cargo did not report both complete release binary outputs")
        for name, (path, fresh) in self.outputs.items():
            if path != str(self.expected[name]) or fresh is not False:
                raise ValueError(f"Cargo did not compile the expected release binary: {name}")


class ReleaseReceipt:
    def __init__(self, root, local_dependencies, command, components):
        self.root = root
        self.local_dependencies = local_dependencies
        self.packages = local_dependencies(root)
        self.common = Path(os.path.commonpath([root, *(package for _, package in self.packages.values())]))
        _, metadata = self.packages["program-metadata"]
        self.shared = load_module("program_metadata_build_receipt", metadata / "build-support/build_receipt.py")
        self.components = components
        self.destination = root / "target/release"
        self.destinations = self.destination_stamps()
        self.command = self.shared.command_identity(command)
        self.environment = self.shared.environment_identity(BUILD_ENVIRONMENT)
        self.directories, self.before = self.observe()

    def relative(self, path):
        return self.shared.relative(path.relative_to(self.common).as_posix())

    def observe(self):
        if self.local_dependencies(self.root) != self.packages:
            raise ValueError("Cargo path dependencies changed during the release")
        _, fuzzy = self.packages["fuzzy-rank"]
        _, metadata = self.packages["program-metadata"]
        inputs = {
            self.relative(project / name)
            for project, names in (
                (self.root, ("Cargo.toml", "Cargo.lock", "APP-VERSION", "build.rs", "debuggability.toml")),
                (fuzzy, ("Cargo.toml", "APP-VERSION", "build.rs")),
                (metadata, ("Cargo.toml",)),
            )
            for name in names
        }
        for toolchain_file in ("rust-toolchain", "rust-toolchain.toml"):
            path = self.root / toolchain_file
            if os.path.lexists(path):
                inputs.add(self.relative(path))
        directories = sorted(self.relative(path) for path in (
            self.root / ".cargo", self.root / "kwin", fuzzy / "src", fuzzy / "build-support", metadata / "src",
        ) if os.path.lexists(path))

        # The build script deliberately ignores Python caches in these mixed
        # trees. Declare their regular source files individually so caches do
        # not enter the receipt's unfiltered recursive directory semantics.
        pending = [self.root / "src", self.root / "build-support"]
        visited = 0
        while pending:
            path = self.shared.no_links(self.common, self.relative(pending.pop()))
            with os.scandir(path) as entries:
                for entry in entries:
                    visited += 1
                    if visited > self.shared.MAX_FILES:
                        raise ValueError("release input traversal exceeds the inspection limit")
                    if entry.name in {".git", "__pycache__"} or Path(entry.name).suffix in {".pyc", ".pyo"}:
                        continue
                    child = Path(entry.path)
                    if entry.is_dir(follow_symlinks=False):
                        pending.append(child)
                    elif entry.is_file(follow_symlinks=False):
                        inputs.add(self.relative(child))
                    else:
                        raise ValueError(f"non-regular release input: {child}")
        return directories, self.shared.snapshot(self.common, sorted(inputs), directories)

    def destination_stamps(self):
        directory = self.shared.no_links(self.common, self.relative(self.destination), missing=True)
        if os.path.lexists(directory) and not stat.S_ISDIR(directory.lstat().st_mode):
            raise ValueError(f"invalid release directory: {directory}")
        result = {}
        for name in self.components:
            for suffix in ("", self.shared.SUFFIX):
                path = directory / (name + suffix)
                try:
                    info = path.lstat()
                except FileNotFoundError:
                    result[path] = None
                    continue
                if not stat.S_ISREG(info.st_mode) or info.st_uid not in (os.getuid(), 0) or (suffix and info.st_mode & 0o077):
                    raise ValueError(f"invalid release publication path: {path}")
                result[path] = self.shared.identity(info)
        return result

    def verify_inputs(self):
        if self.observe() != (self.directories, self.before):
            raise ValueError("declared release inputs changed between build start and publication")
        if self.shared.environment_identity(BUILD_ENVIRONMENT) != self.environment:
            raise ValueError("declared release build environment changed")
        self.shared.ensure_snapshot(self.common, self.before)

    def verify_artifacts(self, directory, verification):
        if verification["profile"] != "release-observable" or len(verification["artifacts"]) != len(self.components):
            raise ValueError("missing verification for the observable release pair")
        expected = {item["path"]: item["sha256"] for item in self.before.files}
        lock = expected[self.relative(self.root / "Cargo.lock")]
        result = {}
        for name, row in zip(self.components, verification["artifacts"], strict=True):
            path = directory / name
            identity = row["identity"]
            if row["path"] != str(path) or identity["artifact_profile"] != "release-observable":
                raise ValueError(f"verification refers to a different release artifact: {name}")
            embedded = identity["source_inputs"]
            inputs = {self.relative((self.root / item["path"]).resolve()): item["sha256"] for item in embedded}
            if len(inputs) != len(embedded) or inputs != expected or identity["actual_lock_sha256"] != lock:
                raise ValueError(f"linked inputs differ from the captured release inputs: {name}")
            result[path] = row["sha256"]
        return result

    def stage_artifact(self, source, packaged):
        self.shared.no_links(self.common, self.relative(source))
        descriptor = os.open(source, os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW | os.O_NONBLOCK)
        with os.fdopen(descriptor, "rb") as incoming:
            info = os.fstat(incoming.fileno())
            if not stat.S_ISREG(info.st_mode) or info.st_size > self.shared.MAX_ARTIFACT:
                raise ValueError(f"verified release artifact is not a bounded regular file: {source}")
            with packaged.open("xb") as copy:
                remaining = info.st_size
                while remaining:
                    chunk = incoming.read(min(remaining, 1024 * 1024))
                    if not chunk:
                        raise ValueError(f"verified release artifact was truncated: {source}")
                    copy.write(chunk)
                    remaining -= len(chunk)
            if self.shared.identity(info) != self.shared.identity(os.fstat(incoming.fileno())):
                raise ValueError(f"verified release artifact changed while copying: {source}")
            if self.shared.identity(info) != self.shared.identity(source.lstat()):
                raise ValueError(f"verified release artifact was replaced while copying: {source}")
        packaged.chmod(0o700)
        return self.shared.digest_file(packaged, self.shared.MAX_ARTIFACT)

    def publish(self, directory, verification):
        verified = self.verify_artifacts(directory, verification)
        if self.destination_stamps() != self.destinations:
            raise ValueError("release outputs changed independently during the build")
        self.destination.mkdir(mode=0o700, exist_ok=True)
        with tempfile.TemporaryDirectory(prefix=".observable-", dir=self.destination) as staging:
            ready = []
            for source, expected in verified.items():
                output = self.destination / source.name
                packaged = Path(staging) / source.name
                digest, info = self.stage_artifact(source, packaged)
                if digest != expected:
                    raise ValueError(f"verified release artifact changed before publication: {source}")
                receipt_path = packaged.with_name(packaged.name + self.shared.SUFFIX)
                value = self.shared.receipt_record(
                    self.relative(output), digest, info.st_size, self.before, self.directories,
                    self.command, self.environment,
                )
                self.shared.write_receipt(receipt_path, value)
                ready.extend(((packaged, output), (receipt_path, output.with_name(output.name + self.shared.SUFFIX))))

            self.verify_inputs()
            if self.destination_stamps() != self.destinations:
                raise ValueError("release outputs changed while preparing publication")
            # Stage and validate all four files before changing any destination.
            # A reader during the rename sequence (or after interruption) can
            # only accept a receipt whose hash identifies its selected image.
            for source, output in ready:
                os.replace(source, output)
