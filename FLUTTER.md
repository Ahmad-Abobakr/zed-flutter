# Native Flutter tooling for Zed

This repository is an **unofficial, experimental community fork** of [Zed](https://zed.dev) v1.33.0 that adds native Flutter tooling under the Cargo feature `flutter_support`. It is not affiliated with or endorsed by Zed Industries.

**Status:** early alpha, Linux-tested, source-only, community-maintained. There are no prebuilt binaries or packages yet. The maintainer has tested the core suite and a release build locally, but integrated UI flows do not yet have automated coverage. Windows and macOS builds are unverified. Expect rough edges, and please file reproducible issues or open PRs.

**Start here:** [README.md](./README.md) for the project overview and quick start, and [CONTRIBUTING.md](./CONTRIBUTING.md) for contribution guidelines, good first issues, and reporting bugs.

---

## Features

### Working

- **Flutter panel** in the left, right, or bottom dock (default: left). The chosen position is saved to `flutter.dock`.
- **Status bar item** with the current device/SDK state.
- **SDK discovery** from project FVM configuration, `flutter.sdk_path`, `FLUTTER_ROOT`, or `PATH`.
- **Device discovery/selection** using `flutter devices --machine`, with Refresh Devices and device cycling.
- **Run / Stop / Hot Reload / Hot Restart** driven through `flutter run --machine`.
- **Reload on save** with debounce when `flutter.hot_reload_on_save` is `reload` or `restart`. The buffer watcher covers manual saves and autosave.
- **Pub actions**: Pub Get, Upgrade, Outdated, plus Doctor, with output written to the panel.
- **Widget tree inspector**: requests Flutter's widget summary tree and renders it as a selectable tree.
- **Click-to-source**: clicking a widget row synchronizes Flutter's inspector selection and opens/highlights the widget's Dart source location in Zed.
- **Select Widget mode** (VS Code Flutter inspector style): enable it, tap a widget in the running app, and Zed follows the selected widget's `creationLocation` and jumps to its source. Polling is active only while the mode is enabled.
- **Flutter debug toggles**: debug paint, baseline paint, repaint rainbow, performance overlay, inverted oversized images, slow animations.
- **Open DevTools** for the running VM (currently always opens the external browser).

### Partial or not yet wired

These exist in the core crate or settings schema but still need editor/UI integration:

- **Dart/Flutter refactoring and interactive LSP code actions** are incomplete. The fork currently includes general LSP fixes for code action kinds, code action refresh/trigger handling, and Material icon HTML in completion docs, but more Dart/Flutter interactive LSP behavior is needed.
- **Closing labels** (`crates/flutter/src/closing_labels.rs`) are implemented and unit-tested, but not yet wired into the Dart editor UI.
- **Launch configurations** are parsed in `crates/flutter/src/launch.rs`, but the Run button does not yet select `flutter.launch_configuration`.
- **Device polling settings** (`device_polling`, `device_poll_interval_ms`) exist in the schema; continuous background polling is not fully wired.
- **Docked DevTools**: `devtools_launch_mode: "docked"` is accepted, but the UI only opens external browser DevTools.
- **Flutter icon rendering/polish**: an `IconName::Flutter` asset exists, but icon quality, branding, and theming need review.
- **Widget properties panel**: only the summary widget tree is shown; selected widget properties/parent chain are not displayed.

### Not implemented yet

- Dart debugger/breakpoints/stepping/watch/REPL integration.
- Embedded DevTools inside Zed.
- Automatic `flutter pub get` when `pubspec.yaml` changes.
- Emulator management, `flutter create`, test runner, and analyze integration.
- Automated UI/integration tests for panel actions, save-triggered reload, source jumping, and docking.
- Packaged binaries for macOS/Windows, release signing, and cross-platform testing.

---

## Building and installing locally

Requirements:

- Linux (currently the only tested platform; Windows/macOS are unverified).
- Rust toolchain pinned by `rust-toolchain.toml`.
- Build libraries for Zed; on supported Linux distros run `./script/linux` (installs system dependencies and rustup if needed). See [Zed's Linux development docs](./docs/src/development/linux.md) for details.
- Flutter SDK at runtime only (not required to compile Zed). Make sure `flutter` is on `PATH`, configured via `FLUTTER_ROOT`, pinned via FVM, or set `flutter.sdk_path`.

A release build of Zed is large. Allow time and disk space; on memory- or disk-constrained machines, use `CARGO_BUILD_JOBS=1`.

### Build and run from source

Flutter support is **not enabled by default**; pass `--features flutter_support`:

```bash
# From the repository root
./script/linux
cargo build --release -p zed --features flutter_support
cargo run --release -p zed --features flutter_support
```

For a development build, `cargo run -p zed --features flutter_support` also works but is slower at runtime. If your dependencies are already cached, you can add `--locked --offline`.

### Bundle and install into `~/.local` (optional, Linux)

`./script/install-linux` runs `script/bundle-linux` (which now enables `flutter_support`), builds a release tarball, and installs it into `~/.local/zed.app` with a `~/.local/bin/zed` symlink and desktop entries. **This replaces an existing `~/.local/zed.app`; back it up first if needed.** Alternatively, build manually with `cargo build --release -p zed --features flutter_support` and `cargo build --release -p cli`.

The Linux package layout matters: `bin/zed` is the CLI launcher and `libexec/zed-editor` is the editor (the editor is `target/release/zed`; the CLI is `target/release/cli`). If you package manually:

```bash
# Example manual install into an existing ~/.local/zed.app layout; back it up first.
cp -a ~/.local/zed.app ~/.local/zed.app.bak

install -m 755 target/release/zed ~/.local/zed.app/libexec/zed-editor.new
if [ -z "$(patchelf --print-rpath ~/.local/zed.app/libexec/zed-editor.new 2>/dev/null)" ]; then
  patchelf --force-rpath --set-rpath '$ORIGIN/../lib:/usr/lib/x86_64-linux-gnu' \
    ~/.local/zed.app/libexec/zed-editor.new
fi
mv ~/.local/zed.app/libexec/zed-editor.new ~/.local/zed.app/libexec/zed-editor

install -m 755 target/release/cli ~/.local/zed.app/bin/zed.new
mv ~/.local/zed.app/bin/zed.new ~/.local/zed.app/bin/zed
```

Verify the launcher with `~/.local/bin/zed --help` (this Zed version does not support `--version`). Never copy `target/release/zed` over `bin/zed`.

### Windows/macOS

Windows and macOS builds are not yet verified by this fork. The upstream Windows bundle script (`script/bundle-windows.ps1`) has been updated to enable `flutter_support`, but expect to adjust runner paths/tools. Contributions for packaging and cross-platform testing are welcome.

### Tests and checks

```bash
cargo test -p flutter
cargo check -p flutter --features ui
cargo check -p zed --features flutter_support
```

---

## Using the Flutter panel

1. Open a Flutter project folder in Zed.
2. Click the **Flutter** icon/chip in the dock or status bar, or open the command palette and search `flutter`.
3. Wait for the SDK/device scan, choosing a device if several are connected; use **Refresh Devices** after plugging in a device.
4. Use **Run**, **Reload**, **Restart**, and **Stop**.
5. Enable **Select Widget** in the panel, then tap a widget in the running app to highlight its Dart source in Zed. You can also click entries in the widget tree directly.
6. Use **Pub Get**, **Upgrade**, **Outdated**, and **Doctor** from the panel.

### Actions

- `flutter::Run`
- `flutter::Stop`
- `flutter::HotReload`
- `flutter::HotRestart`
- `flutter::ToggleInspector`
- `flutter::OpenDevTools`
- `flutter::PubGet`
- `flutter::PubUpgrade`
- `flutter::PubOutdated`
- `flutter::Doctor`

### Settings

The fork intentionally extends Zed's settings schema with a top-level `flutter` block (in `crates/settings_content/src/settings_content.rs`) so the schema, settings UI, and dock persistence understand it. Runtime parsing lives in `crates/flutter/src/settings.rs`; **keep the two definitions in sync** when adding or renaming settings.

```jsonc
{
  "flutter": {
    "sdk_path": "/home/you/flutter",
    "hot_reload_on_save": "reload",   // "manual_only" | "off" | "reload" | "restart"
    "reload_debounce_ms": 350,
    "auto_open_inspector": true,
    "show_device_status_item": true,
    "run_args": ["--dart-define=FOO=bar"],
    "dock": "left"                    // "left" | "right" | "bottom"
  }
}
```

`flutter.sdk_path` is optional when Flutter is on `PATH`, in `FLUTTER_ROOT`, or pinned by FVM. Settings marked partial above may be accepted by the schema before their UI behavior is fully implemented.

---

## Architecture

- `crates/flutter` — self-contained Flutter tooling crate; core modules are plain Rust and unit-testable without GPUI:
  - `sdk.rs`, `project.rs`, `devices.rs` — SDK/FVM resolution, project detection, device parsing/selection
  - `protocol.rs`, `process.rs`, `session.rs`, `logs.rs` — daemon protocol, process handling, session state machine, logs
  - `reload.rs` — save-to-reload debounce logic
  - `inspector.rs`, `devtools.rs`, `closing_labels.rs`, `launch.rs` — inspector parsing/selection, DevTools URLs, closing labels, launch configs
  - `pub_actions.rs`, `diagnostics.rs` — Pub commands and Doctor parsing
  - `settings.rs`, `jsonc.rs` — settings loading/validation
  - `ui/mod.rs` — GPUI panel, status item, actions, worker thread, save-triggered reload, inspector source jumping (feature `ui`)
- `crates/zed/src/main.rs` — calls `flutter::init(cx)` behind `#[cfg(feature = "flutter_support")]`.
- `crates/zed/src/zed.rs` — registers the workspace panel/status item, source opener, dock-position persistence callback, and buffer-save watcher behind `flutter_support`.
- `crates/settings_content/src/settings_content.rs` and `crates/settings/src/vscode_import.rs` — fork settings schema and VS Code import field initialization.
- `crates/editor/src/code_actions.rs`, `crates/lsp/src/lsp.rs`, `crates/project/src/lsp_command.rs`, `crates/project/src/lsp_store.rs` — general Dart/Flutter LSP compatibility fixes (code action kinds/refresh/trigger handling and Material icon doc cleanup). These are not feature-gated and affect all languages; reviewers should evaluate them separately.
- `assets/icons/flutter.svg`, `crates/icons/src/icons.rs`, `crates/assets/build.rs` — Flutter icon asset and rebuild tracking.
- `scripts/sync-upstream.sh` — maintainer helper to rebase a full-history branch onto a stable Zed tag (requires upstream history; the public branch uses a small source-snapshot history).
- `.github/workflows/flutter-upstream-check.yml` — CI checks for the core crate, GPUI crate, and integrated `zed` build.

---

## Roadmap / good first issues

Contributions are especially welcome for:

1. **Dart/Flutter refactoring and LSP interactive features** — complete code action support (extract/inline/rewrite/organize imports/fix all), verify Dart quick fixes, and add tests.
2. **Flutter icon rendering/polish** — improve the icon asset and theming/rendering across dock and status bar; ensure release asset embedding picks up changes.
3. **Wire partial features** — closing labels in the Dart editor, launch-configuration selection in Run, device polling, docked DevTools.
4. **Widget inspector depth** — properties panel, parent chain, richer tree details.
5. **Debugging** — Dart debug adapter, breakpoints, stepping, variables/watch.
6. **Pubspec awareness** — detect `pubspec.yaml` changes and offer/run Pub Get.
7. **Tests and CI** — integration tests for save-triggered reload dedup/autosave, dock persistence, click-to-source, select-widget polling, and settings schema/runtime parity.
8. **Packaging** — reproducible Linux packages/install script, checksums, macOS/Windows builds and testing.

If you want to pick something up, use the **Flutter fork bug report** or **Flutter fork feature request** issue templates to describe the scope, or start a draft PR. Small, focused PRs with a clear test or manual verification checklist are easiest to review.

---

## Contributing

See **[CONTRIBUTING.md](./CONTRIBUTING.md)** for the full contribution guide, reporting checklist, and development setup. Quick version:

1. Branch from `flutter-support` (the default branch); keep unrelated changes separate.
2. Prefer putting Flutter logic in `crates/flutter` and keep upstream crates to minimal, documented hooks behind `flutter_support`.
3. If you touch settings, update **both** `crates/flutter/src/settings.rs` and `crates/settings_content/src/settings_content.rs`.
4. Run the checks relevant to your change:
   ```bash
   cargo test -p flutter
   cargo check -p flutter --features ui
   cargo check -p zed --features flutter_support
   ```
5. For inspector or session changes, test with a real Flutter app and include before/after notes or screenshots/GIFs in the PR.
6. Do not commit `target/`, local logs, or machine-specific paths.

Useful commands:

```bash
# Core Flutter crate tests
cargo test -p flutter

# Maintainer sync of a full-history branch onto a stable Zed tag
# (does not apply to the public source-snapshot branch)
./scripts/sync-upstream.sh v1.33.0
```

---

## License and branding

Zed is licensed primarily under GPL-3.0-or-later, with Apache-2.0 components where marked; see `LICENSE-GPL` and `LICENSE-APACHE`. If you distribute binaries built from this fork, provide the corresponding source and keep upstream license notices. This is an unofficial fork; do not present it as an official Zed or Flutter release.
