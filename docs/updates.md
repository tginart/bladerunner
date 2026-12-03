# Updates and removal

## Homebrew (Apple Silicon macOS)

```sh
brew update
brew upgrade tginart/tap/bladerunner
```

Homebrew manages the executable and the packaged skills and agents. Use
`brew upgrade` instead of `bladerunner update`. The launcher disables the
built-in automatic updater. On first launch, it links `~/.bladerunner/bundled`
to the active Homebrew package and preserves any previous bundle at
`~/.bladerunner/bundled.before-homebrew`. `BLADERUNNER_HOME` overrides this
state directory. Credentials, configuration, and sessions stay in that directory.

If you used the shell installer before, put Homebrew's `bin` before
`~/.bladerunner/bin` in your `PATH`. Use `command -v bladerunner` to check
which executable your shell selects.

Remove the Homebrew package with `brew uninstall bladerunner`. Your state
directory remains. To switch back to the shell installer, remove the
`bundled` symlink first; keep `bundled.before-homebrew` if you need its contents.

## Shell installer

The installer and built-in updater download verified releases from
[GitHub Releases](https://github.com/tginart/bladerunner/releases).

On macOS and Linux, the installer and CLI use `GITHUB_TOKEN`, then `GH_TOKEN`,
then your active `gh auth login` for github.com. They use anonymous requests
when no credential is available. Custom update servers receive no GitHub token.

Release checks share `~/.bladerunner/release-requests/` across terminals,
including manual updates and reinstalls. Matching requests reuse a response
for ten minutes. The ledger counts network attempts in a rolling hour, up to
30 anonymous or 120 authenticated attempts per install root. When GitHub sends
a rate limit, callers share its retry deadline. Another machine or user on the
same network has a separate ledger.

Re-run the installer to install the latest release:

```sh
curl -fsSL https://raw.githubusercontent.com/tginart/bladerunner/main/install.sh | sh
```

To select a particular release, save the script and pass a version:

```sh
curl -fsSL https://raw.githubusercontent.com/tginart/bladerunner/main/install.sh -o /tmp/bladerunner-install.sh
sh /tmp/bladerunner-install.sh --version v1.1.20
```

Prebuilt beta releases support Apple Silicon macOS and x86_64 Linux (glibc 2.17+).

For removal, sign out, remove `~/.bladerunner/bin` from your shell PATH, and remove
the installed binary link, downloads, and bundled files under `~/.bladerunner`.
Keep a backup of sessions and configuration if needed. Removing the entire
directory also deletes local credentials, history, logs, and configuration.
