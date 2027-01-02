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
import zipfile
from pathlib import Path

import webapp_brand
from bladerunner_network import HOSTED_DOMAINS

HERE = Path(__file__).resolve().parent
REVISION = "b75a06d8ae6be0285858e741ccbdb9eb6242167e"
SHA256 = "c13eba519525366fec9a97f6ac89b23895b6c4aa92b27908467a46cdc5e5de6c"
FIDO2 = {
    "url": (
        "https://files.pythonhosted.org/packages/5d/3e/"
        "98772a7e5f38bf7047997d12709e308d42d492b284b66f922827505122bf/"
        "fido2-2.3.0-py3-none-any.whl"
    ),
    "sha256": "5fccd1751dcee50a27c2d437c5469b92eaaabc85611a7b63eb51e605247014ad",
}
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
    ".build",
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
    "plugins/config_backends/remote",
    "plugins/cron_providers/chronos",
    "plugins/dashboard_auth/nous",
    "plugins/model-providers/nous",
    "scripts/releases",
    "scripts/sandbox",
    "scripts/termux",
    "skills/autonomous-ai-agents/hermes-agent",
}
# Remove hosted services after the patches disconnect their callers.
EXCLUDED_FILES = (
    "gateway/nous_grant_notice.py",
    "hermes_cli/proxy/adapters/nous_portal.py",
    "hermes_cli/telegram_managed_bot.py",
    "pm/artifact-mirror.json",
    "scripts/build_model_catalog.py",
    "scripts/docker_rebootstrap_nous_session.py",
    "scripts/gen-bootstrap-pins.py",
    "scripts/release.py",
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
    # These optional plugins advertise hosted API, account or catalog requests.
    # Keep the local removed.yaml list for checks on previously installed plugins.
    "plugin-catalog/billing.yaml",
    "plugin-catalog/catalogo-it.yaml",
    "plugin-catalog/catalogo-zh.yaml",
    "plugin-catalog/creature-workshop.yaml",
    "plugin-catalog/hermes-catalog-redesign.yaml",
    "plugin-catalog/hermes-nous-prices.yaml",
    "plugin-catalog/hermes-resetwatch.yaml",
    "plugin-catalog/hermes-telemetry-dashboard.yaml",
    "plugin-catalog/hermes-usage-tracker.yaml",
    "plugin-catalog/hermetic.yaml",
    "plugin-catalog/hyatlas.yaml",
    "plugin-catalog/imagegen.yaml",
    "plugin-catalog/model-fallback-heuristic.yaml",
    "plugin-catalog/openrouter-provider-picker.yaml",
    "plugin-catalog/plan-usage.yaml",
    "plugin-catalog/plugin-scout.yaml",
    "plugin-catalog/popquiz.yaml",
    "plugin-catalog/provider-usage.yaml",
    "plugin-catalog/quota-watch.yaml",
    "plugin-catalog/strategic-arena.yaml",
    "plugin-catalog/test-drive.yaml",
)


def build(
    output: Path, cache: Path, work: Path, webapp_dist: Path | None = None
) -> None:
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
    for patch in (
        "upstream.patch",
        "local.patch",
        "network.patch",
        "webapp.patch",
        "contacts.patch",
        "passkeys.patch",
        "catalog.patch",
        "layout.patch",
        "appearance.patch",
    ):
        subprocess.run(["git", "apply", str(HERE / patch)], cwd=src, check=True)
    for name in EXCLUDED_FILES:
        (src / name).unlink()
    shutil.copytree(HERE / "bladerunner_acp", src / "bladerunner_acp")
    shutil.copytree(
        HERE / "passkeys",
        src / "hermes_cli/dashboard_auth/passkeys",
        ignore=shutil.ignore_patterns("__pycache__"),
    )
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
    packages_dir = dist / "python" / site
    # The pure Python wheel uses cryptography from the Hermes lock.
    with zipfile.ZipFile(artifact(cache, "fido2", FIDO2)) as wheel:
        wheel.extractall(packages_dir)
    subprocess.run(
        [python, "-I", "-B", "-c", "from fido2.server import Fido2Server"],
        check=True,
    )
    shutil.copyfile(
        HERE / "bladerunner_network.py", packages_dir / "bladerunner_network.py"
    )
    (packages_dir / "hermes.pth").write_text(
        "../../../../app\nimport bladerunner_network; bladerunner_network.install()\n"
    )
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
    pnpm = unpack(cache, work, "pnpm", packages["pnpm"]["artifacts"][target][0])
    build_webapp(src, node, pnpm, webapp_dist)
    for name in SKIP:
        if (src / name).is_dir():
            shutil.rmtree(src / name)
    check_destinations(src)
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
        _prepare_linux_runtime(dist)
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


