#!/usr/bin/env python3
"""Write latest.json, which the in-app updater reads, for a prepared release.

Usage:
  scripts/create-latest-json.py --version <x.y.z> --repo <owner/name> \
      --assets-dir <dir> --notes <release-notes.md>

Prints the file. Every signature in the assets folder must belong to an entry
and every entry must have one: an entry without a signature is an update that
fails on the user's machine, and an artifact without an entry is one nobody
gets.
"""

import argparse
from datetime import datetime, timezone
import json
from pathlib import Path
import sys

# The updater looks for {os}-{arch}-{installer} and then for {os}-{arch}.
# Somebody who installed the .msi needs an .msi: the .exe would first ask to
# uninstall it.
PLATFORMS = {
    "darwin-x86_64": "LocalRouter_{version}_x64.app.tar.gz",
    "darwin-aarch64": "LocalRouter_{version}_aarch64.app.tar.gz",
    "linux-x86_64": "LocalRouter_{version}_amd64.AppImage",
    "linux-aarch64": "LocalRouter_{version}_aarch64.AppImage",
    "windows-x86_64": "LocalRouter_{version}_x64-setup.exe",
    "windows-x86_64-msi": "LocalRouter_{version}_x64_en-US.msi",
}


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--version", required=True)
    parser.add_argument("--repo", required=True)
    parser.add_argument("--assets-dir", required=True, type=Path)
    parser.add_argument("--notes", required=True, type=Path)
    options = parser.parse_args()

    base = f"https://github.com/{options.repo}/releases/download/v{options.version}"
    platforms, problems = {}, []
    unused = {path.name for path in options.assets_dir.glob("*.sig")}
    for platform, name in PLATFORMS.items():
        name = name.format(version=options.version)
        signature = options.assets_dir / f"{name}.sig"
        unused.discard(signature.name)
        text = signature.read_text().strip() if signature.is_file() else ""
        if not text or not (options.assets_dir / name).is_file():
            problems.append(f"{platform}: {name} or its signature is missing")
        platforms[platform] = {"signature": text, "url": f"{base}/{name}"}
    problems += [f"{name} belongs to no platform" for name in sorted(unused)]
    if problems:
        sys.exit("\n".join(problems))

    json.dump({
        "version": f"v{options.version}",
        "notes": options.notes.read_text(),
        "pub_date": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "platforms": platforms,
    }, sys.stdout, indent=2)
    print()


if __name__ == "__main__":
    main()
