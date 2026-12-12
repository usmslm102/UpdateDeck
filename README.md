# UpdateDeck

UpdateDeck is a fast, local-first control panel for software updates on Windows, macOS and Linux. It shows:

- what's installed;
- what's out of date;
- which updates are security fixes;
- the one safe thing to do next for each app.

It explains everything in plain language, so you don't need to know what a package manager is.

The engine is Rust. The desktop app uses [GPUI](https://github.com/zed-industries/gpui) with the
[Longbridge GPUI Kit](https://github.com/longbridge/gpui-kit) components.

**v0.1 is read-only.** UpdateDeck:

- never installs, downloads or changes anything;
- runs no installers in the background;
- doesn't need admin or root to scan.

For each app it points you to the right updater: the package manager command (which you run yourself), the app's built-in updater, the App Store or Microsoft Store, or the vendor's site. It needs no account and sends no telemetry.

| Overview (security updates) | Details panel |
|---|---|
| ![Security updates tab](docs/screenshots/01-overview.png) | ![Details panel](docs/screenshots/02-details.png) |
| **Couldn't check, with the reason** | **Light theme / sources and coverage** |
| ![Couldn't check tab](docs/screenshots/03-couldnt-check.png) | ![Sources dialog](docs/screenshots/05-sources.png) |

The screenshots use built-in synthetic fixture data (`--fixture 400`), not a scan of a real machine. The fixture banner says so in the app too.

## Running it

UpdateDeck needs Rust **1.100.1**. `rust-toolchain.toml` pins it, so rustup picks it up automatically. GPUI's macro crate needs 1.100 or newer.

```sh
cargo run --release            # the desktop app (default workspace member)
cargo test                     # all fixture/unit tests
```

Platform prerequisites:

- **macOS:** Xcode command-line tools. You need the full Xcode for the Metal shader compiler only if GPUI asks for it.
- **Ubuntu 24.04:**
  ```sh
  sudo apt install pkg-config clang libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev libvulkan-dev \
    libx11-xcb-dev libxcb1-dev libfontconfig-dev libfreetype-dev libssl-dev libzstd-dev
  ```
  You also need a Vulkan driver (Mesa is fine).
- **Windows:** MSVC build tools and the Windows SDK.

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

The arrow keys move through the table, and the selected row's details appear in the side panel. The default theme follows the system appearance.

## How it works

```
crates/
  updatedeck-core     platform-independent: model, version comparison, scan engine,
                      reconciliation, session, cache, coverage matrix, fixtures
  updatedeck-sources  one adapter per source (WinGet, Windows installed apps, Homebrew,
                      macOS app bundles, APT), behind the SourceAdapter trait
  updatedeck-gui      the GPUI desktop app; the only crate that depends on gpui-kit
```

- **Startup never waits on a package manager.**
  - The window opens with the last saved scan (`last-scan.json` in the OS data directory), which loads in under a millisecond.
  - If that scan is missing or more than 6 hours old, a new scan starts after the first frame.
- **Scanning happens off the UI thread.**
  - Each source runs on its own worker, at most 4 at once. Each has its own timeout (60 s by default) and a shared cancel token.
  - Child processes are killed on cancel or timeout.
  - A missing or slow source is reported as such and never blocks the others.
  - Results stream in as each source finishes. The UI coalesces events per frame and reconciles rows in the background.
- **No disk crawling.** UpdateDeck reads structured package-manager output, the Applications folders (two levels deep), the Windows uninstall registry keys and the dpkg database.
- **Each source compares versions its own way.**
  - Debian versions use the full dpkg algorithm (epochs and `~`).
  - Homebrew formulae handle `_N` revisions.
  - Homebrew casks handle `latest` and `1.2,345`.
  - WinGet refuses to compare `Unknown`, `<`, `>` and truncated (`…`) values.
  - Everything else uses a generic tokenizer that understands pre-release tags.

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
- **Security labels need evidence.** In v0.1 only APT provides it: an update is a security update when its candidate version is published in the release's `-security` pocket (for example `noble-security`). The row links to the Ubuntu CVE tracker and the security notices. Homebrew and WinGet don't publish security metadata, so their updates appear under Other updates even if they happen to fix vulnerabilities.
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
| WinGet | Windows | Yes | Yes | Yes | No | v0.1 |
| Windows installed apps (uninstall registry) | Windows | Yes | No | Partial | No | v0.1 |
| Homebrew formulae + casks | macOS | Yes | Yes | Yes | No | v0.1 |
| Applications folder (app bundles) | macOS | Yes | No | Partial | No | v0.1 |
| APT | Ubuntu | Yes | Yes | Yes | No | v0.1 |
| Mac App Store | macOS | Partial (receipts) | Planned | Yes | No | Roadmap |
| Microsoft Store, Scoop, Chocolatey | Windows | Planned | Planned | Planned | No | Roadmap |
| MacPorts | macOS | Planned | Planned | Planned | No | Roadmap |
| Flatpak, Snap, DNF, Pacman | Linux | Planned | Planned | Planned | No | Roadmap |
| AppImage | Linux | Planned | No (usually no trustworthy feed) | Planned | No | Roadmap |
| Official vendor feeds | All | No | Planned | Planned | No | Roadmap |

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
  - If the bundle's version uses a different scheme from the cask, UpdateDeck doesn't guess and the app shows as "Couldn't check". (Brave is an example: the bundle reports 158.x while the cask is 1.x.)
  - Casks whose app was deleted from disk are reported with a cleanup hint.
  - `latest` casks can't be compared.
- **Freshness:** UpdateDeck uses the age of Homebrew's API cache. If it's more than 7 days old, the app shows as "Couldn't check" and suggests `brew update`.

**Applications folder (macOS).**
- Reads `Info.plist` from `/Applications` and `~/Applications`, two levels deep. Hidden staging folders and aliases are skipped.
- Gives no update verdict on its own. For guidance it detects:
  - Mac App Store receipts (→ App Store updates page);
  - Apple apps (→ Software Update);
  - Sparkle, Squirrel and Google Keystone updaters (→ "use the app's built-in updater").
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
- If the catalog fails, every row shows as "Couldn't check". None of them are marked up to date.

**Windows installed apps.**
- Reads the uninstall keys in HKLM (64-bit and 32-bit views) and HKCU, without admin rights.
- Skips system components, child entries (ParentKeyName) and hotfixes.
- Matches WinGet rows only by identity: the ARP key, the exact display name plus version, or the install location.

## What was tested live

A successful build is not proof that a scan works, so this section lists exactly what has actually run.

| | macOS | Ubuntu | Windows |
|---|---|---|---|
| Build (release) | ✅ | ✅ (in a container) | ❌ not built yet: CI only |
| Fixture/unit tests | ✅ 44 tests | ✅ core + sources (43) | ❌ CI only |
| Real scan, headless (`scan_report`) | ✅ | ✅ | ❌ |
| Real scan in the GUI | ✅ | ✅ (Xvfb, software Vulkan) | ❌ |
| 5,000-row smoke test | ✅ | ✅ (Xvfb, software Vulkan) | ❌ |

**macOS 26.7.3 on an Apple M4 (10 cores, 16 GB):**
- A real Homebrew + Applications-folder scan of this machine: 61 formulae, 18 casks and 69 app bundles, reconciled to 135 rows.
- The real data turned up several cases, each of which now has a regression fixture:
  - self-updating casks that `brew outdated` called current;
  - casks whose app had been deleted;
  - a cask with a different version scheme from its bundle;
  - a hidden staging bundle that caused a duplicate row.
- The results were checked against `brew outdated` and the bundles' `Info.plist` files.

**Ubuntu 24.04.5 LTS:**
- Tested in an `ubuntu:24.04` Docker container (arm64) on the same Mac, not on real hardware or a desktop session.
- Before `apt update`, every package correctly showed as "Couldn't check" (lists never refreshed).
- After `apt update`: 15 security updates, 1 other update and 76 up to date.
  - Each security label was confirmed with `apt-cache policy`. For example, the libc6 candidate is published in `noble-security`.
  - The "other" update (gpgv) is in `noble-updates` only.
- The GUI was built in the container and run under Xvfb with Mesa lavapipe (software Vulkan). Those GUI timings measure a software renderer and are not representative of a real desktop.

**Windows: not tested on a real machine.**
- The WinGet text and JSON parsers and the registry-to-WinGet matching are covered by fixture tests.
- The `updatedeck-core` and `updatedeck-sources` crates type-check for `x86_64-pc-windows-msvc`.
- GPUI's Windows build needs the Windows SDK, so the GUI has only been built in CI.

These still need a real-machine test:

1. The `Microsoft.WinGet.Client` PowerShell path and the `winget list` fallback, against a real WinGet catalog, including a non-English locale.
2. Reading the uninstall registry (HKLM 64/32-bit, HKCU) without admin rights.
3. That WinGet's `ARP\Machine\X64\…` ids match the registry rows on a real machine.
4. Building and running the GUI, the smoke test, and per-monitor DPI.
5. Microsoft Store (msstore) rows and their Store link.

On Ubuntu, a real desktop session (Wayland and X11 with hardware GPU drivers) is still untested, and so is a machine with phased updates pending.

CI (`.github/workflows/ci.yml`) runs fmt, clippy, tests, a release build, the 5,000-row smoke test and a live `scan_report` on `macos-15`, `ubuntu-24.04` and `windows-2025`. The repository has no remote yet, so **CI has not run**. The live-scan and smoke steps are allowed to fail there, because hosted runners have no display or GPU.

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

Windows has not been measured.

To reproduce:

```sh
cargo run --release -- --smoke-test --metrics-out smoke.json
UPDATEDECK_DATA_DIR=$(mktemp -d) cargo run --release -- --metrics-out scan.json   # cold first launch
```

## Known limitations (v0.1)

- Only APT provides security evidence. Homebrew and WinGet updates are never labelled as security updates, even when they are.
- APT phased updates are not modelled. A phased-out candidate may be listed as an update that `apt upgrade` holds back.
- Homebrew casks whose bundle uses a different version scheme from the cask (such as Brave) show as "Couldn't check" instead of being guessed.
- Apps outside a package manager on macOS (direct downloads with Sparkle and similar) are detected and given guidance, but not checked. Vendor feeds are on the roadmap.
- An automatic scan runs on launch when the saved scan is more than 6 hours old. Catalogs more than 7 days old count as stale.
- There is no CLI or MCP server yet. The core is UI-independent so both can be added later.