def build_webapp(
    src: Path, node: Path, pnpm: Path, webapp_dist: Path | None = None
) -> None:
    """Purpose: Compile the pinned browser app with only local services.
    Input: The patched source tree and the locked Node and pnpm binaries.
    Output: Static assets, fonts, and licenses. No browser install step.
    """
    dest = src / "browser-ui"
    if webapp_dist:
        # The static browser files are portable. Keep the same destination checks.
        shutil.copytree(webapp_dist, dest)
    else:
        _compile_renderer(src, node, pnpm, dest)
    webapp_brand.install(src, dest)
    _check_renderer(dest)


def _compile_renderer(src: Path, node: Path, pnpm: Path, dest: Path) -> None:
    """Purpose: Compile the renderer on a host with sufficient RAM.
    Input: The pinned desktop sources and build tools.
    Output: Browser assets for all release architectures.
    """
    desktop = src / "apps/desktop"
    shutil.copytree(HERE / "webapp", desktop / "src", dirs_exist_ok=True)
    # Remove legacy links from help, translations and error pages before Vite
    # hashes the chunks. The upstream license files remain intact.
    domains = "|".join(re.escape(host) for host in HOSTED_DOMAINS)
    links = re.compile(
        r"https?://(?:[a-z0-9_-]+\.)*(?:"
        + domains
        + r"|github\.com/NousResearch)\b[\w./#?=&%~-]*",
        re.IGNORECASE | re.ASCII,
    )
    for folder in (desktop / "src", src / "apps/shared"):
        for path in folder.rglob("*"):
            if path.suffix not in {".ts", ".tsx", ".js", ".json", ".css", ".html"}:
                continue
            original = path.read_text()
            cleaned = links.sub("#", original)
            if "i18n" in path.parts or path.stem.endswith(
                ("-copy", "-locales", "-wording")
            ):
                cleaned = webapp_brand.brand(cleaned)
            elif path.suffix in {".tsx", ".ts"}:
                cleaned = cleaned.replace("Hermes Market", "Skills & Plugins")
                cleaned = cleaned.replace("Hermes Agent", "Bladerunner")
                cleaned = cleaned.replace("Hermes Desktop", "Bladerunner")
                cleaned = cleaned.replace("Give Hermes a task", "Send a message")
            if original != cleaned:
                path.write_text(cleaned)
    # The internal design guide is also an importable raw chunk.
    (desktop / "DESIGN.md").write_text("Bladerunner Hermes Webapp\n")
    for image in (desktop / "public").glob("nous-*.png"):
        image.unlink()
    subprocess.run(
        [node, "apps/desktop/scripts/build-webapp.mjs"],
        cwd=src,
        env={
            **os.environ,
            "PATH": os.pathsep.join([str(pnpm), str(node.parent), os.environ["PATH"]]),
        },
        check=True,
    )
    (desktop / "dist-webapp").rename(dest)


