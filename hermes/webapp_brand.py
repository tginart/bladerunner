"""Purpose: Apply product labels to the pinned web app and gateway at build time.
Input: The patched source directory. Output: Local launch metadata and product copy.
"""

import json
import re
import shutil
from pathlib import Path

ASSETS = Path(__file__).with_name("icons")


def install(src: Path, dest: Path) -> None:
    """Purpose: Keep installation public metadata free of account data.
    Input: The patched source and new renderer. Output: Local PWA assets.
    """
    shutil.copytree(ASSETS, dest, dirs_exist_ok=True)
    manifest = {
        "name": "Bladerunner",
        "short_name": "Bladerunner",
        "id": "./",
        "start_url": "./",
        "scope": "./",
        "display": "standalone",
        "theme_color": "#090909",
        "background_color": "#090909",
        "icons": [
            {
                "src": f"./icon-{size}.png",
                "sizes": f"{size}x{size}",
                "type": "image/png",
                "purpose": "any maskable",
            }
            for size in (192, 512)
        ],
    }
    (dest / "manifest.webmanifest").write_text(json.dumps(manifest, indent=2) + "\n")
    for file in (src / "locales").glob("*.yaml"):
        file.write_text(brand(file.read_text()))
    for path in (src / "plugins").rglob("plugin.yaml"):
        # Keep authors, license text, examples and default wake words intact.
        text = path.read_text().replace(
            "default Hermes wake words", "default wake words"
        )
        text = text.replace("for Hermes Agent.", "for Bladerunner.")
        path.write_text(text)
    for path in (src / "plugins/platforms").glob("*/*.py"):
        if path.name not in {"adapter.py", "dashboard_card.py"}:
            continue
        text = path.read_text()
        text = re.sub(
            r"(?m)^ +dashboard_description=.*$",
            lambda match: brand(match.group()),
            text,
        )
        path.write_text(text)
    messaging = src / "hermes_cli/web_server_messaging.py"
    messaging.write_text(brand(messaging.read_text()))
    for name in (
        "hermes_cli/banner.py",
        "hermes_cli/webapp_launcher.py",
        "gateway/session_settlement_recovery.py",
        "gateway/slash_commands.py",
    ):
        path = src / name
        text = path.read_text()
        # Restrict substitutions in program code to prose, preserving protocol IDs.
        for before, after in (
            ("Hermes Agent", "Bladerunner"),
            ("Hermes is ", "Bladerunner is "),
            ("Hermes gateway", "Bladerunner gateway"),
            ("Hermes Webapp", "Bladerunner"),
            ("Hermes was ", "Bladerunner was "),
            ("Hermes has ", "Bladerunner has "),
        ):
            text = text.replace(before, after)
        path.write_text(text)


def brand(text: str) -> str:
    """Translate display strings. Keep lowercase storage and transport names intact."""
    text = text.replace(
        "Built and maintained by Nous Research.", "Installed with Bladerunner."
    )
    text = text.replace("Hermes Market", "Skills & Plugins").replace(
        "Hermes Agent", "Bladerunner"
    )
    text = text.replace("Hermes Desktop", "Bladerunner").replace(
        "Hermes Webapp", "Bladerunner"
    )
    text = text.replace("Nous Research", "Bladerunner")
    return re.sub(r"\bHermes\b", "Bladerunner", text)
