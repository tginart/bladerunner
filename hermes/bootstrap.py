"""Purpose: Start the pinned agent from an isolated interpreter.
Input: The user-selected Hermes profile and command.
Output: A local profile on first use, or an unchanged existing profile.
"""

import json
import os
import subprocess
import sys
from importlib import import_module
from pathlib import Path

ROOT = Path(__file__).resolve().parent
APP = ROOT / "app"


def main() -> None:
    """Purpose: Set the trusted import root and validate this host.
    Input: Hermes CLI arguments and platform-specific runtime requirements.
    Output: A normal Hermes CLI invocation or a migration command.
    """
    sys.path.insert(0, str(APP))
    os.environ["HERMES_WEBAPP_DIST"] = str(APP / "browser-ui")
    requirements = json.loads((ROOT / "requirements.json").read_text())
    if requirements:
        glibc = os.confstr("CS_GNU_LIBC_VERSION").split()[-1]
        host = tuple(map(int, glibc.split(".")))
        for component, floor in requirements.items():
            if host < tuple(map(int, floor.split("."))):
                if component == "node":
                    print(f"WhatsApp needs glibc {floor} or newer", file=sys.stderr)
                else:
                    sys.exit(
                        f"Bladerunner {component} needs glibc {floor} or newer. Found {glibc}"
                    )
    if sys.argv[1:2] == ["adapters"]:
        print(
            "\n".join(
                sorted(
                    p.parent.name
                    for p in (APP / "plugins/platforms").glob("*/plugin.yaml")
                )
            )
        )
        return
    if sys.argv[1:2] == ["policy"]:
        from bladerunner_acp.policy import main as policy

        policy(sys.argv[2:])
        return
    if sys.argv[1:2] == ["migration"]:
        from bladerunner_acp.migration import main as migrate

        migrate(sys.argv[2:])
        return
    if sys.argv[1:2] == ["check"]:
        from hermes_constants import find_node_executable

        for module in (
            "discord",
            "telegram",
            "slack_bolt",
            "microsoft_teams.apps",
            "google.cloud.pubsub_v1",
            "run_agent",
            "cron.scheduler",
            "gateway.run_bootstrap",
        ):
            import_module(module)
        if sys.platform == "linux":
            import_module("mautrix")
            import_module("olm")
        node = find_node_executable("node")
        if node != os.environ["BLADERUNNER_HERMES_NODE"]:
            sys.exit("WhatsApp bridge cannot locate the packaged Node.js")
        subprocess.run([node, "--version"], check=True)
        print("Bladerunner is ready")
        return
    from hermes_cli.main import main as hermes_main
    from hermes_constants import get_hermes_home
    from bladerunner_acp.policy import DEFAULT_MODEL

    home = Path(get_hermes_home())
    home.mkdir(parents=True, mode=0o700, exist_ok=True)
    if not (home / "config.yaml").exists():
        with (home / "config.yaml").open("x") as stream:
            stream.write(
                f"model:\n  provider: bladerunner\n  default: {DEFAULT_MODEL}\n"
            )
    if sys.argv[1:2] == ["briefing"]:
        path = home / "BRIEFING.md"
        print(path.read_text() if path.is_file() else "No briefing yet")
        return
    if sys.argv[1:2] == ["login"]:
        child = home / "bladerunner"
        child.mkdir(mode=0o700, exist_ok=True)
        exe = os.environ["BLADERUNNER_BIN"]
        env = {**os.environ, "BLADERUNNER_HOME": str(child), "HOME": str(child)}
        os.execve(exe, [exe, "login", *sys.argv[2:]], env)
    sys.argv[0] = "hermes"
    hermes_main()


if __name__ == "__main__":
    main()
