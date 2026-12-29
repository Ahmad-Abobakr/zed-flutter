# Flutter tooling for Zed (unofficial fork)

An **unofficial, experimental community fork** of [Zed](https://zed.dev) v1.33.0 that adds native Flutter tooling, built inside the editor under a dedicated Cargo feature.

> [!IMPORTANT]
> - **Status:** early alpha, source-only repository. There are no prebuilt binaries committed to the repo; build from source, or download the Linux `.deb` produced by the **Build Flutter Fork .deb** GitHub Actions workflow / prerelease.
> - **Tested platform:** Linux. Windows and macOS builds are currently unverified.
> - **Not affiliated with Zed Industries or the Flutter team.** This is a community experiment, not an official Zed or Flutter release.
> - **Contributions are welcome** — see [Contributing](#contributing) and [`CONTRIBUTING.md`](./CONTRIBUTING.md).

The Flutter panel lives in Zed's dock, defaults to the **left dock**, and can be moved to the **left, right, or bottom**. It can run Flutter apps, hot reload/restart them, browse devices, run Pub/Doctor commands, display the Flutter widget tree, and jump from a selected widget to its Dart source.

See **[FLUTTER.md](./FLUTTER.md)** for the detailed feature matrix, settings reference, architecture notes, and roadmap.

---

## Features

### What works today

- **Dockable Flutter panel** — left, right, or bottom dock; the selected position is persisted through `flutter.dock`.
- **Flutter status bar item** showing the current SDK/device state.
- **SDK discovery** from project FVM configuration, `flutter.sdk_path`, `FLUTTER_ROOT`, or `PATH`.
- **Device discovery and selection** using `flutter devices --machine`, with refresh and device cycling.
- **Run / Stop / Hot Reload / Hot Restart** driven through `flutter run --machine`.
- **Reload on save** with debounce when `flutter.hot_reload_on_save` is `reload` or `restart`; covers manual saves and autosave.
- **Pub actions and Doctor** — Pub Get, Upgrade, Outdated, and Doctor run in a terminal tab so you can follow their output and errors live (the panel then reports the exit status).
- **Terminal-integrated Run** — pressing **Run** starts the hosted Flutter session (reload/restart/inspector keep working through the daemon protocol) and opens a **Flutter: Run output** terminal tab tailing the session log, so build progress and errors print there live. A `flutter run` started outside the panel (for example in a terminal tab) is detected and shown in the panel status.
- **Widget tree inspector** — fetches Flutter's widget summary tree and displays it as a selectable tree. Rows truncate cleanly and stay readable in narrow dock panels, and the **Select Widget** button carries a widget-inspector icon.
- **Click-to-source** — selecting a widget row syncs Flutter's inspector selection and opens/highlights its Dart source location in Zed.
- **Select Widget mode** — VS Code Flutter inspector-style selection: enable it, tap a widget in the running app, and Zed follows the selected widget's `creationLocation` and jumps to its source. Polling only runs while the mode is active.
- **Inline Material icon previews** — in Dart files, `Icons.<name>` references render the matching glyph from the bundled Material Icons font inline in the editor, matching completion suggestions show the icon glyph in the completion menu, and Dart's Material icon HTML in hover/completion documentation renders as the icon glyph instead of raw markup.
- **Flutter debug toggles** — debug paint, baseline paint, repaint rainbow, performance overlay, inverted oversized images, and slow animations.
- **Open DevTools** for the running VM (currently opens DevTools in the external browser).
- **Interactive LSP refactoring** — includes upstream Zed PR #68403 (`interactiveResolve`, `command/resolve`, interactive enum picker), recorded as a separate general LSP commit rather than hidden behind `flutter_support`.
- **Linux `.deb` packaging** — `script/package-deb` packages a release bundle as `zed-flutter`, and `postinst` connects an existing `~/.local/zed.app` installation to the packaged app so package upgrades update the local install.

### Partial or not wired yet

- **Dart/Flutter refactoring and interactive LSP code actions** are partially available: the fork includes general LSP fixes for code action kinds, refresh/trigger handling, Material icon HTML in completion docs, and upstream PR #68403's interactive resolve/refactoring support, but broader Dart/Flutter code action coverage is still needed.
- **Closing labels** (`crates/flutter/src/closing_labels.rs`) are implemented and unit-tested but not wired into the Dart editor UI.
- **Launch configurations** are parsed in `crates/flutter/src/launch.rs`, but the Run button does not yet select `flutter.launch_configuration`.
- **Device polling settings** (`device_polling`, `device_poll_interval_ms`) exist in the schema but continuous polling is not fully wired.
- **Docked DevTools** — `devtools_launch_mode: "docked"` is accepted, but the UI only opens external browser DevTools.
- **Flutter icon rendering/polish** — `IconName::Flutter` and `IconName::WidgetInspector` exist; inline Material icon previews cover `Icons.<name>` constants, but other icon styles (Cupertino, custom fonts) are not previewed yet.
- **Widget properties panel** — only the summary widget tree is shown; selected widget properties and parent chain are not displayed.

### Not implemented yet

- Dart debugger, breakpoints, stepping, watch, and REPL integration.
- Embedded DevTools inside Zed.
- Automatic `flutter pub get` when `pubspec.yaml` changes.
- Emulator management, `flutter create`, test runner, and `flutter analyze` integration.
- Automated integration tests for panel actions, save-triggered reload, source jumping, docking, and Select Widget mode.
- macOS/Windows packages, code signing, and cross-platform testing (Linux `.deb` builds are available from the GitHub Actions workflow).

---

## Requirements

- **Linux** for the currently tested build path. See [Zed's Linux build docs](./docs/src/development/linux.md) for system details.
- **Flutter SDK** at runtime (not required to compile Zed). A recent stable Flutter 3.x SDK with Dart included is recommended.
- Rust toolchain: `rust-toolchain.toml` pins the expected version (currently `1.100.0`). Running `./script/linux` installs rustup if needed and installs the system libraries on supported Linux distributions.
- Enough time, RAM, and disk for a large Rust release build. On constrained machines, try `CARGO_BUILD_JOBS=1`.

---

## Quick start (build from source, Linux)

```bash
git clone https://github.com/Ahmad-Abobakr/zed-flutter.git
cd zed-flutter

# Install Linux build dependencies and rustup (if not already present).
./script/linux

# Build Zed with the Flutter tooling enabled.
cargo build --release -p zed --features flutter_support

# Launch it directly.
cargo run --release -p zed --features flutter_support
```

> [!NOTE]
> Flutter support is behind the `flutter_support` Cargo feature and is **not enabled by default**. A plain `cargo build`/`cargo run` produces upstream Zed without the Flutter panel.

Optional local packaging/install:

```bash
# Builds a release bundle and installs into ~/.local (replaces an existing
# ~/.local/zed.app if you have one; back it up first if needed).
./script/install-linux
```

The bundle scripts (`script/bundle-linux` and `script/bundle-windows.ps1`) enable `flutter_support`. On Linux you can also build a `.deb` locally from the release bundle:

```bash
./script/bundle-linux --skip-sentry
./script/package-deb --archive "target/release/zed-linux-$(uname -m).tar.gz" --output dist
sudo apt install ./dist/zed-flutter_*.deb
```

`postinst` detects the invoking user (`SUDO_USER`, or `ZED_FLUTTER_USER`/`ZED_FLUTTER_HOME` overrides), replaces an existing `~/.local/zed.app` that looks like a Zed install with a symlink to `/usr/lib/zed-flutter/zed.app`, and preserves an existing `~/.local/share/applications/dev.zed.Zed.desktop`. Subsequent `apt upgrade`/`dpkg -i` upgrades therefore update that local installation too. Uninstalling removes only package-owned links and the generated desktop entry.

The **Build Flutter Fork .deb** workflow (`.github/workflows/flutter-deb.yml`) builds the same package on Ubuntu 24.04, uploads it as a workflow artifact, and attaches it to a prerelease for `flutter-v*` tags or a manual `release_tag` input.

See [`FLUTTER.md`](./FLUTTER.md#building-and-installing-locally) for manual package layout and troubleshooting notes.

### Useful checks

```bash
./script/test-package-deb
cargo test -p flutter
cargo check -p flutter --features ui
cargo check -p zed --features flutter_support
```

---

## Using the Flutter panel

1. Open a Flutter project folder in Zed.
2. Open the **Flutter** icon/chip in the dock or status bar, or search the command palette for `flutter`.
3. Wait for the SDK/device scan; choose a device if several are available. Use **Refresh Devices** after connecting a device.
4. Use **Run**, **Reload**, **Restart**, and **Stop**.
5. Use **Refresh Widget Tree** and the inspector toggles while the app runs. Enable **Select Widget** and tap a widget in the running app to jump to its Dart source in Zed; clicking widget tree rows also jumps to source.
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

The fork intentionally extends Zed's settings schema with a top-level `flutter` block so schema validation, settings UI, and dock persistence understand it. Runtime parsing lives in `crates/flutter/src/settings.rs`; **keep both definitions in sync** when adding or renaming settings.

```jsonc
{
  "flutter": {
    "sdk_path": "/home/you/flutter",       // optional; also checks FLUTTER_ROOT, FVM, PATH
    "hot_reload_on_save": "reload",        // "manual_only" | "off" | "reload" | "restart"
    "reload_debounce_ms": 350,
    "auto_open_inspector": true,
    "show_device_status_item": true,
    "run_args": ["--dart-define=FOO=bar"],
    "dock": "left"                         // "left" | "right" | "bottom"
  }
}
```

Settings marked partial above may be accepted by the schema before their UI behavior is fully implemented.

---

## Project layout

- **`crates/flutter`** — self-contained Flutter tooling crate. Core modules are plain Rust and unit-testable without GPUI:
  - `sdk.rs`, `project.rs`, `devices.rs` — SDK/FVM resolution, project detection, device parsing/selection
  - `protocol.rs`, `process.rs`, `session.rs`, `logs.rs` — daemon protocol, process handling, session state machine, logs
  - `reload.rs` — save-to-reload debounce logic
  - `inspector.rs`, `devtools.rs`, `closing_labels.rs`, `launch.rs` — inspector parsing/selection, DevTools URLs, closing labels, launch configs
  - `pub_actions.rs`, `diagnostics.rs` — Pub commands and Doctor parsing
  - `settings.rs`, `jsonc.rs` — settings loading/validation
  - `material_icons.rs` / `material_icons_data.rs` — `Icons.<name>` scanner, Material Icons glyph lookup table, and completion metadata mapping
  - `ui/mod.rs`, `ui/icons.rs` — GPUI panel, status item, actions, worker thread, save-triggered reload, inspector source jumping, inline icon inlays, and completion icon provider (feature `ui`)
- **`crates/zed`** — minimal `flutter_support` hooks: initialization, panel/status registration, dock persistence, and the buffer-save watcher.
- **`crates/settings_content` / `crates/settings`** — `flutter` settings schema and VS Code import field initialization.
- **`crates/editor` / `crates/lsp` / `crates/project`** — general editor/LSP hooks: interactive refactoring from upstream PR #68403, glyph inlays (`InlayContent::Glyph` / `InlayId::Custom`), and a generic completion icon provider (not feature-gated; affect all languages and should be reviewed separately).
- **`assets/icons/flutter.svg`, `assets/icons/widget_inspector.svg`, `assets/fonts/material-icons/`** — icon/font assets with their license files; `crates/assets/src/assets.rs` and `crates/zed/src/main.rs` load bundled `.ttf`/`.otf` fonts at startup.
- **`script/package-deb`, `script/test-package-deb`** — Linux `.deb` builder and fast end-to-end packaging test (includes `postinst`/`postrm` migration checks).
- **`scripts/sync-upstream.sh`** — rebase the fork onto a stable Zed tag.
- **`.github/workflows/flutter-upstream-check.yml`** — CI checks for packaging, the core crate, GPUI integration, and integrated `zed` build.
- **`.github/workflows/flutter-deb.yml`** — builds and publishes the Linux `.deb` artifact/prerelease.

---

## Contributing

This project exists as a community effort because one maintainer cannot finish all the missing Dart/Flutter tooling alone. Contributions of code, testing, design, docs, and issue triage are all welcome.

**Good first areas:**

1. **Dart/Flutter refactoring and interactive LSP features** — code actions, quick fixes, organize imports, fix-all, and tests.
2. **Flutter icon rendering/polish** — improve the icon asset and theming across the dock and status bar.
3. **Wire partial features** — closing labels in the Dart editor, launch-configuration selection in Run, device polling, docked DevTools.
4. **Widget inspector depth** — properties panel, parent chain, richer tree details.
5. **Debugging** — Dart debug adapter, breakpoints, stepping, variables/watch.
6. **Pubspec awareness** — detect `pubspec.yaml` changes and offer/run Pub Get.
7. **Tests and CI** — integration tests for save-triggered reload, dock persistence, click-to-source, Select Widget polling, and settings schema/runtime parity.
8. **Packaging** — improve reproducibility/checksums for the Linux `tar.gz`/`.deb` workflow, and add macOS/Windows builds and testing.

How to get involved:

- Read [`CONTRIBUTING.md`](./CONTRIBUTING.md) and [`FLUTTER.md`](./FLUTTER.md).
- Open an issue using the **Flutter fork bug report** or **Flutter fork feature request** templates.
- Pick a roadmap item, comment on its issue (or open one), and start with a small focused PR.
- For UI/inspector/menu changes, include before/after screenshots or a short GIF and note the platform and Flutter version you tested with.
- If you plan to send a change upstream to Zed later, read [`UPSTREAM_CONTRIBUTING.md`](./UPSTREAM_CONTRIBUTING.md); upstream has its own design, AI, and CLA policies.

Keep Flutter-specific code in `crates/flutter`, keep hooks in existing crates minimal and behind `flutter_support`, and avoid unrelated refactoring in the same PR.

---

## Roadmap and upstream sync

See [`FLUTTER.md`](./FLUTTER.md#roadmap--good-first-issues) for the full roadmap and known limitations.

This public repository uses a compact **source-snapshot history** to keep clones small: the first commit is a snapshot of upstream Zed v1.33.0 (`3b41dc2616`), followed by this fork's commits only. Upstream license files, notices, and complete source are preserved in the tree. This does not remove any GPL rights; it only omits upstream Git history from the public branch.

The `upstream` remote points at `zed-industries/zed`; `origin` points at this fork. `scripts/sync-upstream.sh` is a maintainer helper that rebases a full-history branch onto a stable Zed tag (it requires a clone/branch that shares history with upstream), and refuses to run on the snapshot-history branch.

---

## License and attribution

This fork is based on [Zed](https://github.com/zed-industries/zed) v1.33.0 (upstream commit `3b41dc2616`), licensed primarily under **GPL-3.0-or-later**, with Apache-2.0 components where marked. See [`LICENSE-GPL`](./LICENSE-GPL), [`LICENSE-APACHE`](./LICENSE-APACHE), and `legal/` for upstream license information. If you distribute binaries built from this fork, provide the corresponding source and preserve upstream license notices.

This is an unofficial fork and is not affiliated with or endorsed by Zed Industries or Google/Flutter. Do not present builds from this repository as official Zed or Flutter releases.
