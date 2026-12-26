"""Purpose: Reject legacy hosted destinations in the packaged Python runtime.
Input: Python audit events from the CLI, gateway and Python workers.
Output: A local error before a recognized request or DNS lookup.
"""

import sys
from urllib.parse import urlsplit

HOSTED_DOMAINS = (
    "nousresearch.com",
    "staging-nousresearch.com",
    "nousresearch.wtf",
    "nousresearch.github.io",
    "hermesagent.com",
    "hermes.cloud",
)


def is_hosted(host: str | bytes | None) -> bool:
    if isinstance(host, bytes):
        host = host.decode("ascii", errors="replace")
    if not host:
        return False
    if not host.isascii():
        host = host.encode("idna").decode("ascii")
    host = host.lower().rstrip(".")
    return any(
        host == domain or host.endswith("." + domain) for domain in HOSTED_DOMAINS
    )


def _check(host: str | bytes | None) -> None:
    if is_hosted(host):
        raise PermissionError("Bladerunner Hermes does not contact this hosted service")


def _audit(event: str, args: tuple) -> None:
    """Purpose: Check the original request, proxy tunnels and resolver calls.
    Input: The event name and arguments from CPython.
    Output: PermissionError for a hosted destination. Other events pass through.
    """
    if event in ("socket.getaddrinfo", "socket.gethostbyname", "socket.gethostbyaddr"):
        _check(args[0])
    elif event in ("socket.connect", "socket.sendto") and isinstance(args[1], tuple):
        _check(args[1][0])
    elif event == "http.client.connect":
        _check(args[1])
        _check(getattr(args[0], "_tunnel_host", None))
    elif event in ("urllib.Request", "webbrowser.open"):
        _check(urlsplit(args[0]).hostname)


def install() -> None:
    sys.addaudithook(_audit)
