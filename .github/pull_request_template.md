## Summary

What does this change, and why is it useful for the Flutter fork?
Link related issues with "Closes #123" where applicable.

## Testing

- [ ] `cargo test -p flutter`
- [ ] `cargo check -p flutter --features ui`
- [ ] `cargo check -p zed --features flutter_support`
- [ ] Manually tested in Zed with `--features flutter_support` (describe platform, Flutter version, and steps)

Add screenshots/GIFs for UI, inspector, or panel changes, and note any remaining limitations.

## Notes for reviewers

- Does this touch files outside `crates/flutter`? If so, explain why and whether the change affects all languages/platforms.
- If settings changed, were both `crates/flutter/src/settings.rs` and `crates/settings_content/src/settings_content.rs` updated?
- For UI changes, screenshots or a short GIF are appreciated.
