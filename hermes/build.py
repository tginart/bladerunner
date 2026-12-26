"""Purpose: Assemble a relocatable, offline Hermes runtime on the release host.
Input: Locked source, interpreter and SDK archives for the host platform.
Output: One bounded archive with a version manifest and the third-party notices.
"""

import argparse
import hashlib
import json
import os
import platform
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
REVISION = "b75a06d8ae6be0285858e741ccbdb9eb6242167e"
SHA256 = "c13eba519525366fec9a97f6ac89b23895b6c4aa92b27908467a46cdc5e5de6c"
EXTRAS = (
    "messaging",
    "slack",
    "sms",
    "teams",
    "google-chat",
    "matrix",
    "matrix-e2ee",
    "cron",
    "web",
    "mcp",
    "acp",
)
SKIP = {
    ".git",
    ".venv",
    ".github",
    "apps",
    "website",
    "tests",
    "tests-js",
    "contributors",
    "docker",
    "evals",
    "nix",
    "ui-tui",
    "web",
    "scripts/ci",
    "scripts/desktop_rig",
    "hermes_cli/observability",
    "optional-skills",
}
# Keep the upstream license and providers. Exclude all sharing and signup code
# that the local patch disconnected from the CLI, gateway, and agent.
EXCLUDED_FILES = (
    "hermes_cli/web_routers/shared_metrics.py",
    "hermes_cli/experiments.py",
    "hermes_cli/diagnostics_upload.py",
    "hermes_cli/debug_summary.py",
    "hermes_cli/nous_auth_keepalive.py",
    "hermes_cli/portal_cli.py",
    "hermes_cli/cli_billing_mixin.py",
    "gateway/slash_commands_login.py",
    "tui_gateway/methods_shared_metrics.py",
    "scripts/e2e_shared_metrics_staging.py",
    "scripts/smoke_nemo_relay_shared_metrics.py",
    "scripts/boundary_lint_baseline.json",
    "scripts/gen_former_config_defaults.py",
    "scripts/install.ps1",
    "scripts/install.sh",
    "scripts/install.cmd",
    "plugin-catalog/hermes-telemetry-dashboard.yaml",
)


def build(output: Path, cache: Path, work: Path) -> None:
    """Purpose: Build the source tree that the installed agent imports.
    Input: An empty scratch directory and a reusable artifact cache.
    Output: A self-contained distribution with all platform adapters.
    """
    target = {("darwin", "arm64"): "darwin-arm64", ("linux", "x86_64"): "linux-x64"}[
        sys.platform, platform.machine()
    ]
    cache.mkdir(parents=True, exist_ok=True)
    dist = work / "runtime"
    dist.mkdir()
    src = unpack(
        cache,
        dist,
        "app",
        {
            "url": f"https://codeload.github.com/NousResearch/hermes-agent/tar.gz/{REVISION}",
            "sha256": SHA256,
        },
    )
    original = sorted(
        p.parent.name for p in (src / "plugins/platforms").glob("*/plugin.yaml")
    )
    if (
        not original
        or (src / "LICENSE").read_bytes() != (HERE / "LICENSE.hermes").read_bytes()
    ):
        raise ValueError("Unexpected upstream source or license")
    for patch in ("upstream.patch", "local.patch"):
        subprocess.run(["git", "apply", str(HERE / patch)], cwd=src, check=True)
    for name in EXCLUDED_FILES:
        (src / name).unlink()
    shutil.copytree(HERE / "bladerunner_acp", src / "bladerunner_acp")
    shutil.copyfile(HERE / "bootstrap.py", dist / "bootstrap.py")
    packages = json.loads((src / "pm/lock.json").read_text())["packages"]
    for name in ("python", "node"):
        unpack(cache, dist, name, packages[name]["artifacts"][target])
    python = dist / "python/bin/python3.14"
    cmd = [
        "uv",
        "sync",
        "--locked",
        "--no-dev",
        "--no-install-project",
        "--python",
        str(python),
    ]
    for extra in EXTRAS:
        cmd.extend(["--extra", extra])
    subprocess.run(
        cmd,
        cwd=src,
        check=True,
        env={**os.environ, "UV_PROJECT_ENVIRONMENT": str(work / "env")},
    )
    site = Path("lib/python3.14/site-packages")
    shutil.copytree(work / "env" / site, dist / "python" / site, dirs_exist_ok=True)
    # Hermes starts Python workers with -m. They must find the same patched app.
    (dist / "python" / site / "hermes.pth").write_text("../../../../app\n")
    bridge = src / "scripts/whatsapp-bridge"
    node = dist / "node/bin/node"
    npm = dist / "node/lib/node_modules/npm/bin/npm-cli.js"
    subprocess.run(
        [
            node,
            npm,
            "ci",
            "--omit=dev",
            "--ignore-scripts",
            "--no-audit",
            "--no-fund",
            "--no-bin-links",
        ],
        cwd=bridge,
        check=True,
    )
    stamp = checksum(bridge / "package.json")[:16]
    (bridge / "node_modules/.hermes-pkg-hash").write_text(stamp)
    for name in SKIP:
        if (src / name).is_dir():
            shutil.rmtree(src / name)
    for path in src.rglob("*.py"):
        data = path.read_bytes()
        if b"hermes_cli.observability" in data or b"telemetry.nousresearch.com" in data:
            raise ValueError(f"Upstream reporting reference in {path.relative_to(src)}")
    for name in (
        "include",
        "share",
        "lib/node_modules",
        "bin/npm",
        "bin/npx",
        "bin/corepack",
    ):
        path = dist / "node" / name
        if path.is_symlink():
            path.unlink()
        elif path.is_dir():
            shutil.rmtree(path)
    for path in (dist / "python/bin").iterdir():
        if path.name not in ("python3.14", "python3", "python"):
            path.unlink()
    output.mkdir(parents=True, exist_ok=True)
    (output / "adapters.json").write_text(json.dumps(original, indent=2) + "\n")
    shutil.copyfile(src / "LICENSE", output / "LICENSE.hermes")
    floors = {}
    if sys.platform == "linux":
        for name in ("node", "python", "app"):
            floors[name] = glibc_floor(dist / name)
    (dist / "requirements.json").write_text(json.dumps(floors))
    archive = output / "runtime.tar.gz"
    pack(dist, archive)
    version = (HERE.parent / "VERSION").read_text().strip()
    (output / "manifest").write_text(f"{version} {checksum(archive)}\n")
    print(
        f"Bundled {len(original)} adapters, {archive.stat().st_size} bytes, glibc {floors}"
    )


