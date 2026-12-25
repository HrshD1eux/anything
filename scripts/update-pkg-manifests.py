#!/usr/bin/env python3
"""Update Scoop, Homebrew Cask, and Winget manifests from release SHA256SUMS.txt."""

from __future__ import annotations

import argparse
import datetime
import json
import re
from pathlib import Path


def load_sums(path: Path) -> dict[str, str]:
    out: dict[str, str] = {}
    for line in path.read_text(encoding="utf-8").splitlines():
        parts = line.strip().split()
        if len(parts) >= 2:
            digest = parts[0].strip().lower()
            name = parts[-1].lstrip("*")
            out[name] = digest
    return out


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("tag", help="Release tag (e.g. v0.3.1)")
    parser.add_argument("sums_file", help="Path to SHA256SUMS.txt")
    args = parser.parse_args()

    tag = args.tag
    ver = tag.lstrip("v")
    sums = load_sums(Path(args.sums_file))

    win_zip = f"Anything-{ver}-win64-portable.zip"
    win_setup = f"Anything-{ver}-win64-setup.exe"
    mac_dmg = f"Anything-{ver}-macos-arm64.dmg"

    # 1. Scoop bucket/anything.json
    scoop_path = Path("bucket/anything.json")
    if scoop_path.exists() and win_zip in sums:
        data = json.loads(scoop_path.read_text(encoding="utf-8"))
        data["version"] = ver
        data["architecture"]["64bit"]["url"] = (
            f"https://github.com/HrshD1eux/anything/releases/download/{tag}/{win_zip}"
        )
        data["architecture"]["64bit"]["hash"] = sums[win_zip]
        scoop_path.write_text(json.dumps(data, indent=4) + "\n", encoding="utf-8")
        print(f"Updated {scoop_path} -> {ver}")

    # 2. Homebrew Casks/anything.rb
    cask_path = Path("Casks/anything.rb")
    if cask_path.exists() and mac_dmg in sums:
        cask = f'''cask "anything" do
  version "{ver}"
  sha256 "{sums[mac_dmg]}"

  url "https://github.com/HrshD1eux/anything/releases/download/v#{{version}}/Anything-#{{version}}-macos-arm64.dmg"
  name "Anything"
  desc "Fast desktop file search, disk-usage analyzer, and BLAKE3 duplicate finder"
  homepage "https://hrshd1eux.github.io/anything/"

  app "Anything.app"
  binary "#{{appdir}}/Anything.app/Contents/MacOS/anything-cli"
  binary "#{{appdir}}/Anything.app/Contents/MacOS/anything-service"

  zap trash: [
    "~/Library/Application Support/Anything",
  ]
end
'''
        cask_path.write_text(cask, encoding="utf-8")
        print(f"Updated {cask_path} -> {ver}")

    # 3. Winget manifests
    wdir = Path("packaging/winget/HrshD1eux.Anything")
    if wdir.exists() and win_setup in sums:
        (wdir / "HrshD1eux.Anything.yaml").write_text(
            f"""# yaml-language-server: $schema=https://aka.ms/winget-manifest.version.1.9.0.schema.json
PackageIdentifier: HrshD1eux.Anything
PackageVersion: {ver}
DefaultLocale: en-US
ManifestType: version
ManifestVersion: 1.9.0
""",
            encoding="utf-8",
        )
        (wdir / "HrshD1eux.Anything.installer.yaml").write_text(
            f"""# yaml-language-server: $schema=https://aka.ms/winget-manifest.installer.1.9.0.schema.json
PackageIdentifier: HrshD1eux.Anything
PackageVersion: {ver}
Platform:
  - Windows.Desktop
MinimumOSVersion: 10.0.19041.0
InstallerType: inno
Scope: machine
InstallModes:
  - interactive
  - silent
  - silentWithProgress
UpgradeBehavior: install
AppsAndFeaturesEntries:
  - DisplayName: Anything
    Publisher: HrshD1eux
    ProductCode: com.hrshd1eux.anything_is1
Installers:
  - Architecture: x64
    InstallerUrl: https://github.com/HrshD1eux/anything/releases/download/{tag}/{win_setup}
    InstallerSha256: {sums[win_setup].upper()}
ManifestType: installer
ManifestVersion: 1.9.0
""",
            encoding="utf-8",
        )
        (wdir / "HrshD1eux.Anything.locale.en-US.yaml").write_text(
            f"""# yaml-language-server: $schema=https://aka.ms/winget-manifest.defaultLocale.1.9.0.schema.json
PackageIdentifier: HrshD1eux.Anything
PackageVersion: {ver}
PackageLocale: en-US
Publisher: HrshD1eux
PublisherUrl: https://hrshd1eux.github.io/anything/
PublisherSupportUrl: https://github.com/HrshD1eux/anything/issues
Author: HrshD1eux
PackageName: Anything
PackageUrl: https://hrshd1eux.github.io/anything/
License: GPL-3.0-only
LicenseUrl: https://github.com/HrshD1eux/anything/blob/main/LICENSE
Copyright: Copyright (C) 2026 HrshD1eux. All rights reserved.
ShortDescription: Fast desktop file search, disk-usage analyzer, and BLAKE3 duplicate finder.
Description: >-
  Anything indexes local NTFS volumes directly from the raw $MFT and tracks live filesystem
  changes through the NTFS USN Change Journal, paired with instant folder disk-usage analysis,
  scoped content search, fuzzy matching, and two-stage BLAKE3 duplicate detection.
Tags:
  - file-search
  - ntfs
  - disk-usage
  - duplicate-finder
  - rust
ReleaseNotesUrl: https://github.com/HrshD1eux/anything/releases/tag/{tag}
ManifestType: defaultLocale
ManifestVersion: 1.9.0
""",
            encoding="utf-8",
        )
        print(f"Updated Winget manifests -> {ver}")

    # 4. Keep static docs/ release fallbacks synchronized
    today = datetime.date.today().isoformat()
    docs_dir = Path("docs")
    if docs_dir.exists():
        cat_path = docs_dir / "catalog.json"
        if cat_path.exists():
            txt = cat_path.read_text(encoding="utf-8")
            txt = re.sub(r'"version":\s*"[^"]+"', f'"version": "{ver}"', txt, count=1)
            txt = re.sub(r"/releases/download/v\d+\.\d+\.\d+/([^/\"]+?)(?:_?\d+\.\d+\.\d+)(_amd64\.deb)",
                         rf"/releases/download/{tag}/\1{ver}\2", txt)
            txt = re.sub(r"/releases/download/v\d+\.\d+\.\d+/((?:Anything|anything)-)\d+\.\d+\.\d+",
                         rf"/releases/download/{tag}/\g<1>{ver}", txt)
            txt = re.sub(r"/releases/download/v\d+\.\d+\.\d+/(SHA256SUMS\.txt(?:\.sig)?|signing-pub\.pem)",
                         rf"/releases/download/{tag}/\1", txt)
            cat_path.write_text(txt, encoding="utf-8")
            print(f"Updated {cat_path} -> {ver}")

        idx_path = docs_dir / "index.html"
        if idx_path.exists():
            txt = idx_path.read_text(encoding="utf-8")
            txt = re.sub(r'"softwareVersion":\s*"\d+\.\d+\.\d+"', f'"softwareVersion": "{ver}"', txt)
            txt = re.sub(r'"dateModified":\s*"\d{4}-\d{2}-\d{2}"', f'"dateModified": "{today}"', txt)
            txt = re.sub(r"(<span class=\"js-rel-tag mono\">)v\d+\.\d+\.\d+(</span>)", rf"\g<1>{tag}\2", txt)
            txt = re.sub(r"(<strong>Direct )v\d+\.\d+\.\d+( Downloads)", rf"\g<1>{tag}\2", txt)
            txt = re.sub(r"(let currentTag = ')v\d+\.\d+\.\d+(')", rf"\g<1>{tag}\2", txt)
            txt = re.sub(r"/releases/download/v\d+\.\d+\.\d+/((?:Anything|anything)[_-])\d+\.\d+\.\d+",
                         rf"/releases/download/{tag}/\g<1>{ver}", txt)
            idx_path.write_text(txt, encoding="utf-8")
            print(f"Updated {idx_path} -> {ver}")

        llms_path = docs_dir / "llms.txt"
        if llms_path.exists():
            txt = re.sub(r"exact v\d+\.\d+\.\d+ release assets", f"exact {tag} release assets",
                         llms_path.read_text(encoding="utf-8"))
            llms_path.write_text(txt, encoding="utf-8")

        llms_full_path = docs_dir / "llms-full.txt"
        if llms_full_path.exists():
            txt = re.sub(r"(\*\*Current Version:\*\* `)\d+\.\d+\.\d+(`)", rf"\g<1>{ver}\2",
                         llms_full_path.read_text(encoding="utf-8"))
            llms_full_path.write_text(txt, encoding="utf-8")

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
