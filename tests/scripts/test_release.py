"""Release workflow, updater manifest, container tags, release notes and docs."""

import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[2]
WORKFLOWS = ROOT / ".github" / "workflows"
VERSION = "1.2.3"


def modern_bash():
    """A bash with associative arrays and mapfile, as the release runner has."""
    for candidate in ("bash", "/opt/homebrew/bin/bash", "/usr/local/bin/bash"):
        path = shutil.which(candidate)
        if path and subprocess.run([path, "-c", "((BASH_VERSINFO[0] >= 4))"]).returncode == 0:
            return path
    return None


class UpdaterManifestTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.assets = Path(temporary.name) / "assets"
        self.assets.mkdir()
        self.notes = Path(temporary.name) / "notes.md"
        self.notes.write_text('## Fixes\n- a "quoted" one\n')
        for name in (
            "x64.app.tar.gz", "aarch64.app.tar.gz", "amd64.AppImage",
            "aarch64.AppImage", "x64-setup.exe", "x64_en-US.msi",
        ):
            (self.assets / f"LocalRouter_{VERSION}_{name}").touch()
            (self.assets / f"LocalRouter_{VERSION}_{name}.sig").write_text(f"signed {name}\n")

    def run_script(self):
        return subprocess.run(
            [sys.executable, str(ROOT / "scripts/create-latest-json.py"),
             "--version", VERSION, "--repo", "LocalRouter/LocalRouter",
             "--assets-dir", str(self.assets), "--notes", str(self.notes)],
            capture_output=True, text=True, timeout=30,
        )

    def test_every_installer_gets_an_update_of_its_own_kind(self):
        result = self.run_script()
        self.assertEqual(result.returncode, 0, result.stderr)
        manifest = json.loads(result.stdout)
        self.assertEqual(manifest["version"], f"v{VERSION}")
        self.assertEqual(manifest["notes"], self.notes.read_text())
        self.assertEqual(manifest["platforms"]["windows-x86_64-msi"], {
            "signature": "signed x64_en-US.msi",
            "url": "https://github.com/LocalRouter/LocalRouter/releases/download/"
                   f"v{VERSION}/LocalRouter_{VERSION}_x64_en-US.msi",
        })
        self.assertTrue(manifest["platforms"]["windows-x86_64"]["url"].endswith("-setup.exe"))
        self.assertEqual(len(manifest["platforms"]), 6)

    def test_an_unsigned_artifact_stops_the_release(self):
        signature = self.assets / f"LocalRouter_{VERSION}_x64_en-US.msi.sig"
        for break_it in (lambda: signature.write_text(""), signature.unlink):
            break_it()
            result = self.run_script()
            self.assertNotEqual(result.returncode, 0)
            self.assertIn("windows-x86_64-msi", result.stderr)

    def test_an_artifact_without_a_platform_stops_the_release(self):
        (self.assets / f"LocalRouter_{VERSION}_arm64-setup.exe.sig").write_text("signed")
        result = self.run_script()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("arm64-setup.exe.sig belongs to no platform", result.stderr)


class DockerTagTests(unittest.TestCase):
    def tags(self, version, latest, *suffix):
        result = subprocess.run(
            ["bash", str(ROOT / "scripts/docker-tags.sh"), "img", version, latest, *suffix],
            capture_output=True, text=True, timeout=30,
        )
        return result.returncode, result.stdout.strip()

    def test_only_the_latest_release_becomes_latest(self):
        self.assertEqual(self.tags("1.2.3", "v1.2.3"), (0, "img:1.2.3,img:v1.2.3,img:latest"))
        self.assertEqual(self.tags("1.2.2", "v1.2.3"), (0, "img:1.2.2,img:v1.2.2"))
        self.assertEqual(
            self.tags("1.3.0-beta.1", "v1.2.3"), (0, "img:1.3.0-beta.1,img:v1.3.0-beta.1"))

    def test_the_server_image_follows_the_same_rule(self):
        self.assertEqual(
            self.tags("1.2.3", "v1.2.3", "-server"),
            (0, "img:1.2.3-server,img:v1.2.3-server,img:latest-server"))
        self.assertEqual(
            self.tags("1.3.0-beta.1", "v1.2.3", "-server"),
            (0, "img:1.3.0-beta.1-server,img:v1.3.0-beta.1-server"))

    def test_an_unknown_latest_release_is_an_error(self):
        self.assertNotEqual(self.tags("1.2.3", "")[0], 0)

    def test_both_images_use_the_script(self):
        workflow = (WORKFLOWS / "docker.yml").read_text()
        self.assertEqual(workflow.count("$(scripts/docker-tags.sh "), 2)
        self.assertNotIn(":latest\"", workflow)


