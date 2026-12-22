"""CPU-only packaging regressions using temporary repositories and fake tools."""

import json
import os
from pathlib import Path
import plistlib
import subprocess
import tarfile
import tempfile
import tomllib
import unittest
import zipfile


ROOT = Path(__file__).resolve().parents[2]


class PackagingTests(unittest.TestCase):
    def test_tauri_rust_and_js_versions_share_a_minor_release(self):
        cargo_packages = tomllib.loads((ROOT / "Cargo.lock").read_text())["package"]
        rust_version = next(package["version"] for package in cargo_packages if package["name"] == "tauri")
        for lockfile in ("package-lock.json", "website/package-lock.json"):
            with self.subTest(lockfile=lockfile):
                packages = json.loads((ROOT / lockfile).read_text())["packages"]
                js_version = packages["node_modules/@tauri-apps/api"]["version"]
                self.assertEqual(
                    rust_version.split(".")[:2], js_version.split(".")[:2],
                    f"Tauri {rust_version} and @tauri-apps/api {js_version} are incompatible",
                )

    def test_unsigned_flatpak_writes_both_install_files(self):
        with tempfile.TemporaryDirectory() as temporary:
            base = Path(temporary)
            repo, source, binaries = (base / name for name in ("repo", "source", "bin"))
            (repo / "flatpak" / "objects").mkdir(parents=True)
            (source / "objects").mkdir(parents=True)
            binaries.mkdir()
            commands = {
                "ostree": "printf '%s\\n' app/ai.localrouter.app/x86_64/stable",
                "flatpak": "exit 0",
            }
            for name, body in commands.items():
                executable = binaries / name
                executable.write_text(f"#!/bin/sh\n{body}\n")
                executable.chmod(0o755)
            environment = os.environ.copy()
            environment.pop("APT_GPG_KEY_ID", None)
            environment["PATH"] = f"{binaries}{os.pathsep}{environment['PATH']}"
            result = subprocess.run(
                ["bash", str(ROOT / "packaging/linux-repo/build-flatpak-repo.sh"),
                 "--repo-dir", str(repo), "--src-repo", str(source)],
                env=environment, capture_output=True, text=True, timeout=10,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            for suffix in ("flatpakrepo", "flatpakref"):
                contents = (repo / "flatpak" / f"localrouter.{suffix}").read_text()
                self.assertIn("Url=https://packages.localrouter.ai/flatpak", contents)
                self.assertNotIn("GPGKey=", contents)
            self.assertTrue((repo / ".nojekyll").is_file())

    def test_invalid_retention_cannot_modify_repository(self):
        for keep in ("0", "-1", "all", "1.5"):
            with self.subTest(keep=keep), tempfile.TemporaryDirectory() as temporary:
                base = Path(temporary)
                assets, repo = base / "assets", base / "repo"
                assets.mkdir()
                repo.mkdir()
                (assets / "LocalRouter_1.2.3_amd64.deb").write_bytes(b"fixture")
                marker = repo / "keep.txt"
                marker.write_text("existing repository")
                result = subprocess.run(
                    ["bash", str(ROOT / "packaging/linux-repo/build-linux-repo.sh"),
                     "--version", "1.2.3", "--assets-dir", str(assets),
                     "--repo-dir", str(repo), "--keep", keep],
                    capture_output=True, text=True, timeout=10,
                )
                self.assertNotEqual(result.returncode, 0)
                self.assertIn("--keep must be a positive integer", result.stderr)
                self.assertEqual(list(repo.iterdir()), [marker])

    def package_server(self, base, program="localrouterd", **overrides):
        binaries, ui = base / "bin", base / "dist"
        for folder in (binaries, ui / "assets"):
            folder.mkdir(parents=True, exist_ok=True)
        (binaries / program).write_bytes(b"program")
        (ui / "index.html").write_text("<html>")
        (ui / "assets" / "app.js").write_text("1")
        options = {
            "version": "1.2.3", "target": "x86_64-unknown-linux-gnu", "binary-dir": binaries,
            "ui-dir": ui, "out-dir": base / "out", **overrides,
        }
        arguments = [str(part) for name, value in options.items() for part in (f"--{name}", value)]
        return subprocess.run(
            ["bash", str(ROOT / "scripts/package-server.sh"), *arguments],
            capture_output=True, text=True, timeout=30,
        )

    def test_server_archives_hold_program_ui_licenses_and_services(self):
        targets = {
            "x86_64-apple-darwin": "macos-x64.tar.gz",
            "aarch64-apple-darwin": "macos-arm64.tar.gz",
            "x86_64-unknown-linux-gnu": "linux-x64.tar.gz",
            "aarch64-unknown-linux-gnu": "linux-arm64.tar.gz",
            "x86_64-pc-windows-msvc": "windows-x64.zip",
        }
        for target, suffix in targets.items():
            with self.subTest(target=target), tempfile.TemporaryDirectory() as temporary:
                program = "localrouterd.exe" if suffix.endswith(".zip") else "localrouterd"
                result = self.package_server(Path(temporary), program, target=target)
                self.assertEqual(result.returncode, 0, result.stderr)
                archive = Path(result.stdout.strip())
                self.assertEqual(archive.name, f"localrouterd-1.2.3-{suffix}")
                if suffix.endswith(".zip"):
                    with zipfile.ZipFile(archive) as contents:
                        names = set(contents.namelist())
                else:
                    with tarfile.open(archive) as contents:
                        names = set(contents.getnames())
                        member = contents.getmember(f"localrouterd-1.2.3-{suffix.split('.')[0]}/{program}")
                        self.assertEqual((member.mode & 0o777, member.uid, member.gid), (0o755, 0, 0))
                root = f"localrouterd-1.2.3-{suffix.split('.')[0]}"
                expected = {
                    program, "LICENSE", "THIRD-PARTY-LICENSES.md", "ui/index.html", "ui/assets/app.js",
                    "service/localrouterd.service", "service/ai.localrouter.localrouterd.plist",
                }
                self.assertLessEqual({f"{root}/{name}" for name in expected}, names)
                self.assertEqual({name.split("/")[0] for name in names}, {root})
                self.assertFalse([name for name in names if "/._" in name])

    def test_incomplete_server_archives_are_refused(self):
        with tempfile.TemporaryDirectory() as temporary:
            base = Path(temporary)
            (base / "empty").mkdir()
            cases = {
                "no built frontend": {"ui-dir": base / "empty"},
                "no localrouterd": {"binary-dir": base / "empty"},
                "without a leading 'v'": {"version": "v1.2.3"},
                "unsupported target": {"target": "riscv64gc-unknown-linux-gnu"},
            }
            for message, overrides in cases.items():
                with self.subTest(message=message):
                    result = self.package_server(base, **overrides)
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn(message, result.stderr)
            self.assertFalse((base / "out").exists())

    def test_service_examples_start_the_documented_path(self):
        service = ROOT / "packaging/service"
        program = "/opt/localrouterd/localrouterd"
        agent = plistlib.loads((service / "ai.localrouter.localrouterd.plist").read_bytes())
        self.assertEqual(agent["Label"], "ai.localrouter.localrouterd")
        self.assertEqual(agent["ProgramArguments"], [program])
        unit = (service / "localrouterd.service").read_text().splitlines()
        self.assertIn(f"ExecStart={program}", unit)
        self.assertIn(program, (service / "README.md").read_text())

    def test_consumers_use_the_server_archive_names(self):
        for name in ("Dockerfile.server", ".github/workflows/docker.yml", "scripts/publish-packages.sh"):
            text = (ROOT / name).read_text()
            for arch in ("x64", "arm64"):
                with self.subTest(file=name, arch=arch):
                    self.assertRegex(text, rf"localrouterd-\S*linux-{arch}\.tar\.gz")

    def test_nix_pin_covers_the_app_and_the_server(self):
        with tempfile.TemporaryDirectory() as temporary:
            base = Path(temporary)
            assets, out = base / "assets", base / "out"
            assets.mkdir()
            for name in ("LocalRouter_1.2.3_amd64.deb", "LocalRouter_1.2.3_arm64.deb",
                         "localrouterd-1.2.3-linux-x64.tar.gz", "localrouterd-1.2.3-linux-arm64.tar.gz"):
                (assets / name).write_text(name)
            result = subprocess.run(
                ["bash", str(ROOT / "scripts/publish-packages.sh"), "--version", "1.2.3",
                 "--only", "nix", "--assets-dir", str(assets), "--out-dir", str(out)],
                capture_output=True, text=True, timeout=30,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            pin = json.loads((out / "nix/sources.json").read_text())
            self.assertEqual(pin["version"], "1.2.3")
            hashes = [*pin["sha256"].values(), *pin["localrouterdSha256"].values()]
            self.assertEqual(len(set(hashes)), 4)


if __name__ == "__main__":
    unittest.main()
