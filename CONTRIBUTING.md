# Contributing to the Flutter fork of Zed

Thanks for helping improve native Flutter tooling in Zed! This is an unofficial, experimental community fork, and contributions of all sizes are welcome: code, tests, docs, design feedback, bug reports, and testing on different platforms.

Before participating, note that this project is not affiliated with Zed Industries or the Flutter team. Upstream Zed's original contribution guide is preserved in [`UPSTREAM_CONTRIBUTING.md`](./UPSTREAM_CONTRIBUTING.md) for anyone preparing a change to submit upstream.

## Ways to help

- Try a build and report reproducible bugs with the **Flutter fork bug report** issue template.
- Pick a roadmap item from [`FLUTTER.md`](./FLUTTER.md#roadmap--good-first-issues) or comment on an existing issue to claim it.
- Improve documentation, build instructions, screenshots/GIFs, and packaging.
- Add tests for core Flutter logic or manual verification checklists for UI flows.
- Review other contributors' PRs, especially UI, Dart LSP, and Flutter daemon behavior.
- Test on Windows/macOS or help build release packages and CI artifacts.

If you are unsure where to start, open an issue (or comment on an existing one) describing what you'd like to work on. Small, focused first PRs are easiest to review.

## Development setup

See [README.md](./README.md#quick-start-build-from-source-linux) and [FLUTTER.md](./FLUTTER.md#building-and-installing-locally). On Linux:

```bash
./script/linux
./script/test-package-deb
cargo test -p flutter
cargo check -p flutter --features ui
cargo check -p zed --features flutter_support
```

To run the editor with Flutter support:

```bash
cargo run --release -p zed --features flutter_support
```

Flutter support is **not** enabled in a plain build; `--features flutter_support` is required.

## Guidelines

1. **Branch from `flutter-support`** (the default branch) and keep unrelated changes separate.
2. **Keep Flutter logic in `crates/flutter`.** Keep hooks in existing Zed crates minimal, documented, and behind `flutter_support` when they are fork-specific.
3. **Update both settings definitions** if you add or rename a setting:
   - `crates/flutter/src/settings.rs` (runtime parsing/validation)
   - `crates/settings_content/src/settings_content.rs` (schema, UI, persistence)
4. **Prefer focused PRs.** Do not mix unrelated formatting, refactors, or new features into one PR.
5. **Add tests where practical.** Core modules in `crates/flutter` should be unit-testable without GPUI. For UI/inspector/session changes, include steps and expected results for manual testing.
6. **Include platform details.** Note Linux distribution/display server (X11/Wayland), Flutter version, and whether you built with `flutter_support`.
7. **UI changes**: include before/after screenshots or a short GIF when possible.
8. **General LSP/editor changes** outside `crates/flutter` affect all languages. Call them out explicitly in the PR description and keep them in separate commits/PRs if possible.
9. **Don't commit** `target/`, local logs, IDE files, secrets, or machine-specific paths.
10. **Explain your changes.** You should understand and be able to discuss the code you submit. If you use LLM assistance, review it carefully and disclose it in the PR description.

## Reporting bugs

Use the **Flutter fork bug report** template. Include:

- fork commit (`git rev-parse --short HEAD`),
- OS, desktop session, display server,
- Flutter/Dart version (`flutter --version`),
- Flutter feature/area affected,
- exact reproduction steps, expected vs. actual behavior,
- panel/terminal output or crash messages (remove secrets and private code).

## Pull requests

Use the PR template and keep the description clear:

- what changed and why,
- how you verified it (commands/tests/manual steps),
- screenshots/GIF for UI changes,
- known limitations or follow-up work.

By contributing, you agree that your contributions are provided under the repository's existing licenses (primarily GPL-3.0-or-later, with Apache-2.0 components where marked). No CLA is required for contributing to this fork. If you later submit a change upstream to Zed, upstream's own CLA and policies apply — see [`UPSTREAM_CONTRIBUTING.md`](./UPSTREAM_CONTRIBUTING.md).

## Upstream changes

This public repository uses a compact source-snapshot history (one Zed v1.33.0 snapshot commit plus fork commits) to keep clones small. `upstream` points at `zed-industries/zed`; `origin` points at this fork.

`./scripts/sync-upstream.sh v1.33.0` is a maintainer helper for full-history branches and refuses to run on the snapshot-history branch. If you are preparing a change for upstream, compare against the v1.33.0 snapshot and follow [`UPSTREAM_CONTRIBUTING.md`](./UPSTREAM_CONTRIBUTING.md) before opening a PR in `zed-industries/zed`.