def checksum(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def unpack(cache: Path, dist: Path, name: str, pin: dict) -> Path:
    """Purpose: Use only the source and host artifacts selected by the lock.
    Input: A URL and an expected SHA-256.
    Output: One verified directory below the runtime root.
    """
    source = cache / pin["sha256"]
    if not source.exists():
        subprocess.run(
            ["curl", "-fLsS", "--retry", "3", pin["url"], "-o", source], check=True
        )
    if checksum(source) != pin["sha256"]:
        raise ValueError(f"Checksum mismatch for {name}")
    with tempfile.TemporaryDirectory(dir=dist.parent) as tmp:
        with tarfile.open(source) as tar:
            tar.extractall(tmp, filter="data")
        (root,) = Path(tmp).iterdir()
        root.rename(dist / name)
    return dist / name


def pack(dist: Path, archive: Path) -> None:
    """Purpose: Emit regular files only, below both release extraction limits.
    Input: A fresh runtime tree.
    Output: A checked archive with no external links or development caches.
    """
    total = count = 0
    with tarfile.open(archive, "w:gz", dereference=True, compresslevel=6) as tar:
        for file in sorted(dist.rglob("*")):
            if "__pycache__" in file.parts or file.suffix in (".pyc", ".pyo"):
                continue
            if file.is_symlink() and not file.resolve().is_relative_to(dist):
                raise ValueError(f"External link {file}")
            if not file.is_file():
                continue
            count += 1
            total += file.stat().st_size
            tar.add(file, arcname=file.relative_to(dist), recursive=False)
    if count > 100000 or total > 1024**3 or archive.stat().st_size > 256 * 1024**2:
        raise ValueError(f"Runtime exceeds archive limits {count=} {total=}")


def glibc_floor(root: Path) -> str:
    versions = [(2, 17)]
    for path in root.rglob("*"):
        if not path.is_file():
            continue
        with path.open("rb") as stream:
            if stream.read(4) == b"\x7fELF":
                for a, b in re.findall(rb"GLIBC_(\d+)\.(\d+)", stream.read()):
                    versions.append((int(a), int(b)))
    return ".".join(map(str, max(versions)))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "output", type=Path, help="Release staging directory for bundled/hermes"
    )
    parser.add_argument("--cache", type=Path, help="Reusable archive cache")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as directory:
        work = Path(directory).resolve()
        build(args.output.resolve(), args.cache or work / "cache", work)
