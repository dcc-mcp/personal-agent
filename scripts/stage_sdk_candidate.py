#!/usr/bin/env python3
"""Stage a reproducible, unpublished candidate source artifact with checksums."""

from __future__ import annotations

import argparse
import gzip
import hashlib
import io
import re
import subprocess
import tarfile
from pathlib import Path

TAG_RE = re.compile(r"^v(\d+\.\d+\.\d+)-candidate\.(\d+)$")
PREFIX = "personal-agent-core-"

FIXED_FILES = [
    "AGENTS.md",
    "CHANGELOG.md",
    "Cargo.lock",
    "Cargo.toml",
    "LICENSE",
    "README.md",
    "justfile",
    "release-please-config.json",
    ".release-please-manifest.json",
    "rust-toolchain.toml",
    "vx.lock",
    "vx.toml",
    "docs/architecture.md",
    "docs/sdk-consumer.md",
]


def tracked_source_files() -> list[str]:
    out = subprocess.check_output(["git", "ls-files"], text=True)
    files = sorted(line for line in out.splitlines() if line)
    return [
        f
        for f in files
        if f.startswith(("crates/personal-agent-core/", "examples/clean_consumer/"))
    ] + FIXED_FILES


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--tag", required=True)
    parser.add_argument("--output", default="dist")
    args = parser.parse_args()
    match = TAG_RE.match(args.tag)
    if not match:
        raise SystemExit(f"expected vX.Y.Z-candidate.N tag, got {args.tag!r}")

    dist = Path(args.output)
    dist.mkdir(parents=True, exist_ok=True)
    archive_name = f"{PREFIX}{args.tag.removeprefix('v')}.tar.gz"
    archive = dist / archive_name
    root = archive_name.removesuffix(".tar.gz")

    files = sorted(set(tracked_source_files()))
    with (
        archive.open("wb") as raw,
        gzip.GzipFile(filename="", mode="wb", fileobj=raw, mtime=0) as gz,
        tarfile.open(fileobj=gz, mode="w") as tar,
    ):
        for rel in files:
            path = Path(rel)
            if not path.is_file():
                raise SystemExit(f"missing tracked file: {rel}")
            content = path.read_bytes()
            info = tarfile.TarInfo(f"{root}/{rel}")
            info.size = len(content)
            info.mtime = 0
            info.mode = 0o644
            tar.addfile(info, io.BytesIO(content))

    digest = hashlib.sha256(archive.read_bytes()).hexdigest()
    checksums = f"{digest}  {archive_name}\n"
    (dist / "SHA256SUMS.txt").write_text(checksums, encoding="utf-8")
    print(checksums, end="")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
