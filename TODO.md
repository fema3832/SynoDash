# SynoDash TODO

Priority: **P0** = release blocker, **P1** = next, **P2** = later.

## Now

- [ ] Add 2–3 real screenshots or a short demo GIF to the README.
- [ ] Add a `SHA256SUMS` file to the release job.
- [ ] Decide the versioning strategy: moving `latest` only, or versioned
      `v0.1.x` tags in addition.
- [ ] Test the Windows, Linux and macOS archives manually on clean
      machines/VMs.
- [ ] Add a short troubleshooting section to the README (certificate errors,
      SSH, SMB).

## Next

- [ ] Cross-platform password storage (macOS Keychain, Linux Secret Service).
- [ ] Build and publish macOS x86_64 or a universal binary.
- [ ] Sign/notarize macOS builds; optionally sign Windows builds.
- [ ] Add AppImage, `.dmg` and winget/Homebrew packaging.
- [ ] Add `cargo fmt --check` and `cargo clippy -- -D warnings` to CI once the
      codebase is clean.
- [ ] Add unit tests for `config_dir`, `dest_segments`, `resolve_folder` and
      API parsing.
- [ ] Add `CHANGELOG.md` and release notes.

## Later

- [ ] Split `src/main.rs` into modules (API, SSH, config, platform, UI).
- [ ] Add integration tests with a mock DSM server.
- [ ] Add more UI languages.
- [ ] Add optional update checks without telemetry.
- [ ] Improve accessibility and keyboard navigation.
- [ ] Add GitHub issue/PR templates and `CONTRIBUTING.md`.

## Done

- [x] Cross-platform CI builds for Windows, Linux and macOS.
- [x] Proper `.zip` / `.tar.gz` release artifacts with platform/arch names.
- [x] Release job removes stale assets before publishing.
- [x] Rename the project to SynoDash and update identifiers.
- [x] Remove personal identifiers from the working tree and git history.
- [x] Rewrite the README and add the MIT license.
- [x] Remove the unused workflow env and add `/dist/` to `.gitignore`.
- [x] Delete local stale `v0.1.0` / `v0.2.0` tags.
