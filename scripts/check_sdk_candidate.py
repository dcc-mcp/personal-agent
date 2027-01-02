#!/usr/bin/env python3
"""Verify that a candidate SDK tag is clean, pinned and integration-safe."""

from __future__ import annotations

import argparse
import json
import re
import subprocess
import sys
from pathlib import Path

TAG_RE = re.compile(r"^v(\d+\.\d+\.\d+)-candidate\.(\d+)$")


def run(*args: str) -> str:
    result = subprocess.run(args, text=True, capture_output=True)
    if result.returncode != 0:
        raise SystemExit(f"command failed: {args}: {result.stderr.strip()}")
    return result.stdout.strip()


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--tag", required=True)
    args = parser.parse_args()

    match = TAG_RE.match(args.tag)
    if not match:
        raise SystemExit(f"expected vX.Y.Z-candidate.N tag, got {args.tag!r}")
    version = match.group(1)

    manifest = json.loads(Path(".release-please-manifest.json").read_text(encoding="utf-8"))
    if manifest.get(".") != version:
        raise SystemExit(f"manifest version {manifest.get('.')} != tag version {version}")

    cargo = Path("Cargo.toml").read_text(encoding="utf-8")
    if f'version = "{version}"' not in cargo:
        raise SystemExit(f"workspace Cargo.toml does not declare {version}")

    crate = Path("crates/personal-agent-core/Cargo.toml").read_text(encoding="utf-8")
    if "publish = false" not in crate:
        raise SystemExit("candidate crate must stay publish = false")

    if run("git", "rev-parse", f"refs/tags/{args.tag}^0") != run("git", "rev-parse", "HEAD"):
        raise SystemExit("tag does not resolve to the checked-out commit")

    status = run("git", "status", "--porcelain")
    if status:
        raise SystemExit(f"working tree is not clean: {status}")

    # Full feature matrix, including every documented example and integration test.
    subprocess.check_call(["cargo", "fmt", "--all", "--", "--check"])
    subprocess.check_call([
        "cargo", "clippy", "--workspace", "--all-targets", "--all-features",
        "--locked", "--", "-D", "warnings",
    ])
    for features in ("", "policy", "projection", "voice", "memory", "readiness", "kv-cache", "service", "http-adapter"):
        cmd = ["cargo", "test", "-p", "personal-agent-core", "--no-default-features", "--locked"]
        if features:
            cmd.extend(["--features", features])
        subprocess.check_call(cmd)
    subprocess.check_call(["cargo", "test", "--workspace", "--all-features", "--locked"])
    print(f"candidate {args.tag} verified")
    return 0


if __name__ == "__main__":
    sys.exit(main())
