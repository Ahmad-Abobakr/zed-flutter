//! Inline Material icon previews and completion icons for Dart buffers.

use std::any::Any;

use editor::{Addon, Editor, Inlay, set_completion_icon_provider};
use gpui::{App, Context, Entity, Subscription};
use multi_buffer::{Event as MultiBufferEvent, MultiBuffer, MultiBufferOffset};
use project::{Completion, InlayId};

use crate::material_icons::{
    MATERIAL_ICONS_FONT_FAMILY, find_icon_references, glyph_for_completion, glyph_for_html_icon,
};

struct FlutterIconInlayAddon {
    _subscription: Subscription,
    inlay_ids: Vec<InlayId>,
    signature: Vec<(usize, char)>,
}

impl Addon for FlutterIconInlayAddon {
    fn to_any(&self) -> &dyn Any {
        self
    }

    fn to_any_mut(&mut self) -> Option<&mut dyn Any> {
        Some(self)
    }
}

struct FlutterCompletionIconProvider;

impl editor::CompletionIconProvider for FlutterCompletionIconProvider {
    fn icon_for(&self, completion: &Completion) -> Option<editor::CompletionIcon> {
        let lsp_completion = completion.source.lsp_completion(false)?;
        let data_ref = lsp_completion
            .data
            .as_ref()
            .and_then(|data| data.get("ref"))
            .and_then(|value| value.as_str());
        let glyph = glyph_for_completion(
            &lsp_completion.label,
            lsp_completion.detail.as_deref(),
            data_ref,
        )?;
        Some(editor::CompletionIcon {
            font_family: MATERIAL_ICONS_FONT_FAMILY.into(),
            glyph,
        })
    }
}

struct FlutterMaterialIconProvider;

impl markdown::MaterialIconProvider for FlutterMaterialIconProvider {
    fn icon_font_family(&self, _class_attr: &str) -> Option<gpui::SharedString> {
        Some(MATERIAL_ICONS_FONT_FAMILY.into())
    }

    fn icon_glyph(&self, class_attr: &str, name: &str) -> Option<char> {
        glyph_for_html_icon(class_attr, name)
    }
}

pub fn init(cx: &mut App) {
    set_completion_icon_provider(FlutterCompletionIconProvider, cx);
    markdown::set_material_icon_provider(FlutterMaterialIconProvider, cx);

    cx.observe_new(|editor: &mut Editor, _window, cx| {
        if !editor.mode().is_full() {
            return;
        }

        let buffer = editor.buffer().clone();
        let subscription = cx.subscribe(
            &buffer,
            |editor: &mut Editor,
             _buffer: Entity<MultiBuffer>,
             event: &MultiBufferEvent,
             cx: &mut Context<Editor>| {
                if matches!(
                    event,
                    MultiBufferEvent::Edited { .. }
                        | MultiBufferEvent::BuffersEdited { .. }
                        | MultiBufferEvent::LanguageChanged(..)
                        | MultiBufferEvent::Reloaded
                        | MultiBufferEvent::BuffersRemoved { .. }
                ) {
                    refresh_icon_inlays(editor, cx);
                }
            },
        );

        editor.register_addon(FlutterIconInlayAddon {
            _subscription: subscription,
            inlay_ids: Vec::new(),
            signature: Vec::new(),
        });
        refresh_icon_inlays(editor, cx);
    })
    .detach();
}

fn refresh_icon_inlays(editor: &mut Editor, cx: &mut Context<Editor>) {
    let snapshot = editor.buffer().read(cx).snapshot(cx);
    let mut signature = Vec::new();
    let mut inlays = Vec::new();

    if let Some(buffer_snapshot) = snapshot.as_singleton()
        && buffer_snapshot
            .language()
            .is_some_and(|language| language.name() == "Dart")
    {
        let text = buffer_snapshot.text();
        for (index, reference) in find_icon_references(&text).into_iter().enumerate() {
            signature.push((reference.start, reference.glyph));
            inlays.push(Inlay::glyph(
                index,
                snapshot.anchor_before(MultiBufferOffset(reference.start)),
                reference.glyph,
                MATERIAL_ICONS_FONT_FAMILY,
            ));
        }
    }

    let previous_signature = editor
        .addon::<FlutterIconInlayAddon>()
        .map(|addon| addon.signature.clone())
        .unwrap_or_default();
    if previous_signature == signature {
        return;
    }

    let previous_ids = editor
        .addon::<FlutterIconInlayAddon>()
        .map(|addon| addon.inlay_ids.clone())
        .unwrap_or_default();
    let new_ids = (0..inlays.len()).map(InlayId::Custom).collect::<Vec<_>>();

    editor.splice_inlays(&previous_ids, inlays, cx);

    if let Some(addon) = editor.addon_mut::<FlutterIconInlayAddon>() {
        addon.inlay_ids = new_ids;
        addon.signature = signature;
    }
}
