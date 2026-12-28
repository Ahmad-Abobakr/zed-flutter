//! Optional provider for rendering a font glyph in place of a completion's
//! default icon.
//!
//! Language integrations (for example, Flutter's Material icons) can register a
//! provider that maps particular completion items to a glyph from a bundled
//! font. This keeps the completion menu generic while allowing richer icons
//! for specific ecosystems.

use std::sync::Arc;

use gpui::{App, Global, SharedString};
use project::Completion;

/// A font glyph to display as a completion icon.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompletionIcon {
    /// Font family containing the glyph.
    pub font_family: SharedString,
    /// Glyph character to render.
    pub glyph: char,
}

/// Maps completion items to font-glyph icons.
pub trait CompletionIconProvider {
    /// Returns a glyph icon for the completion, if one is available.
    fn icon_for(&self, completion: &Completion) -> Option<CompletionIcon>;
}

/// Registers the global completion icon provider.
pub fn set_completion_icon_provider(provider: impl CompletionIconProvider + 'static, cx: &mut App) {
    cx.set_global(GlobalCompletionIconProvider(Arc::new(provider)));
}

struct GlobalCompletionIconProvider(Arc<dyn CompletionIconProvider>);

impl Global for GlobalCompletionIconProvider {}

pub(crate) fn completion_icon(completion: &Completion, cx: &App) -> Option<CompletionIcon> {
    cx.try_global::<GlobalCompletionIconProvider>()?
        .0
        .icon_for(completion)
}
