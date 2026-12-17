#!/usr/bin/env python3
"""Generate structured Added / Fixed / Changed release notes from git history."""

from __future__ import annotations

import argparse
import re
import subprocess
from pathlib import Path


def git_lines(args: list[str]) -> list[str]:
    try:
        out = subprocess.check_output(["git", *args], stderr=subprocess.DEVNULL, text=True)
        return [l.strip() for l in out.splitlines() if l.strip()]
    except subprocess.CalledProcessError:
        return []


def main() -> int:
    parser = argparse.ArgumentParser(description="Generate categorized Markdown release notes")
    parser.add_argument("tag", help="Release tag being published (e.g. v0.2.1)")
    parser.add_argument("-o", "--output", default="RELEASE_NOTES.md", help="Output markdown file")
    args = parser.parse_args()

    tags = git_lines(["tag", "--sort=-v:refname", "--list", "v*"])
    prev_tag = None
    for t in tags:
        if t != args.tag:
            prev_tag = t
            break

    log_range = f"{prev_tag}..{args.tag}" if prev_tag else args.tag
    commits = git_lines(["log", log_range, "--no-merges", "--pretty=%h|%s"])
    if not commits and prev_tag:
        commits = git_lines(["log", args.tag, "-n", "10", "--no-merges", "--pretty=%h|%s"])

    added, fixed, changed = [], [], []
    conv_re = re.compile(r"^([a-zA-Z]+)(?:\(([^)]+)\))?(!)?:\s*(.+)$")

    for row in commits:
        sha, subject = row.split("|", 1)
        if subject.startswith("chore(release):"):
            continue
        m = conv_re.match(subject)
        if m:
            kind, scope, breaking, msg = m.groups()
            prefix = f"**{scope}:** " if scope else ""
            bullet = f"- {prefix}{msg} (`{sha}`)"
            k = kind.lower()
            if k == "feat" or breaking:
                added.append(bullet)
            elif k == "fix":
                fixed.append(bullet)
            else:
                changed.append(bullet)
        else:
            changed.append(f"- {subject} (`{sha}`)")

    ver = args.tag.lstrip("v")
    lines = [f"## What's New in Anything {args.tag}", ""]
    if prev_tag:
        lines.append(f"Changes since `{prev_tag}`:")
        lines.append("")

    if added:
        lines.extend(["### Added", *added, ""])
    if fixed:
        lines.extend(["### Fixed", *fixed, ""])
    if changed:
        lines.extend(["### Changed", *changed, ""])
    if not (added or fixed or changed):
        lines.extend(["### Changed", "- Maintenance and build improvements.", ""])

    lines.extend([
        "### Downloads",
        "",
        "| Platform | Setup / Installer | Portable Archive |",
        "|---|---|---|",
        f"| **Windows (x64)** | `Anything-{ver}-win64-setup.exe` | `Anything-{ver}-win64-portable.zip` |",
        f"| **macOS** | `Anything-{ver}-macos-<arch>.dmg` / `.pkg` | `Anything-{ver}-macos-<arch>-portable.tar.gz` / `.zip` |",
        f"| **Linux** | `anything_{ver}_amd64.deb` | `anything-{ver}-linux-x86_64.tar.gz` |",
        "",
        "Verify downloads using `SHA256SUMS.txt`.",
        "",
    ])

    Path(args.output).write_text("\n".join(lines), encoding="utf-8")
    print(f"Wrote {args.output} ({len(added)} added, {len(fixed)} fixed, {len(changed)} changed)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
