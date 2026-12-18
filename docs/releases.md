# Installing and updating Kiln

Kiln is **alpha**. Releases are numbered `0.N.P` from `0.1.0` and published as
pre-releases on [GitHub Releases](https://github.com/fstabber/kiln/releases).
Expect breaking changes between releases. See [versions and
maturity](#versions-and-maturity) for how that changes.

## Installing

| Platform | File | Updates |
| --- | --- | --- |
| macOS 11 or later | `Kiln-<version>-macos-aarch64.dmg` (Apple silicon) or `-x86_64.dmg` (Intel) | In the app |
| Windows 10 or later | `Kiln-<version>-windows-x86_64-setup.exe` | In the app |
| Linux | `Kiln-<version>-linux-<arch>.AppImage` | In the app |
| Nix | `nix run github:fstabber/kiln` | Update the flake input |
| Kiln Server (Linux) | `kiln-server-<version>-linux-<arch>.tar.gz` | See [Kiln Server](server.md#data-and-upgrades) |

The AppImage is built for `x86_64` and `aarch64` and needs glibc 2.35 or later
(Ubuntu 22.04, Debian 12, Fedora 36 or newer).

### macOS

Open the DMG and drag Kiln to Applications. Until releases are signed with an
Apple Developer ID, macOS blocks the first launch: open **System Settings →
Privacy & Security** and choose **Open Anyway**, or run

```sh
xattr -d com.apple.quarantine /Applications/Kiln.app
```

Kiln updates itself in place, so keep it in a folder you can write to, such as
Applications.

### Windows

The installer puts Kiln in your user profile, so neither installing nor
updating needs an administrator. Until the installer is code-signed, SmartScreen
may warn about it: choose **More info → Run anyway**.

### Linux

Make the AppImage executable and run it:

```sh
chmod +x Kiln-*.AppImage
./Kiln-*.AppImage
```

### Nix

Run it once with `nix run github:fstabber/kiln`, or add the flake as an input
and install `packages.<system>.default`, or apply `overlays.default` and use
`pkgs.kiln`. On macOS the package also contains `Applications/Kiln.app`.

Nix compiles Kiln's Rust dependencies separately. An app update can reuse them
while the dependency graph and build toolchain stay the same. To retain those
artifacts through garbage collection, keep an out-link for the
`cargoArtifacts` package using the same flake revision and Nixpkgs input as your
installation. If you manage Kiln through a NixOS configuration, you can also
retain the artifacts by including `kiln.packages.<system>.cargoArtifacts` in
`system.extraDependencies`.

If your Kiln build is available in a Cachix cache you trust, add the cache to
your Nix configuration with `cachix use <cache-name>`. In a declarative NixOS
configuration, add the cache URL to `nix.settings.substituters` and its public
signing key to `nix.settings.trusted-public-keys`. Nix can then download the
finished package during install or upgrade. Cache hits require the same system,
Kiln revision, and Nixpkgs revision as the cached build. If your Kiln input
follows your own Nixpkgs, the cache needs a build for that revision.

## Updating

**Settings → General → Version** shows the installed version and checks for a
newer one. Copies installed from the DMG, the Windows installer, or the AppImage
update in the app: choose **Update**, then **Restart**. Kiln installs nothing
until you ask. Other copies say when a release is out and link to it, and
copies built from source or with Nix never check. Those copies show a **Dev**
badge in place of the stage, so they are easy to tell from a release.

While **Check for updates automatically** is on, Kiln asks GitHub for the list
of releases shortly after launch and then twice a day. The request carries no
identifiers, only what any HTTPS request to GitHub does, such as your IP
address. Turn it off to check only when you choose **Check now**.

Every download is checked before it is installed: `SHA256SUMS` lists each
release file's SHA-256 and is signed with Kiln's release key, which the app has
built in. To check a download yourself with
[minisign](https://jedisct1.github.io/minisign/):

```sh
minisign -Vm SHA256SUMS -P RWT/np2KTzbTPWyT3sQE3YsjMRp2wPPT/sxs4n3r+qK2kXe06OUtP+ZF
sha256sum --check --ignore-missing SHA256SUMS
```

## Publishing a release

Releases are cut by [release-please](https://github.com/googleapis/release-please)
from the Conventional Commits on `main`:

1. Each push to `main` opens or updates a `chore: release <version>` pull
   request. It bumps the version in `Cargo.toml` and `Cargo.lock` and adds the
   release's `feat`, `fix`, and `perf` commits to `CHANGELOG.md`.
2. Merge that pull request to release. The workflow tags the version, builds
   every package, signs the checksums, and publishes the pre-release, which
   stays a draft until all of its files are uploaded.

### Publishing Nix binaries

The **Nix binary cache** workflow builds the flake on each push to `main`
and can also run manually from `main`. To enable it, create a public,
managed-signing [Cachix cache](https://docs.cachix.org/getting-started), set
the repository variable `NIX_CACHE_NAME` to its name, and add a cache-specific
write token as the Actions secret `CACHIX_AUTH_TOKEN`.

Each run publishes `x86_64-linux`, `aarch64-linux`, and `aarch64-darwin`
packages for Kiln's locked Nixpkgs revision. Set the optional repository
variable `NIX_CACHE_NIXPKGS_REV` to a full commit SHA from NixOS/nixpkgs to also
build for a downstream pin. Update that variable when the downstream pin
changes.

When a Cargo Git dependency changes, update its entry in
`packaging/nix/package.nix`. Build with `lib.fakeHash` for the changed entry to
get the hash for the new checkout.

### Versions and maturity

The version says how mature Kiln is, so an ordinary commit never changes the
stage. Only a `Release-As:` footer does.

| Stage | Version | Published as |
| --- | --- | --- |
| Pre-alpha | `0.0.N` | Pre-release |
| Alpha | `0.N.P` from `0.1.0` | Pre-release |
| Beta | `0.N.0-beta.K` | Pre-release |
| Release candidate | `1.0.0-rc.K` | Pre-release |
| Stable | `1.0.0` and later | Normal release |

Before 1.0, release-please uses `"bump-minor-pre-major": true` and
`"bump-patch-for-minor-pre-major": true` in `release-please-config.json`:
`fix`, `perf`, and `feat` bump the patch version, and `feat!` bumps the minor
version. After 1.0, `fix` and `perf` bump the patch version, `feat` the minor
version, and `feat!` the major version.

Milestone versions, such as `0.2.0` or `0.3.0-beta.1`, are never reached by
accumulating features. Choose one with a `Release-As:` footer when the
milestone is ready.

To promote Kiln or reach a milestone, add a footer to a commit on `main`, such
as `Release-As: 0.2.0`, `Release-As: 1.0.0-rc.1` or `Release-As: 1.0.0`.
Update the maturity notices in `README.md` and this document in the same
change. Let release-please update the version files and changelog.

The release title, its pre-release flag, the stage shown in the app, and the
notice in the release notes all follow from the version
(`packaging/stage.sh` and `update/release.rs`), so they need no edit.

Kiln offers updates to the newest published release. A build below 1.0, or a
release candidate, is offered pre-releases too; a stable build is only offered
stable releases. Release candidates sort below their release, so `1.0.0-rc.2`
updates to `1.0.0`.

The workflow needs the `MINISIGN_SECRET_KEY` secret: the contents of the
minisign secret key whose public half is in
`crates/kiln-core/src/release.rs`. macOS builds are signed and notarized
when `APPLE_CERTIFICATE` (a base64 `.p12`), `APPLE_CERTIFICATE_PASSWORD`,
`APPLE_SIGNING_IDENTITY`, `APPLE_ID`, `APPLE_TEAM_ID`, and `APPLE_APP_PASSWORD`
are set, and signed ad hoc otherwise.
