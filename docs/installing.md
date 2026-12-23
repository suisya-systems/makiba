# Installing makiba

makiba is one binary. A release holds one archive per target, a `manifest.json` and `scripts/install.sh`; no Rust toolchain is needed to install it. The releases are on GitHub, in a public repository, so no URL below needs a token.

Targets: `linux-x86_64`, `linux-aarch64`, `macos-aarch64`, `macos-x86_64`. Windows is not a target. The Linux binaries are built on Ubuntu 22.04 and need glibc 2.35 or newer.

## Install

The installer needs `sh`, `curl` (or `wget`), `tar`, `uname` and `sha256sum` (or `shasum`), and for the base `bash`, `curl` and `python3`. It does not need Rust or `jq`. One command installs makiba and its base, herdr-core. It downloads the installer to a file first, so that a failed download stops here instead of running nothing silently:

```sh
curl -fsSL -o install.sh https://github.com/suisya-systems/makiba/releases/latest/download/install.sh && sh install.sh --with-base
```

It installs the latest release as `~/.local/bin/makiba` and prints the version it installed. `--with-base` also installs the herdr-core version which that release pins, as `~/.local/bin/herdr-core` and `~/.local/bin/hc`; you name no version. Each download's sha256 is checked, and neither program is placed if a check fails. Without `--with-base` only makiba is installed. `--prefix DIR` installs in `DIR/bin` instead. If `~/.local/bin` is not in your `PATH`, it says so.

On macOS, makiba needs 0.8.1 or newer: in 0.8.0 the secretary's GitHub steps fail there, and the releases before it do not hold the work for macOS. Install Apple's Command Line Tools first (`xcode-select --install`): the base's installer needs `python3`, and without them the one in `/usr/bin` only starts their installer. The programs are not notarized by Apple. Download them with the line above, not with a browser: a browser marks a download as quarantined, and macOS may then refuse to start it, while `curl` is expected to set no such mark. The line above, with `--with-base`, has installed the published 0.8.1 on one Intel Mac over an earlier build of makiba; the rest of this paragraph has not been tried. [Section 10 of the start page](start-on-your-own-repository.md#10-what-was-tried-on-a-mac) lists what has.

Next: [Start on your own repository](start-on-your-own-repository.md) takes you to your first request. If makiba already works for you on another machine, [Moving makiba to another machine](moving-to-another-machine.md) brings its history here: read it before the first `makiba up`.

### 0.5.0 and older

`--with-base` is in the releases after 0.5.0. At 0.5.0 the base has its own installer, taken from the same tag and given the version:

```sh
curl -fsSL -o install.sh https://github.com/suisya-systems/makiba/releases/download/v0.5.0/install.sh && sh install.sh --version 0.5.0
curl -fsSL -o install-base.sh https://raw.githubusercontent.com/suisya-systems/makiba/v0.5.0/scripts/install-base.sh
MAKIBA_BASE_PINNED=0.1.22 bash install-base.sh ~/.local
```

### Pin a version

```sh
curl -fsSL -o install.sh https://github.com/suisya-systems/makiba/releases/download/v0.8.1/install.sh && sh install.sh --version 0.8.1
```

The installer of a release and `--version` of the same number belong together; `--version` refuses a manifest of another version.

### What the installer refuses

It places nothing unless every check passes (10 is found after both are placed). It prints the cause and exits with:

| Exit | Meaning |
|---|---|
| 0 | Installed. |
| 2 | Usage: an unknown option, a missing value, a version that is not `X.Y.Z`, no `--prefix` and no `HOME`. |
| 3 | This host: no release for its OS or CPU, or `curl`/`wget`, `sha256sum`/`shasum` or `tar` is missing. |
| 4 | A download failed (the manifest or the archive). |
| 5 | The manifest is unusable: no entry for this host's target, no `url` or no 64-digit `sha256`, an archive name that is not this target's, or a version other than the one asked for. |
| 6 | The archive's sha256 is not the manifest's. |
| 7 | The archive is unusable: no `makiba` file in it, it does not run on this host, or it prints a version other than the manifest's. |
| 8 | `DIR/bin` cannot be created or written, or `DIR/bin/makiba` is a directory. |
| 9 | With `--with-base`: the release does not carry the base's installer (0.5.0 and older), or that installer failed and said why. makiba is not installed. |
| 10 | With `--with-base`: makiba and the base are installed, but another `herdr-core` or `hc` comes first in your `PATH` (or in `HC_BIN`). It is named; remove it or put `DIR/bin` first. |

