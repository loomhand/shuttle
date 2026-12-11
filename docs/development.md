# Development

## Build and test

```sh
cargo fmt --all --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
```

The toolchain is pinned in `rust-toolchain.toml`; the runner and daemon tests also run `node` from `PATH`, which must strip types as the archives' Node.js 24 does; CI's Rust and runtime jobs put the Node.js pinned in `packaging/pins` on `PATH`. The unit tests drive fake accessibility backends, a fake cua-driver and in-memory MCP sessions: none reads a real accessibility tree or sends input, so they are safe on the machine you work on. Anything that drives a real desktop runs in a virtual machine or a CI runner, never on a developer's own session.

`bash android/ui/build.sh OUT.jar` builds the Android UI server jar (it needs bash 4, a JDK, curl and GNU coreutils for `sha256sum` and `install -D`); `packaging/package.sh` takes it as `UI_JAR` for the Linux archive, and CI builds it twice to check the build is reproducible.

The Windows code builds only for Windows; from another host, `cargo clippy --all-targets --target x86_64-pc-windows-gnu -- -D warnings` checks it.

The runtime is TypeScript; the archives carry the `.mts` sources and, next to them, `.mjs` files with the types stripped by `packaging/runtime.mjs`. The runner takes the `.mjs` when the runtime has `entry.mjs`, so a `gui_plan` run does not load Node's type stripper. `script_run` always writes `code` as a `.mts` file, so `code` loads it; a JavaScript file given as `script` skips it only when its own imports are `.mjs` or `.js` too. Scripts may still import the `.mts` sources. `npm ci && npm run typecheck` in `runtime/` checks it and its tests with `strict` and `noUncheckedIndexedAccess`. The runtime tests run on Linux, macOS and Windows with the Node.js release the archives bundle; each fake daemon a test starts points `HOME` at its own temporary directory, and each test file sets `SHUTTLE_FLOWS` once to a temporary directory of its own:

```sh
node --test runtime/test/*.test.mts
```

CI runs the Rust gates on Linux (x64, arm64), macOS (arm64, x64) and Windows (x64), the runtime tests on Linux (x64), macOS (arm64) and Windows (x64) and its typecheck on Linux, shellcheck on Linux, and `cargo deny --locked check advisories` against the RustSec advisories, with the exceptions in `deny.toml`; on Windows it also builds the release binary and fails when it imports the Visual C++ runtime (`packaging/crt.ps1`).

## Release

1. Add a `## X.Y.Z - date` section to `CHANGELOG.md`; it becomes the release notes.
2. Set `version` in the workspace `Cargo.toml`, run `cargo check` so `Cargo.lock` follows (CI and the release build with `--locked`), and commit both.
3. Tag that commit on `main` as `vX.Y.Z` and push the tag.
4. When the release workflow has published the prerelease, run `packaging/release-macos.sh vX.Y.Z` from a clean checkout of the tag on a Mac whose keychain holds the Developer ID Application identity, with `NOTARY_KEY`, `NOTARY_KEY_ID` and `NOTARY_ISSUER` set to an App Store Connect API key. Once it has uploaded the signed archives, a rerun cannot pass its attestation check: if only the `SHA256SUMS` upload failed, run `gh release upload vX.Y.Z SHA256SUMS --clobber -R loomhand/shuttle` in the work directory it kept, then `gh workflow run release-verify.yml -R loomhand/shuttle -f tag=vX.Y.Z`; any other failure after the upload means the next patch release.

The release workflow fails a tag that is not on `main`, that differs from the `Cargo.toml` version or whose version has no notes in `CHANGELOG.md`, runs CI, and only then builds the five archives (the macOS x64 one on the arm64 macOS runner, where its x64 Node.js strips the runtime's types under Rosetta), fails when an executable in the Windows archive imports the Visual C++ runtime, writes `SHA256SUMS`, attests the provenance of every file and publishes them as a prerelease. `release-macos.sh` then checks each macOS archive against its attestation, signs the `Shuttle.app` in both macOS archives with the Developer ID (hardened runtime; `packaging/macos/*.entitlements` let the app and cua-driver send Apple Events and Node.js run its JIT and native addons), notarizes and staples it, replaces the two archives and `SHA256SUMS` in the prerelease, and starts the `release-verify` workflow. That workflow installs the release with `install.sh` and `install.ps1` on fresh runners (Linux in `ubuntu:22.04` and `ubuntu:24.04` containers, so the glibc 2.31 floor the Linux archives are built for in `debian:11` is not run there), checks on macOS that the installed app is notarized, asks each installed binary for `status` over MCP, and only then takes it out of prerelease, marking it the latest unless a newer release is already out. A failed install job leaves it a prerelease: fix the cause and tag the next patch version; a published tag is never moved.

## Third-party pins

`packaging/pins` lists the cua-driver and Node.js archive of each platform with its sha256; `packaging/fetch.sh`, which `packaging/package.sh` and CI use, refuses an archive whose sha256 differs. The other tools the workflows download, rustup-init, cargo-deny and the r8 jar of the Android UI server, are checked by sha256 too, and the JDK is pinned by its exact version; GitHub Actions are pinned by exact release tag, not by commit, and container images by tag.

- **Node.js:** take the archive names and sums from `https://nodejs.org/dist/vX.Y.Z/SHASUMS256.txt`.
- **cua-driver:** tag `vX.Y.Z-loomhand.N` on [loomhand/cua](https://github.com/loomhand/cua); its `Fork: Release` workflow publishes the five archives with `SHA256SUMS`, and a published release is never overwritten. shuttle needs this fork: on macOS and Windows a computer click on a text field asks the driver for `verify_hit`, which only the fork knows, so a build without a bundled driver that talks to an upstream cua-driver fails those clicks.
