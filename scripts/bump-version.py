#!/usr/bin/env python3
"""Bump [workspace.package] version in Cargo.toml (auto | patch | minor | major | none)."""

from __future__ import annotations

import argparse
import os
import re
import subprocess
import sys
from pathlib import Path


CARGO_TOML = Path("Cargo.toml")
SEMVER_RE = re.compile(r'^version\s*=\s*"(\d+)\.(\d+)\.(\d+)"', re.MULTILINE)


def detect_bump_from_git() -> str:
    try:
        last_tag = subprocess.check_output(
            ["git", "describe", "--tags", "--abbrev=0", "--match", "v*"],
            stderr=subprocess.DEVNULL,
            text=True,
        ).strip()
        log_range = f"{last_tag}..HEAD"
    except subprocess.CalledProcessError:
        log_range = "HEAD"

    try:
        commits = subprocess.check_output(
            ["git", "log", log_range, "--pretty=%s%n%b"],
            stderr=subprocess.DEVNULL,
            text=True,
        )
    except subprocess.CalledProcessError:
        return "patch"

    if re.search(r"BREAKING CHANGE|\[major\]|^[a-zA-Z]+(\([^)]+\))?!:", commits, re.M):
        return "major"
    if re.search(r"\[minor\]|^[fF]eat(\([^)]+\))?:", commits, re.M):
        return "minor"
    return "patch"


def bump_semver(major: int, minor: int, patch: int, mode: str) -> tuple[int, int, int]:
    if mode == "major":
        return major + 1, 0, 0
    if mode == "minor":
        return major, minor + 1, 0
    if mode == "patch":
        return major, minor, patch + 1
    if mode == "none":
        return major, minor, patch
    raise ValueError(f"Unsupported bump mode: {mode}")


def main() -> int:
    parser = argparse.ArgumentParser(description="Bump workspace version in Cargo.toml")
    parser.add_argument(
        "mode",
        nargs="?",
        default="auto",
        choices=["auto", "patch", "minor", "major", "none"],
        help="Version bump strategy (default: auto from git commit conventions)",
    )
    parser.add_argument(
        "--update-lock",
        action="store_true",
        help="Refresh Cargo.lock via `cargo generate-lockfile` / `cargo metadata`",
    )
    parser.add_argument(
        "--dry-run",
        action="store_true",
        help="Print computed version without modifying Cargo.toml",
    )
    args = parser.parse_args()

    text = CARGO_TOML.read_text(encoding="utf-8")
    match = SEMVER_RE.search(text)
    if not match:
        print("Could not find [workspace.package] version in Cargo.toml", file=sys.stderr)
        return 1

    old_maj, old_min, old_pat = map(int, match.groups())
    old_ver = f"{old_maj}.{old_min}.{old_pat}"

    effective_mode = detect_bump_from_git() if args.mode == "auto" else args.mode
    new_maj, new_min, new_pat = bump_semver(old_maj, old_min, old_pat, effective_mode)
    new_ver = f"{new_maj}.{new_min}.{new_pat}"

    if not args.dry_run and new_ver != old_ver:
        updated = (
            text[: match.start()]
            + f'version = "{new_ver}"'
            + text[match.end() :]
        )
        CARGO_TOML.write_text(updated, encoding="utf-8")
        if args.update_lock:
            subprocess.run(["cargo", "metadata", "--format-version", "1"], stdout=subprocess.DEVNULL, check=True)

    print(f"version={new_ver}")
    print(f"tag=v{new_ver}")
    print(f"mode={effective_mode}")

    gh_out = os.environ.get("GITHUB_OUTPUT")
    if gh_out:
        with open(gh_out, "a", encoding="utf-8") as fh:
            fh.write(f"old_version={old_ver}\n")
            fh.write(f"version={new_ver}\n")
            fh.write(f"tag=v{new_ver}\n")
            fh.write(f"mode={effective_mode}\n")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