`MAKIBA_RELEASES_URL` replaces `https://github.com/suisya-systems/makiba/releases` (for a mirror, or a local copy as under "Check by hand"). Under it the manifest is `latest/download/manifest.json` or `download/vX.Y.Z/manifest.json`. `HERDR_RELEASES_URL` replaces `https://releases.herdr.dev`, where the base comes from.

A running makiba installed as `DIR/bin/makiba` reads `latest/download/manifest.json` there by itself, at its start and once a day, without any login, so that the screen can name a new release before you update. Nothing is downloaded or installed by that.

## Update

In your login shell:

```sh
makiba upgrade
```

It takes the latest release, or the one `--version X.Y.Z` names. It downloads and checks the release as the installer does, stops makiba as `makiba down` does, replaces the installed file in one step, starts makiba as `makiba up` does, and prints the new build's commit. A release that is refused changes nothing and makiba keeps running; when a later step fails, the message names the step and the command to run.

The screen can start the same update: makiba does it for the person's key, refuses before stopping anything a release it could not finish (one not newer than what runs, or one that needs `makiba base upgrade`, which asks at a terminal), and starts the old makiba again when a step fails before the new one is in place. A release made before this was added cannot be taken from the screen.

A makiba without this command (0.2.0 and older) is updated by hand: download the installer as under "Install", then:

```sh
makiba down
sh install.sh
makiba up
```

## Issue titles in your language

Where your conversation language differs from a project's, makibad sends the title and body of that project's Issues to a light model to write them in your language. `MAKIBA_WORDS_MODEL` names the model (default `haiku`); `off` turns it off. Set it where you run `makiba up`.

## Check by hand

Each release's `manifest.json` lists, per target, the archive's `url` and `sha256`:

```sh
curl -fsSL https://github.com/suisya-systems/makiba/releases/download/v0.8.1/manifest.json
curl -fsSLO https://github.com/suisya-systems/makiba/releases/download/v0.8.1/makiba-0.8.1-linux-x86_64.tar.gz
sha256sum makiba-0.8.1-linux-x86_64.tar.gz     # on macOS: shasum -a 256
```

The two hashes must be equal. The archive holds `makiba`, `LICENSE` and `THIRD-PARTY-NOTICES`. To see the installer refuse a changed archive, copy a release to a folder laid out as above (`download/v0.8.1/manifest.json` and the archive next to it, with the manifest's `url` pointing at the copy), change one byte of the archive, and run `MAKIBA_RELEASES_URL=file:///that/folder sh install.sh --version 0.8.1 --prefix /tmp/try`: it exits 6 and `/tmp/try/bin` stays empty.

## What the checksum protects

The sha256 in the manifest catches a damaged or partial download, a wrong archive behind a right manifest, and a mirror that fell behind; https protects the manifest itself on the way. It does not protect against someone who can write the release itself (the owner's GitHub account, or the release workflow's token): they replace the archive and the manifest together. A signature would not close that either, unless its key were kept away from GitHub and its public half reached you by another route, and checking it would need another tool on the host. So releases are checked by sha256 only. This is revisited when releases are cut by someone other than the owner, or when unattended installs on servers are the main way makiba is installed; GitHub's build attestations are the first thing to add then.

## Making a release (the owner)

1. The release workflow is `docs/release/release.yml`; it takes effect only as `.github/workflows/release.yml`, and `tests/release_install.rs` fails if the two differ. Activate it first.
2. Set `version` in `Cargo.toml` (and `Cargo.lock`) to the new version.
3. Optionally rehearse: Actions > Release > Run workflow. It builds the four archives and checks the manifest, and cannot create a release.
4. Push the tag `vX.Y.Z`. If it differs from `Cargo.toml` the first job fails and nothing is built or published.
5. Once, after the first release: on a clean Linux host with only `curl` (a container will do), run the install command and see `makiba --version` print the version; change one byte of a downloaded archive and see exit 6 as above; compare the manifest's four hashes with `sha256sum` of the four archives.