def _check_renderer(dest: Path) -> None:
    """Purpose: Validate both native and shared browser builds.
    Input: A trusted renderer directory for this revision.
    Output: An error for missing or hosted UI code.
    """
    if not (dest / "index.html").is_file():
        raise ValueError("Missing Hermes Webapp entry point")
    for path in dest.rglob("*"):
        if path.suffix in {".js", ".html", ".css", ".json", ".svg"}:
            data = path.read_text().lower()
            if any(host in data for host in HOSTED_DOMAINS) or any(
                op in data
                for op in (
                    "shared_metrics.",
                    "diagnostics.share_nous",
                    "free_tier.status",
                )
            ):
                raise ValueError(f"Hosted Webapp operation in {path.name}")


def check_destinations(src: Path) -> None:
    """Purpose: Detect hosted services if the pinned source changes.
    Input: The final app tree, inclusive of the Node bridge and plugin assets.
    Output: A build error for a hosted URL or upstream metrics import.
    """
    domains = b"|".join(re.escape(name.encode()) for name in HOSTED_DOMAINS)
    endpoint = re.compile(
        rb"//(?:[a-z0-9_-]+\.)*(?:" + domains + rb")\b", re.IGNORECASE
    )
    code = {".py", ".js", ".mjs", ".cjs", ".ts", ".sh", ".ps1", ".json", ".html"}
    for path in src.rglob("*"):
        if path.suffix not in code and "skills" not in path.relative_to(src).parts:
            continue
        if not path.is_file():
            continue
        data = path.read_bytes()
        if b"hermes_cli.observability" in data or b"telemetry.nousresearch.com" in data:
            raise ValueError(f"Reporting import in {path.relative_to(src)}")
        for match in endpoint.finditer(data):
            # Static documentation links are help text. The API below /docs is live.
            url = data[match.start() :]
            if url.startswith(
                b"//hermes-agent.nousresearch.com/docs/"
            ) and not url.startswith(b"//hermes-agent.nousresearch.com/docs/api/"):
                continue
            raise ValueError(
                f"Hosted endpoint in {path.relative_to(src)}: {match[0]!r}"
            )


def checksum(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def artifact(cache: Path, name: str, pin: dict) -> Path:
    """Fetch an archive once and verify its digest before every use."""
    source = cache / pin["sha256"]
    if not source.exists():
        subprocess.run(
            ["curl", "-fLsS", "--retry", "3", pin["url"], "-o", source], check=True
        )
    if checksum(source) != pin["sha256"]:
        raise ValueError(f"Checksum mismatch for {name}")
    return source


def unpack(cache: Path, dist: Path, name: str, pin: dict) -> Path:
    """Purpose: Use only the source and host artifacts selected by the lock.
    Input: A URL and an expected SHA-256.
    Output: One verified directory below the runtime root.
    """
    source = artifact(cache, name, pin)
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


def _prepare_linux_runtime(dist: Path) -> None:
    """Purpose: Fit the regular-file archive limits without a weaker extractor.
    Input: A fresh Linux runtime with two interpreter symlinks.
    Output: Executable aliases and smaller shared libraries.
    Note: GNU strip breaks the pinned standalone Python executable.
    """
    python = dist / "python"
    for alias in ("python", "python3"):
        path = python / "bin" / alias
        if not path.is_symlink() or path.resolve() != python / "bin/python3.14":
            raise ValueError(f"Unexpected Python alias {path}")
        path.unlink()
        path.write_text('#!/bin/sh\nexec "$(dirname "$0")/python3.14" "$@"\n')
        path.chmod(0o755)
    subprocess.run(
        [
            "strip",
            "--strip-unneeded",
            python / "lib/libpython3.14.so.1.0",
            dist / "node/bin/node",
        ],
        check=True,
    )
    subprocess.run([python / "bin/python3", "-I", "-B", "--version"], check=True)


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
    parser.add_argument(
        "--webapp-dist",
        type=Path,
        help="Reuse trusted browser-ui files compiled from the same revision",
    )
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as directory:
        work = Path(directory).resolve()
        build(
            args.output.resolve(), args.cache or work / "cache", work, args.webapp_dist
        )
