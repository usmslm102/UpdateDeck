# Security policy

UpdateDeck reads what software is installed and asks public servers for version numbers. It never installs, updates or removes anything, and it never runs the commands it suggests. Security problems in that boundary are what this policy is about.

## Reporting a vulnerability

Please report vulnerabilities privately, through GitHub's **Report a vulnerability** button on this repository's **Security** tab (private vulnerability reporting). Don't open a public issue for a vulnerability.

Include what you found, how to reproduce it, and which version or commit you tested. You'll get an answer within 7 days. A fix and an advisory follow once the problem is confirmed, and you'll be credited unless you'd rather not be.

## Supported versions

Only the latest release, and `main`, get security fixes.

## What counts

In scope, for example:

- a way for an installed app, feed, catalog, package manager output or cache file to make UpdateDeck run code, open a non-HTTPS link, reach this computer or the local network, or suggest a command that does something other than update the named package;
- data about the computer leaving it beyond what each online check needs (see "Online checks and privacy" in the README);
- UpdateDeck showing "Up to date" for something it has evidence is outdated.

Out of scope:

- anything that needs an attacker who can already write to your user account's files or run code as you;
- vulnerabilities in the apps or package managers UpdateDeck reads (report those to their vendors);
- denial of service from deliberately broken local files, beyond the limits UpdateDeck sets on file and response sizes.

## Dependency maintenance

CI runs an unfiltered RustSec audit. Known vulnerabilities fail the build. A second pass also blocks new warnings. The following unmaintained dependencies have no fixed upgrade in the current GUI stack. They remain visible in the first pass. Review these exceptions when upgrading GPUI or its dependencies.

| Dependency | Introduced through | Maintenance advisory |
|---|---|---|
| paste | GUI dependencies | RUSTSEC-2024-0436 |
| instant | GPUI Kit | RUSTSEC-2024-0384 |
| rustls-pemfile | GPUI Kit assets via gpui-pre-reqwest | RUSTSEC-2025-0134 |
| ttf-parser | GPUI and fontdb | RUSTSEC-2026-0192 |
| zvariant, zbus_names, zvariant_derive | Linux D-Bus and accessibility support | RUSTSEC-2026-0370, RUSTSEC-2026-0371, RUSTSEC-2026-0372 |
