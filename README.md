# UpdateDeck

[Website and build status](https://usamaansari.com/UpdateDeck/) · [CI builds](https://github.com/usmslm102/UpdateDeck/actions/workflows/ci.yml) · [Security policy](SECURITY.md)

[![CI](https://github.com/usmslm102/UpdateDeck/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/usmslm102/UpdateDeck/actions/workflows/ci.yml)

UpdateDeck is a fast, local-first control panel for software updates on macOS and Linux, with experimental Windows support. It shows:

- what's installed;
- what's out of date;
- which updates the source publishes as security updates;
- the one safe thing to do next for each app.

It covers apps (package managers, the Applications folder, the update feeds apps declare, the App Store, Homebrew's public app catalog, and GitHub releases, for popular apps on a built-in list and apps you link) and, in a separate **Developer** view, developer packages: Homebrew formulae, global npm/pnpm/Bun packages, `cargo install` crates, rustup toolchains, and uv/pipx tools.

It explains everything in plain language, so you don't need to know what a package manager is.

The engine is Rust. The desktop app uses [GPUI](https://github.com/zed-industries/gpui) with the
[Longbridge GPUI Kit](https://github.com/longbridge/gpui-kit) components.

**v0.1 is read-only.** UpdateDeck:

- never installs or changes anything, and never downloads an installer;
- runs no installers in the background;
- doesn't need admin or root to scan.

For each app it points you to the right updater: the package manager command (which you run yourself), the app's built-in updater, the App Store or Microsoft Store, or the vendor's site. It needs no account and sends no telemetry. Online checks only fetch version metadata; see [Online checks and privacy](#online-checks-and-privacy).

| Overview (security updates) | Details panel |
|---|---|
| ![Security updates tab](docs/screenshots/01-overview.png) | ![Details panel](docs/screenshots/02-details.png) |
| **Couldn't check, with the reason** | **Developer view** |
| ![Couldn't check tab](docs/screenshots/03-couldnt-check.png) | ![Developer view](docs/screenshots/04-developer.png) |
| **Sources and coverage** | **Settings: online checks** |
| ![Sources dialog](docs/screenshots/06-sources.png) | ![Settings dialog](docs/screenshots/07-settings.png) |

The screenshots use built-in synthetic fixture data (`--fixture 400`), not a scan of a real machine. The fixture banner says so in the app too.

## Downloads

Releases are on the [Releases page](https://github.com/usmslm102/UpdateDeck/releases). No sign-in is needed. Each one has:

| Platform | File | Notes |
|---|---|---|
| macOS 11 or later, Apple silicon and Intel | `UpdateDeck-<version>-macos-universal.dmg` (or `.zip`) | Drag UpdateDeck to Applications. Ad hoc signed, not notarized: the first time, right-click the app and choose **Open** |
| Windows 10/11 x64 | `UpdateDeck-<version>-windows-x64-setup.exe` | Installs for your user account without an admin prompt. Unsigned, so SmartScreen may warn. A portable `.zip` is there too |
| Ubuntu / Debian x64 | `updatedeck_<version>_amd64.deb` | `sudo apt install ./updatedeck_<version>_amd64.deb`. Needs Vulkan (Mesa's drivers are recommended). A portable `.tar.gz` is there too |

`SHA256SUMS.txt` lists every file's checksum. Checksums catch a damaged download; they don't prove who published it.

**Making a release.** Push a version tag that matches `Cargo.toml`'s version, for example `git tag v0.1.0-alpha.1 && git push origin v0.1.0-alpha.1`. [`release.yml`](.github/workflows/release.yml) then runs the full CI (formatting, Clippy, tests, smoke test, dependency audit) and builds a universal Mac app, the installers and the Linux packages, then publishes them with checksums. Tags with a pre-release label (`-alpha.1`) become pre-releases.

**Between releases**, every push to `main` builds the same kinds of files as [CI artifacts](https://github.com/usmslm102/UpdateDeck/actions/workflows/ci.yml) (GitHub sign-in needed; they expire). Those Mac builds are Apple silicon only.

## Running it

UpdateDeck needs Rust **1.100.1**. `rust-toolchain.toml` pins it, so rustup picks it up automatically. GPUI's macro crate needs 1.100 or newer.

```sh
cargo run --release            # the desktop app (default workspace member)
cargo test --workspace         # all fixture/unit tests (plain `cargo test` covers only the app crate)
```

Platform prerequisites:

- **macOS:** Xcode command-line tools. You need the full Xcode for the Metal shader compiler only if GPUI asks for it.
- **Ubuntu 24.04:**
  ```sh
  sudo apt install pkg-config clang libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev libvulkan-dev \
    libx11-xcb-dev libxcb1-dev libfontconfig-dev libfreetype-dev libssl-dev libzstd-dev
  ```
  You also need a Vulkan driver (Mesa is fine).
- **Windows (experimental, built on Windows Server 2025):** MSVC build tools and the Windows SDK.

Command-line flags. These are for development; the app needs none of them.

| Flag | What it does |
|---|---|
| `--fixture N` | Show N synthetic rows instead of scanning. A banner says it's fixture data. |
| `--smoke-test` | Load 5,000 fixture rows, script tab switches, searches, sorts and scrolling, print timings, then quit. |
| `--metrics` / `--metrics-out FILE` | Print and/or write startup, scan and memory measurements as JSON. |
| `--no-cache` | Ignore the last saved scan on startup. |
| `--no-auto-scan` | Don't scan automatically on launch. |
| `--screenshots DIR` | Capture the README screenshots. Needs `--features screenshots`. |

There's also a developer diagnostic that runs the real scan headlessly and prints timings and rows:

```sh
cargo run --release -p updatedeck-sources --example scan_report -- --rows
```

Add `--offline` to turn off every online check, or `--why` to print the reason behind each row's status. `--suggest-github` lists the GitHub repositories installed apps name themselves.

It isn't a product CLI; that is out of scope for v0.1.

Keyboard shortcuts (⌘ on macOS, Ctrl elsewhere):

| Key | Action |
|---|---|
| ⌘R | Check now |
| ⌘. | Cancel the scan |
| ⌘F | Focus search |
| ⌘⇧L | Switch light/dark theme |
| Ctrl-Tab / Ctrl-Shift-Tab | Next/previous group |
| ⌘I | Sources and coverage |
| ⌘1 / ⌘2 | Apps view / Developer view |
| ⌘, | Settings (online checks) |

The header has a single status line ("Checked 2 minutes ago", or progress while checking). A warning appears there only when a source fails. Each source's status and notes are under **Sources** (ⓘ).

The arrow keys move through the table, and the selected row's details appear in the side panel. The default theme follows the system appearance.

## How it works

```
crates/
  updatedeck-core     platform-independent: model, version comparison, scan engine,
                      reconciliation, session, cache, coverage matrix, fixtures
  updatedeck-sources  one adapter per source (WinGet, Windows installed apps, Homebrew,
                      macOS app bundles, app update feeds, Mac App Store, Homebrew's
                      app catalog, GitHub releases, APT, npm, pnpm, Bun, cargo, rustup,
                      uv, pipx), behind the SourceAdapter trait
  updatedeck-gui      the GPUI desktop app; the only crate that depends on gpui-kit
```

- **Startup never waits on a package manager.**
  - The window opens with the last saved scan (`last-scan.json` in the OS data directory), which loads in under a millisecond.
  - If that scan is missing or more than 6 hours old, a new scan starts after the first frame.
- **Scanning happens off the UI thread.**
  - Each source runs on its own worker, at most 6 at once. Each has its own timeout (60 s by default) and a shared cancel token.
  - Child processes run in a fixed working directory, in their own process group, and are killed with everything they started on cancel or timeout. Their output is capped at 64 MB per stream.
    - On Windows only the direct child is killed (job objects aren't used yet), so a helper it started can outlive a timeout.
    - On Unix the group is signalled right after the child exits or times out. A process group id could in theory be reused in that instant; the window is microseconds and needs another process to win a race for the same id.
  - Programs are only found at absolute paths: relative PATH entries are ignored.
  - A missing or slow source is reported as such and never blocks the others.
  - Results stream in as each source finishes. The UI coalesces events per frame and reconciles rows in the background.
- **No disk crawling.** UpdateDeck reads structured package-manager output, the Applications folders (two levels deep), the Windows uninstall registry keys and the dpkg database.
- **Each source compares versions its own way.**
  - Debian versions use the full dpkg algorithm (epochs and `~`).
  - Homebrew formulae handle `_N` revisions.
  - Homebrew casks handle `latest` and `1.2,345`.
  - WinGet refuses to compare `Unknown`, `<`, `>` and truncated (`…`) values.
  - npm, pnpm, Bun and cargo versions follow SemVer 2.0 (pre-releases sort before their release; build metadata is ignored).
  - uv and pipx versions follow PEP 440 (epochs, `a`/`b`/`rc`, `.post`, `.dev`, `1.0 == 1.0.0`).
  - Everything else uses a generic tokenizer that understands pre-release tags.
- **One answer per app, chosen the same way every time.** When several sources report on the same app, they are merged only through an exact identity (bundle id, package id, install path), and two records from the same source are never merged, even through a third. The deciding source is picked by a fixed order: a definite answer over a guess, the app's own feed, store or package manager over a catalog, then a stable tie-break. A catalog never decides for an app that follows its own beta or non-default channel, because the catalog lists only the stable release.

### Online checks and privacy

Package managers answer from their own local catalogs. The checks below contact the network directly. Each can be turned off in **Settings** (⌘,), and the app explains them in a one-time notice:

| Check | What is requested | From |
|---|---|---|
| App update feeds | The Sparkle appcast in the app's `Info.plist` (`SUFeedURL`), or the `latest-mac.yml` named by the app's Electron `app-update.yml` | The vendor's own feed, or the app's GitHub releases |
| Mac App Store | The current listing for each App Store app, by bundle ID, in this Mac's region | Apple's public lookup (`itunes.apple.com/lookup`) |
| Homebrew's app catalog | The whole public cask catalog as one file (~2 MB compressed), revalidated with its ETag at most every 3 hours. **Nothing about your apps is sent**: matching happens on your Mac | `formulae.brew.sh/api/cask.json` |
| GitHub releases (built-in list, apps you link) | Where `github.com/<owner>/<repo>/releases/latest` redirects (the newest release's tag); not the rate-limited API, and no download | github.com |
| Developer packages | Checks public npm packages individually after confirming their install source and registry settings. Sends public crate names to crates.io. | registry.npmjs.org, crates.io's index, the Rust release servers (`rustup check`) |
| Python tools and Bun packages (**off by default**) | The newest version of each uv/pipx tool and Bun global package, by name. These tools can be installed from a private index UpdateDeck can't always detect, so this check is opt-in. Even when it's on, a name is only sent when it plainly came from the public registry: with another registry or index configured (`.npmrc`, `bunfig.toml`, `pip.conf`, `uv.toml`, `UV_CONFIG_FILE`, `PIP_CONFIG_FILE`, the matching environment variables, or `PIP_NO_INDEX` / `UV_NO_INDEX`), an unreadable config file, or an install record UpdateDeck can't read, the package is "Couldn't check" and its name isn't sent | PyPI, the npm registry |
| UpdateDeck updates | UpdateDeck's own public releases feed, once per launch. Nothing about your apps is sent. A newer release is shown as a notice with a link to its release page; UpdateDeck never downloads or installs itself. Stable builds hear only about stable releases. **Later** hides that version until a newer one is out | `github.com/usmslm102/UpdateDeck/releases.atom` |
| WinGet (Windows) | `winget list`, which refreshes WinGet's own catalogs. UpdateDeck never accepts WinGet's source agreements for you. The PowerShell module is loaded with `-ExecutionPolicy Bypass`, for that one process only, so that Windows' default policy doesn't block it; the script it runs is fixed text inside UpdateDeck | WinGet's configured sources |

The rules for UpdateDeck's own requests (package managers it runs use their own settings):
- HTTPS only, including redirects. Redirects are followed by UpdateDeck itself (at most 6), and every hop is checked again before it's requested.
- Public internet only. Feed addresses come from apps' own files, so UpdateDeck refuses any address that resolves to this computer or a local network (loopback, private, link-local, CGNAT, IPv6 unique-local and site-local, 6to4 and NAT64 forms of private addresses, and similar ranges), after every redirect too. With a proxy set in the environment, the proxy resolves names, so only address literals and `localhost` names can be refused.
- A generic `UpdateDeck/<version>` User-Agent, with no cookies and no account or machine identifiers.
- Size limits; 15 s timeouts (45 s for the catalog download); at most 6 requests in flight per source.
- Only metadata documents are requested. UpdateDeck doesn't follow download links in feeds, so it never fetches an installer.

With a check turned off, its apps show as "Couldn't check" with the reason, unless another source that is still on can answer for them. Turning a check off never makes an app show as up to date.

**What stays on this computer.** The scan cache, settings and catalog index are in UpdateDeck's data folder, readable by your user account only (on macOS and Linux), and written atomically. Every scan result passes through one redaction step before it's shown or saved: URLs in messages lose their user part, query and fragment, and links with a user part are dropped. A Sparkle feed address with a query or user part (which can hold a licence key) is never shown as a link. If `settings.json` exists but can't be read, or there is no data folder to keep it in, every online check stays off until you change Settings, and the app says so. A switch that a readable `settings.json` doesn't mention (one added in a later version) is off.

**Links and commands from untrusted data.** Links come from apps, feeds and catalogs, so only plain `https://` links open (plus the fixed App Store, Microsoft Store and OS update pages); anything else is shown but not opened. Suggested commands are only offered when every name, id and version in them is a plain word (letters, digits and `. _ + @ / : -`); otherwise the step has no command to copy.

### What the results mean

Every app is in exactly one of four groups:

| Group | Meaning |
|---|---|
| **Security updates** | A trusted package source says the newer version is a security update *for the version and channel you have installed* (see below). |
| **Other updates** | An update source checked this app and has a newer version. |
| **Up to date** | An update source checked this app recently and confirmed it's current. |
| **Couldn't check** | Anything else: no update source tracks the app, the source failed or timed out, the catalog is stale (more than 7 days old or never refreshed), the version can't be compared, or a check is still running. |

The groups follow a few rules:

- **Unknown, stale and failed checks never count as up to date.**
- **Security labels need evidence.** In v0.1 only APT on Ubuntu provides it: an update is labelled a security update when APT lists its candidate version in this release's security suite (`noble-security`, or Ubuntu Pro's `noble-infra-security` / `noble-apps-security`), the pocket Ubuntu uses for security updates. The label says which suite APT reported, not which vulnerabilities it fixes; the linked Ubuntu CVE tracker and security notices say that. `apt list` doesn't name a suite's publisher, so UpdateDeck doesn't claim the publisher was verified (see Known limitations). Other Debian-based systems get no security labels. Homebrew and WinGet don't publish security metadata, so their updates appear under Other updates even if they happen to fix vulnerabilities.
- **Evidence levels** are shown in the details panel:
  - *Detected*: found on disk or in the registry.
  - *Matched*: tied to an update source by a confirmed identity.
  - *Verified*: the source actually compared versions.
  A catalog match doesn't prove where an app was installed from. The details panel says "Unknown" unless the source itself installed the app (for example, a Homebrew cask, a Mac App Store receipt or a dpkg package).
- **Duplicates are merged only on confirmed identity.** Confirmed means an identical install path, bundle ID, Windows uninstall key, uninstall name plus version, or dpkg package name. Apps whose names merely look alike stay separate. The details panel lists them as "similar names, not merged". If a key appears twice within one source, it's ambiguous and is never used to merge.
- **Each row has one next action.** It's written in plain language, with the exact command to copy (UpdateDeck never runs it) or a link to the official updater. Operating-system and firmware updates are kept separate: the footer links to Software Update or Windows Update.

## Sources

### Coverage matrix

The app also shows this matrix under **Sources**. *Detect* means it can list installed apps. *Check* means it can verify updates. *Guide* means it can point you to the right updater. *Apply* means it installs updates, which is never done in v0.1.

| Source | Platform | Detect | Check | Guide | Apply | Status |
|---|---|---|---|---|---|---|
| WinGet | Windows | Yes | Yes | Yes | No | Available |
| Windows installed apps (uninstall registry) | Windows | Yes | No | Partial | No | Available |
| Homebrew formulae + casks | macOS | Yes | Yes | Yes | No | Available |
| Applications folder (app bundles) | macOS | Yes | No | Partial | No | Available |
| App update feeds (Sparkle, Electron) | macOS | Yes | Yes (online) | Yes | No | Available |
| Mac App Store | macOS | Yes | Partial (online; Mac listings only) | Yes | No | Available |
| Homebrew's app catalog (apps Homebrew didn't install) | macOS | — | Partial (online; strict name + bundle ID match) | Partial | No | Available |
| GitHub releases (built-in list, apps you link) | macOS | — | Yes (online) | Yes | No | Available |
| APT | Ubuntu | Yes | Yes | Yes | No | Available |
| npm / pnpm / Bun global packages | All | Yes | Partial (public npm only) | Yes | No | Available |
| `cargo install` crates | All | Yes | Yes (online) | Yes | No | Available |
| rustup toolchains | All | Yes | Yes (online) | Yes | No | Available |
| uv tools / pipx | All | Yes | Yes (online) | Yes | No | Available |
| Microsoft Store, Scoop, Chocolatey | Windows | Planned | Planned | Planned | No | Roadmap |
| MacPorts | macOS | Planned | Planned | Planned | No | Roadmap |
| Flatpak, Snap, DNF, Pacman | Linux | Planned | Planned | Planned | No | Roadmap |
| AppImage | Linux | Planned | No (usually no trustworthy feed) | Planned | No | Roadmap |
| OSV.dev security advisories for developer packages | All | — | Planned | — | No | Roadmap |

Ubuntu is the first Linux target. UpdateDeck doesn't claim to support other distributions yet. The APT adapter may work on Debian-like systems, but it hasn't been tested there.

### Per-source details

**Homebrew (macOS).**
- Runs `brew info --json=v2 --installed` once. brew is found in `/opt/homebrew`, `/usr/local` or on PATH, because apps launched from Finder don't get the shell PATH.
- **Formulae:**
  - Installed vs. current `pkg_version`.
  - Pinned formulae show the unpin command.
  - HEAD-only installs show "Couldn't check".
  - Dependency-only formulae are labelled as such.
- **Casks:**
  - The installed version comes from the app bundle's own `Info.plist`, not from Homebrew's record. Self-updating apps (`auto_updates`) often update themselves past what Homebrew recorded, and `brew outdated` reports them as current even when they're stale.
  - If the bundle's version uses a different scheme from the cask, Homebrew's check doesn't guess. (Brave is an example: the bundle reports 158.x while the cask is 1.x.) The catalog check below may still decide by comparing build numbers.
  - Casks whose app was deleted from disk are reported with a cleanup hint.
  - `latest` casks can't be compared.
- **Freshness:** UpdateDeck uses the age of Homebrew's API cache. If it's more than 7 days old, the app shows as "Couldn't check" and suggests `brew update`.

**Applications folder (macOS).**
- Reads `Info.plist` from `/Applications` and `~/Applications`, two levels deep. Hidden staging folders and aliases are skipped.
- Gives no update verdict on its own. For guidance it detects:
  - Mac App Store receipts (→ App Store updates page);
  - Apple apps (→ Software Update);
  - Sparkle, Squirrel and Google Keystone updaters (→ "use the app's built-in updater");
  - browser web-app shortcuts (Chrome/Edge/Brave "Install app"). They only open a website, so they are shown as up to date with that explanation.
- Bundles are merged with Homebrew casks only by identical install path.

**APT (Ubuntu).**
- Commands:
  - `dpkg-query` for the installed inventory, including source package and architecture;
  - `apt list --installed` and `apt list --upgradable` for candidates and suites.
  All run with `LC_ALL=C`.
- Never runs `apt update`, which needs root. If the package lists were never refreshed or are more than 7 days old, every package shows as "Couldn't check", with the reason and the command to run.
- Locally installed packages that no repository provides are marked as such.
- Security: see above. Phased updates are not modelled yet.

**WinGet (Windows).**
- Prefers the `Microsoft.WinGet.Client` PowerShell module (`Get-WinGetPackage`, structured JSON).
- Falls back to parsing `winget list` text output by header column positions, including `\r` spinner cleanup, truncated ids and localized headers.
- Command: `winget upgrade --id <Id> --exact --source <source>`.
- Microsoft Store (msstore and MSIX) entries point to the Store's updates page instead.
- `ARP\…` ids (apps WinGet saw but can't upgrade) are inventory only.
- A version of `Unknown` is never compared.
- If the catalog fails or `winget list` exits with an error, no row is marked up to date. An update WinGet reports without a version shows as an update to a "newer" version.
- Turned off in Settings (WinGet), installed apps still come from Windows' own records.
- UpdateDeck doesn't pass `--accept-source-agreements`. Until you've accepted WinGet's terms once in a terminal, the source says so.

**App update feeds (macOS).**
- Finds apps whose bundle declares a feed. App Store apps and Apple apps are skipped.
- **Sparkle:** the appcast from `SUFeedURL`. UpdateDeck offers what Sparkle itself would: the newest item on the default channel that runs on this macOS version. It compares `sparkle:version` with the bundle's build number (`CFBundleVersion`), not the marketing version.
  - Items aren't assumed to be newest-first.
  - Beta-channel items, delta updates and items for another OS are ignored.
  - If the feed and the app number their versions differently, the result is "Couldn't check". On this Mac, ProtonVPN's declared feed is a legacy one.
  - Updates the developer marks as critical are noted.
- **Electron (electron-builder):** reads `Contents/Resources/app-update.yml`.
  - `github` provider: fetches `releases/latest/download/latest-mac.yml`, as electron-updater does.
  - `generic` provider: fetches `<url>/latest-mac.yml`.
  - Private repositories and other providers are reported as unsupported.
- The next step is always the app's own updater ("Open X and use its Check for Updates"), with release notes linked.

**Homebrew's app catalog (macOS).** This is how the open-source app [Latest](https://github.com/mangerlahn/Latest) covers most apps too: Homebrew maintains versions for about 8,000 Mac apps, whether or not Homebrew installed them.
- UpdateDeck downloads the catalog, keeps a ~1.3 MB index of it next to its cache, and parses it as a stream (the full JSON is ~20 MB).
- **Strict matching.** An app matches a cask only if the cask installs an `.app` with the same file name *and* names the app's exact bundle ID in its uninstall or zap records. A quit list alone cannot establish which app a package installs. Cleanup paths contribute IDs only from preferences and saved application state files.
- Same-named apps with a different bundle ID (two unrelated apps called "Orca") are ignored. When `x` and `x@beta` both match, the plain cask wins. Ties with the same version (`zoom` and `zoom-for-it-admins`) are fine; others are left alone.
- **Versions.** The catalog's per-macOS and per-architecture `variations` are applied. The marketing version is compared with `CFBundleShortVersionString`. If the two are numbered differently, the build numbers decide when both exist (Brave); otherwise the result is "Couldn't check". If a newer version needs a newer macOS, the row says so.
- Disabled and `latest` casks are skipped. A deprecated cask can still show an update, but never "Up to date".
- **The catalog is a third-party record.** An app's own feed, the App Store or the package manager that installed it outrank it. For example, Postgres.app's own feed offers 2.9.7 for the installed 2.x line, while the catalog lists 3.0; the feed wins.
- If the catalog can't be downloaded, an index up to 3 days old is used, and the source notes say so. Older than that, the source fails and its apps go back to "Couldn't check".

**GitHub releases (macOS: built-in list and apps you link).** Many small apps are only published as GitHub release downloads, with no feed and no catalog entry. macOS doesn't keep the download address for most browsers, so UpdateDeck can't find the repository by itself. Two things tell it where to look:
- **The built-in list** of popular apps, in [`crates/updatedeck-sources/data/github-apps.json`](crates/updatedeck-sources/data/github-apps.json) (193 apps, built into the binary).
  - An app matches only when both its `.app` name and its bundle ID match an entry.
  - It is used only for apps with no update feed of their own (no Sparkle feed, no Electron `app-update.yml`) and outside the App Store. Like Homebrew's catalog, it ranks below the app's own feed, the App Store and the package manager that installed it.
  - The details panel shows which repository was used, with **Use a different repository…** to override it.
- **Your links.** In the details panel of an app UpdateDeck couldn't check, **Link a GitHub repository…** asks for `owner/repo` or a github.com link. A link always wins over the built-in list.
- **Suggestions:** UpdateDeck suggests a repository when the app names one itself. That means a bundle ID like `io.github.owner.repo`, or a `github.com/owner/repo` address inside the app's executable whose repository name matches the app's. Library addresses inside the binary are ignored. You confirm before anything is checked.
- **The check:** where `/releases/latest` redirects (the newest published, non-pre-release release), compared with the installed version.
  - Tags such as `v1.2.3`, `release-1.2.3` and `AppName-v1.2.3` are understood.
  - A tag naming another product is "Couldn't check", never a match. Monorepos publish several products; for example, `trycua/cua`'s latest release is `cua-spaces-v0.41.71`.
- Links are stored in `settings.json` (bundle ID → repository). Both the list and links follow the App update feeds switch.

**Updating the built-in list.** Each entry looks like this:

```json
{
  "name": "Maccy",
  "repo": "p0deje/Maccy",
  "app": "Maccy.app",
  "bundle_ids": ["org.p0deje.Maccy"],
  "source": "homebrew:maccy"
}
```

- `tag_prefix` (optional) is for repositories that tag several products, such as `"desktop-v"`. The newest release's tag must then start with it.
- `source` says where the entry came from. Generated entries start with `homebrew:`; anything else (for example `"manual: checked against the app's About window"`) marks an entry added by hand.
- To regenerate: `cargo run --release -p updatedeck-sources --example gen_github_apps -- --write`. It takes Homebrew casks whose downloads are GitHub releases and that had at least 2,000 installs in the last year (`--min-installs N` changes this). It keeps a cask only if the repository's newest release tag is a version of the app at least as new as Homebrew's. Hand-written entries are kept. It runs in about a minute; without `--write` it only prints what it would change.
- The generator skips repositories whose newest release belongs to another product, such as Bitwarden's (`web-v…`) and NetNewsWire's (`iOS-…`). Those apps can still be linked by hand, but the check will say "Couldn't check" until the desktop app is the newest release.

**Mac App Store (macOS).**
- Apps with an App Store receipt are looked up in one request, in the store of the Mac's region.
- Only `mac-software` listings are compared.
- The next step opens the App Store's Updates page. The release notes appear in the details panel.

**Developer packages (all platforms).** These appear in the Developer view, together with Homebrew formulae.
- **npm:** each Node install in a known place (Homebrew, system, nvm, fnm, the Windows installer) is asked with its own npm, so `.npmrc` registries apply. Installs that share a global folder are listed once.
  - nvm and fnm installs get a command that activates the right Node first, such as `nvm use 24.22.1 && npm install -g npm@latest`.
  - Linked, git, GitHub-shorthand, local-path, tarball and aliased (`name@npm:other`) installs are "Couldn't check".
- **pnpm:** uses the global package list. Both npm and pnpm need a matching package identity, a valid version, the corresponding public npm tarball URL and public registry settings. Missing download URLs are common, including for bundled tools. These packages remain visible as “Couldn't check”. Private registries are skipped.
- **Bun:** Bun's global manifest, text lockfile and installed package must agree before the package is compared with the npm registry's `latest` tag (only with "Python tools and Bun packages" on).
- **cargo:** `~/.cargo/.crates2.json`, compared with the crates.io sparse index. Yanked and pre-release versions are skipped; git and path installs can't be checked.
- **rustup:** `rustup check`, for each channel toolchain and rustup itself.
- **uv tools:** `uv tool list`, plus each tool's `uv-receipt.toml` to tell PyPI installs from git, URL and path installs. PyPI's latest version is the comparison (only with "Python tools and Bun packages" on). A receipt UpdateDeck can't fully read means "Couldn't check", and the name isn't sent.
- **pipx:** `pipx list --json`, compared with PyPI (same switch).
- An npm or pnpm run that prints an error, exits with an unexpected code or returns anything other than package records is "Couldn't check", never "Up to date".
- If a registry can't be reached, every affected package is "Couldn't check", never "Up to date".

**Windows installed apps.**
- Reads the uninstall keys in HKLM (64-bit and 32-bit views) and HKCU, without admin rights.
- Skips system components, child entries (ParentKeyName) and hotfixes.
- Matches WinGet rows only by identity: the ARP key, the exact display name plus version, or the install location.

## What was tested live

A successful build is not proof that a scan works, so this section lists exactly what has actually run.

| | macOS | Ubuntu | Windows |
|---|---|---|---|
| Build (release) | ✅ | ✅ (container and CI) | ✅ (Windows Server 2025) |
| Fixture/unit tests | ✅ 117 tests | ✅ CI | ✅ CI |
| Real scan, headless (`scan_report`) | ✅ | ✅ | Partial (inventory only, WinGet agreements pending) |
| Real scan in the GUI | ✅ | ✅ (Xvfb, software Vulkan) | ❌ |
| 5,000-row smoke test | ✅ | ✅ (Xvfb, software Vulkan) | ✅ CI |

**macOS 26.7.3 on an Apple M4 (10 cores, 16 GB):**
- After tightening source checks, a release scan with saved settings completed in 2.394 s. The first inventory arrived in 30 ms. Of 143 rows, 18 had updates, 78 were current and 47 could not be checked. Homebrew took 897 ms, App Store 114 ms, GitHub 1.802 s and app feeds 2.393 s (one unreadable). The optional cask catalog was disabled. npm (363 ms) and pnpm (39 ms) omitted download URLs for all three installed packages, so none received a public lookup. The positive registry comparison path was tested with fixtures.
- A real Homebrew + Applications-folder scan of this machine: 61 formulae, 18 casks and 69 app bundles, reconciled to 135 rows.
- The real data turned up several cases, each of which now has a regression fixture:
  - self-updating casks that `brew outdated` called current;
  - casks whose app had been deleted;
  - a cask with a different version scheme from its bundle;
  - a hidden staging bundle that caused a duplicate row.
- The results were checked against `brew outdated` and the bundles' `Info.plist` files.
- With online checks on, a scan of the same machine gave 143 rows: 74 apps and 69 developer packages. The full scan took 1.9–2.5 s, and the app update feeds were the slowest source (~2 s for 16 feeds).
  - Real updates found through app feeds and the App Store included IINA, iTerm2, Postgres.app, Orca (an Electron app with a GitHub feed) and Windows App (Mac App Store). Each was checked against the vendor's feed or the App Store listing by hand.
  - Earlier scans (before requiring download URLs for npm and pnpm) found: npm and corepack (npm global), `@pnpm/exe` (pnpm global), osxphotos (uv tools) and Rust stable (rustup). Each was checked against `npm view`, `uv tool list --outdated` or `rustup check`.
  - These correctly stayed "Couldn't check":
    - a uv tool installed from git;
    - App Store apps that only have an iPhone listing;
    - an app whose feed numbers versions differently from the app;
    - two apps whose feed URL returned 404;
    - apps that publish no feed (ChatGPT, Claude, Ghostty, VS Code, Chrome, Zed and others).
  - The real data exposed several bugs, which have been fixed and now have tests:
    - uv receipts were parsed as a single TOML value, so a git-installed tool was compared against PyPI;
    - an empty `.crates2.json` showed as a failure;
    - an Electron `releaseType: draft` was taken to mean a pre-release channel;
    - a failed developer source was reported on app rows.
- **Homebrew's app catalog**, on the same machine: it matched 43 of 58 eligible apps.
  - Apps in "Couldn't check" dropped from 46 to 21, and found updates rose from 8 to 23.
  - Now confirmed up to date: ChatGPT, Claude, Ghostty, Docker, Raycast, Antigravity, Audacity and OmniDiskSweeper.
  - Updates found: Zed, Chrome, Brave (by build number), zoom.us and Tailscale (`.pkg` casks), Adobe Acrobat, ProtonVPN, CapCut, OpenCode and several indie apps.
  - The matches were spot-checked against `formulae.brew.sh` and the apps' `Info.plist`.
  - Postgres.app kept its own feed's answer over the catalog's.
  - PdfCraft was correctly *not* matched: a different app of the same name has a cask.
  - Chrome web-app shortcuts are now "up to date, nothing to update".
- **GitHub links**, tested with four third-party apps linked through `settings.json`:
  - disktree up to date at 0.11.0;
  - PdfCraft 0.16.1 → 0.23.2, an update no other source sees;
  - Kiri and Passenger, which agreed with the catalog.
- **Built-in GitHub list**: 12 apps on this Mac are on the list; the 7 without a feed of their own or an App Store receipt were checked against GitHub (1.6 s for all seven, one request each). All seven agreed with the catalog or the installed package manager, so on this Mac the list confirmed answers rather than adding new ones (for example Zed 1.26.2 → 1.32.0, ArtCraft Launcher 0.12.0 → 0.20.9, Vorssaint 3.4.5 → 3.4.6). The details-panel text for list entries was only built, not looked at in the running app.
  - The suggestion scan found the right repository for every indie app that names one in its executable (2 s for all 70 apps on the Mac, binaries up to 500 MB). Clicking through the link dialog itself was checked only in an offscreen render, not with real clicks.

**Ubuntu 24.04.5 LTS:**
- Tested in an `ubuntu:24.04` Docker container (arm64) on the same Mac, not on real hardware or a desktop session.
- Before `apt update`, every package correctly showed as "Couldn't check" (lists never refreshed).
- After `apt update`: 15 security updates, 1 other update and 76 up to date.
  - Each security label was confirmed with `apt-cache policy`. For example, the libc6 candidate is published in `noble-security`.
  - The "other" update (gpgv) is in `noble-updates` only.
- Developer packages (same container, after the online-checks change):
  - an old `typescript` installed with Ubuntu's own npm showed "Update available" against the npm registry. This needed a fix: Debian keeps npm under `/usr/share/nodejs/npm`.
  - `black==24.1.0` installed with pipx showed "Update available" against PyPI. This needed a fix: a version pin is still a PyPI install.
  - rustup showed up to date, and the other developer sources showed "Not available".
  - A rerun of APT on that container found 768 packages and 9 security updates.
- The GUI was built in the container and run under Xvfb with Mesa lavapipe (software Vulkan). Those GUI timings measure a software renderer and are not representative of a real desktop.

**Windows Server 2025 (GitHub-hosted x64 runner).**
- The WinGet text and JSON parsers and the registry-to-WinGet matching are covered by fixture tests.
- Earlier, the `updatedeck-core` and `updatedeck-sources` crates type-checked for `x86_64-pc-windows-msvc` from macOS. Since online checks were added, the sources crate depends on `ring`, whose build script needs a Windows C toolchain, so that cross-check no longer runs on macOS. Only CI builds it now.
- The diagnostic found 59 installed app records, a Rust toolchain and a pipx tool. WinGet required source agreements, so UpdateDeck skipped catalog checks without accepting them.
- App update feeds and the Mac App Store check are macOS-only.
- GPUI's Windows build needs the Windows SDK. The CI workflow targets Windows Server 2025. Desktop and WinGet behavior still need testing on a Windows PC.

These still need a real-machine test:

1. The `Microsoft.WinGet.Client` PowerShell path and the `winget list` fallback, against a real WinGet catalog, including a non-English locale.
2. Reading the uninstall registry (HKLM 64/32-bit, HKCU) without admin rights.
3. That WinGet's `ARP\Machine\X64\…` ids match the registry rows on a real machine.
4. A full GUI scan on a Windows desktop, including per-monitor DPI.
5. Microsoft Store (msstore) rows and their Store link.

On Ubuntu, a real desktop session (Wayland and X11 with hardware GPU drivers) is still untested, and so is a machine with phased updates pending.

CI (`.github/workflows/ci.yml`) runs fmt, clippy, tests, a release build, the 5,000-row smoke test and a live `scan_report` on `macos-15`, `ubuntu-24.04` and `windows-2025`. The Linux smoke test is required. Windows and macOS smoke tests and all live scans are diagnostic because hosted runners may lack a display, GPU or update source. A passing build alone does not establish scan coverage.

GitHub Pages publishes the static site from `main:/docs`. The build status section requests the latest main push and jobs from GitHub’s public API on page load. When requests are unavailable it keeps links to Actions. Changes limited to the site or root Markdown files skip the Rust build.

## Performance

All numbers below are from release builds on the **Apple M4 / 16 GB / macOS 26.7.3** machine, unless marked otherwise. Docker Desktop was compiling in the background for some runs; those runs are noted.

| Metric | Result |
|---|---|
| Startup to first rendered frame, with a cached scan | ~200–210 ms (cache load 0.3–0.5 ms for 135 rows). Most of this is GPUI app init and window/Metal setup. |
| Startup to first rendered frame, first launch (no cache) | 236–285 ms |
| Time to first scan result (scan start to first source finished) | 55–94 ms (Applications folder) |
| Full scan, Applications folder | 25–77 ms (69 bundles) |
| Full scan, Homebrew | ~0.9 s idle machine; 2.0–2.2 s with Docker compiling |
| Full scan, all sources | ~0.9 s idle; 2.06–2.18 s with Docker compiling |
| Idle memory (RSS) after scan | 66–76 MB |

These numbers predate online checks. With them, a cold-start GUI scan (11 sources, 143 rows, 1 run) measured:

| Metric | Online checks on | All online checks off |
|---|---|---|
| Startup to first rendered frame | 178 ms | |
| Time to first scan result | 60 ms | |
| Full scan | 2.25 s, mostly waiting on app feeds over the network | 1.02 s |
| Idle memory (RSS) after scan | 105.6 MB | 91.4 MB |

With Homebrew's app catalog added (13 sources, 143 rows, 3 cold runs, each downloading the catalog):

| Metric | Result |
|---|---|
| Startup to first rendered frame | 92–118 ms |
| Time to first scan result | 26–46 ms |
| Full scan | 2.7–3.4 s, set by the app update feeds (the slowest source, 2.7–3.4 s). The catalog download and parse took 190–240 ms. |
| Idle memory (RSS) after scan | 97–98 MB. The first version, which parsed the whole catalog at once, measured 193 MB; streaming the parse fixed that. With the catalog index reused, it was 94.5 MB. |

The 5,000-row smoke test used the same searchable, sortable table as the app (release, macOS, 3 runs). Times are from the action to the next presented frame:

| Step | Time to next frame | Filter/sort work |
|---|---|---|
| First render with 5,000 rows | 249–326 ms | |
| Switch tab | 6.7–8.7 ms | < 1 ms |
| Search (one or two terms) | 6.7–7.7 ms | 1.2–3.2 ms |
| Sort by App / Status | ~7 ms | |
| Sort by Installed version (version-aware) | ~22 ms | 12–13 ms |
| Scroll to last row + select, then back to top | 7–13 ms | |
| Idle memory with 5,000 rows | 76–79 MB | |

The table above is from the build before the Developer view. The current build was re-run 6 times, the last 2 after the header redesign. Its filter and sort work was: tab switch 0.1–0.9 ms; search 3.4–7.7 ms; sort by App or Status 1.3–3.7 ms; sort by Installed version 13–32 ms. First render with 5,000 rows took 96–175 ms, and idle memory was 83–84 MB. **Time to next frame was not re-measured**: the screen was locked during those runs, so macOS drew no frames, and the report records `null` for those steps.

Two subsequent macOS release smoke runs after the registry changes rendered 5,000 rows in 126–152 ms and used 68–84 MB at idle. Search computation took 5.5–6.5 ms and installed-version sorting took 14–30 ms. Both runs completed all scripted steps, but neither received next-frame callbacks for them. Scroll latency and visible responsiveness remain unmeasured in these runs.

**Ubuntu 24.04.5 container, arm64, on the same M4.** The container had 10 vCPUs and 8 GB, and ran under Xvfb with Mesa lavapipe (software Vulkan). Expect a real Ubuntu desktop with a GPU to render faster. Each figure comes from 3 runs.

| Metric | Result |
|---|---|
| Startup to first render, cold first launch | 64–119 ms |
| Real APT scan in the GUI | 1.22–1.26 s (351 packages). APT is the only source, so the first result and the full scan arrive together. |
| Idle memory after the scan | ~169 MB. Much of this is the software renderer. |
| 5,000-row smoke test: first render | 69–178 ms |
| Tab switches / searches | 2.5–15 ms / 17–38 ms to the next frame. Filtering takes 1.2–2.3 ms; the rest is software rasterization. |
| Sort by Installed version | 7.5–16.7 ms |
| Scroll to the end / to the top | 6–14 ms / 17–34 ms |
| Idle memory with 5,000 rows | 177–191 MB |

**Hosted runner measurements.** [CI run 48980672210](https://github.com/usmslm102/UpdateDeck/actions/runs/48980672210) produced all three archives. Each passed SHA-256 verification after download. These are single measurements from shared machines. The fixture and live diagnostic ran separately.

| GitHub runner | First render (5,000 rows) | Idle memory | Full diagnostic | Source result |
|---|---:|---:|---:|---|
| macOS 15 arm64, 3 CPUs | 2,846 ms | 71.3 MB | 4.06 s | Homebrew 135 items in 4.06 s |
| Ubuntu 24.04 x64, 4 CPUs | 2,847 ms | 192.5 MB | 7.11 s | APT 1,242 items in 581 ms |
| Windows Server 2025 x64, 4 CPUs | 307 ms | 69.6 MB | 8.08 s | Installed apps 59 items in 27 ms. WinGet unavailable. |

All three fixture runs recorded next-frame timings for all ten steps, including search, sorting and scrolling.

To reproduce:

```sh
cargo run --release -- --smoke-test --metrics-out smoke.json
UPDATEDECK_DATA_DIR=$(mktemp -d) cargo run --release -- --metrics-out scan.json   # cold first launch
```

## Known limitations

- APT's security label means "APT lists the candidate in this release's `-security` suite". `apt list` names suites, not who publishes them, so a third-party repository you added that reuses a suite name would be labelled too.
- Only APT on Ubuntu provides security evidence. Homebrew and WinGet updates are never labelled as security updates, even when they are.
- Windows support is experimental. CI verifies the build and fixture UI. A successful WinGet catalog scan on a Windows desktop is still pending.
- An installed pre-release that is newer than the newest version a catalog, registry or GitHub release lists shows as "Couldn't check": those sources list stable releases, so they can't say whether a newer pre-release exists.
- APT phased updates are not modelled. A phased-out candidate may be listed as an update that `apt upgrade` holds back.
- Apps whose bundle uses a different version scheme from their cask show as "Couldn't check" when no build number settles it.
- Popular apps that set their update feed in code (ChatGPT, Claude, Ghostty, VS Code, Chrome, Zed, Raycast, Docker and others) are checked through Homebrew's catalog. The catalog can trail a release by a day or so, so "Up to date" means "the newest version the catalog lists".
- Apps that are in no catalog and have no feed need a GitHub link from you, or stay "Couldn't check". On this Mac, that includes vendor apps such as Blackmagic's, VMware Fusion and python.org's IDLE.
- Electron apps on a pre-release channel aren't checked yet. Some GitHub repositories publish several products, so their "latest release" lacks the desktop app's update file; those apps say so.
- The App Store lookup trusts only Mac listings. Apps whose listing is shared with iPhone/iPad (for example WhatsApp and TestFlight) show the store version but stay "Couldn't check".
- App update feeds, the App Store check, Homebrew's app catalog and GitHub links run on macOS only so far. The Electron updater format is the same on Windows and Linux, but discovery there isn't written yet.
- Developer packages don't get security labels yet. The planned source is OSV.dev, matched to the exact installed version.
- An automatic scan runs on launch when the saved scan is more than 6 hours old. Catalogs more than 7 days old count as stale.
- There is no CLI or MCP server yet. The core is UI-independent so both can be added later.

## Security and license

Please report vulnerabilities privately; see [SECURITY.md](SECURITY.md).

UpdateDeck is licensed under the [Apache License 2.0](LICENSE).
