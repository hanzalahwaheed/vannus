//! Native dialogs that build a [`TransformStep`] from user input.
//!
//! Every builder may run again while its dialog is open. Entities that hold
//! editing state, such as [`InputState`] and [`SelectState`], are created by
//! the `open` functions before `window.open_dialog`, never inside a builder.

pub mod filter_dialog;
pub mod group_dialog;
pub mod rename_cast;

use std::cell::Cell;
use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::notification::Notification;
use gpui_kit::component::radio::RadioGroup;
use gpui_kit::component::select::SelectState;
use gpui_kit::component::{ActiveTheme as _, IndexPath, Sizable as _, WindowExt as _, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::engine::TransformStep;
use crate::state::WorkspaceState;

/// Validation and apply callback shared by a dialog and its Apply button.
pub(crate) type DialogApply = Rc<dyn Fn(&mut Window, &mut App) -> bool>;

/// Create a select state over text items with an optional initial selection.
pub(crate) fn select_items(
    items: Vec<String>,
    selected: Option<usize>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<SelectState<Vec<String>>> {
    let selected = selected.map(IndexPath::new);
    cx.new(|cx| SelectState::new(items, selected, window, cx))
}

/// Split a comma-separated column list into trimmed, non-empty names.
pub(crate) fn parse_keys(input: &str) -> Vec<String> {
    let mut keys: Vec<String> = Vec::new();
    for part in input.split(',') {
        let name = part.trim();
        if name.is_empty() {
            continue;
        }
        if !keys.iter().any(|existing| existing == name) {
            keys.push(name.to_string());
        }
    }
    keys
}

/// A persistent single-choice radio group.
///
/// The chosen index lives in a [`Rc<Cell<usize>>`] created by the caller, so
/// rerunning the dialog builder never resets the selection.
pub(crate) struct ChoiceGroup {
    labels: &'static [&'static str],
    selected: Rc<Cell<usize>>,
}

/// Create a radio group and return the shared selection handle.
pub(crate) fn choice_group(
    labels: &'static [&'static str],
    selected: usize,
    cx: &mut App,
) -> (Entity<ChoiceGroup>, Rc<Cell<usize>>) {
    let choice = Rc::new(Cell::new(selected));
    let view = cx.new(|_| ChoiceGroup {
        labels,
        selected: choice.clone(),
    });
    (view, choice)
}

impl Render for ChoiceGroup {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let selected = self.selected.clone();
        let view = cx.entity().downgrade();

        RadioGroup::new(("choice-group", cx.entity_id()))
            .selected_index(Some(self.selected.get()))
            .on_change(move |index, _, cx| {
                selected.set(*index);
                let _ = view.update(cx, |_, cx| cx.notify());
            })
            .children(self.labels.iter().copied())
    }
}

/// Apply a step through the workspace state and report a failed mutation.
///
/// Returns `true` only when the engine applied the step. On failure the
/// latest workspace error is shown as a notification and the caller keeps its
/// dialog open.
pub(crate) fn apply_step(
    state: &WeakEntity<WorkspaceState>,
    step: TransformStep,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    let applied = state
        .update(cx, |state, cx| state.add_step(step, window, cx))
        .unwrap_or(false);

    if !applied {
        let message = state
            .read_with(&*cx, |state, _| {
                state
                    .error()
                    .map(str::to_string)
                    .unwrap_or_else(|| "The transform could not be applied.".to_string())
            })
            .unwrap_or_else(|_| "The workspace is no longer available.".to_string());
        notify_error(window, cx, message);
    }

    applied
}

/// Show a user-visible validation or engine error.
pub(crate) fn notify_error(window: &mut Window, cx: &mut App, message: impl Into<SharedString>) {
    window.push_notification(Notification::error(message), cx);
}

/// A labeled form field.
pub(crate) fn labeled(label: &'static str, input: impl IntoElement, cx: &App) -> impl IntoElement {
    v_flex()
        .w_full()
        .gap_1()
        .child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(label),
        )
        .child(input)
}

/// Standard Cancel and Apply footer for a dialog.
pub(crate) fn dialog_actions(
    cancel_id: &'static str,
    apply_id: &'static str,
    apply: DialogApply,
) -> impl IntoElement {
    DialogFooter::new()
        .child(
            Button::new(cancel_id)
                .small()
                .ghost()
                .label("Cancel")
                .on_click(|_, window, cx| window.close_dialog(cx)),
        )
        .child(
            Button::new(apply_id)
                .small()
                .primary()
                .label("Apply")
                .on_click(move |_, window, cx| {
                    if apply(window, cx) {
                        window.close_dialog(cx);
                    }
                }),
        )
}

#[cfg(test)]
mod tests {
    use super::parse_keys;

    #[test]
    fn keys_split_on_commas_and_ignore_blanks() {
        assert_eq!(parse_keys("region, category"), vec!["region", "category"]);
        assert_eq!(
            parse_keys(" region ,, category , "),
            vec!["region", "category"]
        );
        assert!(parse_keys(" , , ").is_empty());
        assert_eq!(parse_keys(""), Vec::<String>::new());
    }

    #[test]
    fn keys_keep_the_first_occurrence_only() {
        assert_eq!(
            parse_keys("region, region, amount"),
            vec!["region", "amount"]
        );
    }
}
