#!/usr/bin/env python3
"""Stage a reproducible, unpublished candidate source artifact with checksums."""

from __future__ import annotations

import argparse
import gzip
import hashlib
import io
import json
import tomllib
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


def git_bytes(*args: str) -> bytes:
    return subprocess.check_output(["git", *args])


def tracked_source_files(commit: str) -> list[str]:
    out = git_bytes("ls-tree", "-r", "--name-only", commit).decode("utf-8")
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

    # Export the immutable Git tree, never platform-dependent checkout bytes
    # or uncommitted edits. Source-only candidate labels do not create tags.
    commit = git_bytes("rev-parse", "HEAD").decode("ascii").strip()
    workspace = tomllib.loads(git_bytes("show", f"{commit}:Cargo.toml").decode("utf-8"))
    package = tomllib.loads(
        git_bytes("show", f"{commit}:crates/personal-agent-core/Cargo.toml").decode("utf-8")
    )["package"]
    version = workspace["workspace"]["package"]["version"]
    if version != match.group(1) or package.get("publish") is not False:
        raise SystemExit("candidate label must match the workspace version and publish = false")
    provenance = {
        "candidate": args.tag,
        "sdk_version": version,
        "source_commit": commit,
        "published": False,
        "metadata": package["metadata"]["personal_agent_sdk"],
    }

    dist = Path(args.output)
    dist.mkdir(parents=True, exist_ok=True)
    archive_name = f"{PREFIX}{args.tag.removeprefix('v')}.tar.gz"
    archive = dist / archive_name
    root = archive_name.removesuffix(".tar.gz")

    files = sorted(set(tracked_source_files(commit)))
    with (
        archive.open("wb") as raw,
        gzip.GzipFile(filename="", mode="wb", fileobj=raw, mtime=0) as gz,
        tarfile.open(fileobj=gz, mode="w") as tar,
    ):
        for rel in files:
            content = git_bytes("show", f"{commit}:{rel}")
            info = tarfile.TarInfo(f"{root}/{rel}")
            info.size = len(content)
            info.mtime = 0
            info.mode = 0o644
            tar.addfile(info, io.BytesIO(content))
        content = (json.dumps(provenance, sort_keys=True, indent=2) + "\n").encode("utf-8")
        info = tarfile.TarInfo(f"{root}/SOURCE_PROVENANCE.json")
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