class WorkflowTests(unittest.TestCase):
    def test_outside_actions_are_pinned_where_secrets_are(self):
        for name in ("release.yml", "docker.yml"):
            uses = re.findall(r"uses:\s*(\S+)", (WORKFLOWS / name).read_text())
            outside = [action for action in uses if not action.startswith("actions/")]
            self.assertTrue(outside)
            for action in outside:
                with self.subTest(workflow=name, action=action):
                    self.assertRegex(action, r"@[0-9a-f]{40}$")

    def test_release_jobs_only_read_unless_they_ask(self):
        workflow = (WORKFLOWS / "release.yml").read_text()
        self.assertRegex(workflow, r"(?m)^permissions:\n  contents: read\n")
        jobs = dict(re.findall(
            r"(?ms)^  ([a-z-]+):\n(.*?)(?=^  [a-z-]+:\n|\Z)", workflow[workflow.index("\njobs:"):]))
        self.assertNotIn("contents: write", jobs["build-binaries"])
        self.assertIn("contents: write", jobs["create-release"])
        for name, body in jobs.items():
            body = re.sub(r"(?m)^\s*#.*$", "", body)
            # What pushes a commit or uploads an asset to this repository.
            if re.search(r"gh release (upload|create|edit)|action-gh-release|git push", body):
                if name != "publish-packages":  # pushes elsewhere, with its own token
                    with self.subTest(job=name):
                        self.assertIn("contents: write", body)


class ReleaseNotesTests(unittest.TestCase):
    def test_commits_of_the_release_itself_are_left_out(self):
        bash = modern_bash()
        if not bash:
            self.skipTest("needs bash 4 or newer")
        with tempfile.TemporaryDirectory() as temporary:
            environment = {**os.environ, "GIT_CONFIG_GLOBAL": os.devnull}

            def git(*arguments):
                subprocess.run(
                    ["git", "-c", "user.name=t", "-c", "user.email=t@example.com", *arguments],
                    cwd=temporary, env=environment, check=True, capture_output=True, timeout=30)

            git("init", "-q")
            git("commit", "-q", "--allow-empty", "-m", "chore: start")
            git("tag", "v1.0.0")
            for subject in (
                "chore: bump version to 1.1.0",
                "chore(release): bump version to 1.1.0",
                "chore(nix): pin the flake to v1.0.0",
                "chore(nix): update nixpkgs",
                "fix: keep this one",
            ):
                git("commit", "-q", "--allow-empty", "-m", subject)
            git("tag", "v1.1.0")
            result = subprocess.run(
                [bash, str(ROOT / "scripts/generate-release-notes.sh"), "v1.1.0"],
                cwd=temporary, env=environment, capture_output=True, text=True, timeout=30)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("keep this one", result.stdout)
        self.assertIn("update nixpkgs", result.stdout)
        self.assertNotIn("bump version", result.stdout)
        self.assertNotIn("pin the flake", result.stdout)


class DocumentationTests(unittest.TestCase):
    DOCS = ROOT / "website/src/pages/docs/content"

    def test_documented_variables_exist(self):
        sources = "".join(
            path.read_text() for folder in ("crates", "src-tauri/src")
            for path in (ROOT / folder).rglob("*.rs"))
        for page in self.DOCS.glob("*.md"):
            for name in set(re.findall(r"LOCALROUTER_[A-Z_]+", page.read_text())):
                with self.subTest(page=page.name, name=name):
                    self.assertIn(f'"{name}"', sources)

    def test_the_data_folder_is_named_correctly(self):
        paths = [*self.DOCS.glob("*.md"), *(ROOT / "packaging").rglob("*.tmpl")]
        for path in paths:
            with self.subTest(path=path.name):
                text = path.read_text()
                self.assertNotIn("%APPDATA%", text)
                self.assertNotIn("config.yaml", text)
                self.assertNotIn("Application Support/LocalRouter/", text)
        self.assertIn('"~/.localrouter"', (ROOT / "packaging/homebrew/localrouter.rb.tmpl").read_text())

    def test_the_readme_only_offers_what_is_published(self):
        published = (ROOT / "packaging/README.md").read_text()
        self.assertIn("**Nix, Docker and the release\nassets are live.", published)
        readme = (ROOT / "README.md").read_text()
        for command in ("brew install", "winget install", "scoop install", "yay -S",
                        "apt install localrouter", "dnf install", "snap install",
                        "packages.localrouter.ai"):
            with self.subTest(command=command):
                self.assertNotIn(command, readme)


if __name__ == "__main__":
    unittest.main()
