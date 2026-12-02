//! Dialogs for column-level operations: rename, cast and fill nulls.

use std::cell::Cell;
use std::rc::Rc;

use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{ActiveTheme as _, WindowExt as _, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::engine::{FillStrategy, SimpleDType, TransformStep};
use crate::state::WorkspaceState;
use crate::ui::dialogs::{
    ChoiceGroup, DialogApply, apply_step, choice_group, dialog_actions, labeled, notify_error,
};

/// Display labels and target types, in selection order.
pub const CAST_DTYPES: [(&str, SimpleDType); 5] = [
    ("String", SimpleDType::String),
    ("Int64", SimpleDType::Int64),
    ("Float64", SimpleDType::Float64),
    ("Boolean", SimpleDType::Boolean),
    ("Date", SimpleDType::Date),
];

const CAST_LABELS: [&str; 5] = ["String", "Int64", "Float64", "Boolean", "Date"];

/// Target type for a selected list row.
pub fn cast_dtype_at(index: usize) -> Option<SimpleDType> {
    CAST_DTYPES.get(index).map(|(_, dtype)| *dtype)
}

/// Labels in selection order.
pub fn cast_dtype_labels() -> Vec<String> {
    CAST_DTYPES
        .iter()
        .map(|(label, _)| (*label).to_string())
        .collect()
}

/// List row for a column's current dtype text.
pub fn cast_index_for(dtype: &str) -> usize {
    match dtype {
        "bool" | "Boolean" => 3,
        "date" | "Date" => 4,
        "f32" | "f64" | "Float32" | "Float64" => 2,
        "i8" | "i16" | "i32" | "i64" | "u8" | "u16" | "u32" | "u64" | "Int64" => 1,
        _ => 0,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FillChoice {
    Literal,
    Forward,
    Backward,
    Mean,
    Zero,
}

const FILL_CHOICES: [(&str, FillChoice); 5] = [
    ("Literal value", FillChoice::Literal),
    ("Forward fill", FillChoice::Forward),
    ("Backward fill", FillChoice::Backward),
    ("Mean", FillChoice::Mean),
    ("Zero", FillChoice::Zero),
];

const FILL_LABELS: [&str; 5] = [
    "Literal value",
    "Forward fill",
    "Backward fill",
    "Mean",
    "Zero",
];

fn fill_choice_at(index: usize) -> FillChoice {
    FILL_CHOICES
        .get(index)
        .map(|(_, choice)| *choice)
        .unwrap_or(FillChoice::Literal)
}

#[cfg(test)]
fn fill_choice_labels() -> Vec<String> {
    FILL_CHOICES
        .iter()
        .map(|(label, _)| (*label).to_string())
        .collect()
}

/// Persistent form state for the fill-nulls dialog.
pub struct FillForm {
    strategy: Entity<ChoiceGroup>,
    selected: Rc<Cell<usize>>,
    literal: Entity<InputState>,
    _strategy_subscription: Subscription,
}

impl FillForm {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (strategy, selected) = choice_group(&FILL_LABELS, 0, cx);
        let literal = cx.new(|cx| InputState::new(window, cx).placeholder("Replacement value"));
        let _strategy_subscription = cx.observe(&strategy, |_, _, cx| cx.notify());

        Self {
            strategy,
            selected,
            literal,
            _strategy_subscription,
        }
    }

    fn choice(&self) -> FillChoice {
        fill_choice_at(self.selected.get())
    }

    fn literal(&self, cx: &App) -> String {
        self.literal.read(cx).value().to_string()
    }
}

impl Render for FillForm {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let form = v_flex()
            .w_full()
            .gap_3()
            .child(labeled("Strategy", self.strategy.clone(), cx));

        if self.choice() == FillChoice::Literal {
            form.child(labeled("Literal value", Input::new(&self.literal), cx))
        } else {
            form
        }
    }
}

/// Open the rename dialog for one column.
pub fn open_rename(
    window: &mut Window,
    cx: &mut App,
    state: WeakEntity<WorkspaceState>,
    column: String,
) {
    let name = cx.new(|cx| InputState::new(window, cx).placeholder("New column name"));

    let apply: DialogApply = {
        let name = name.clone();
        let column = column.clone();
        let state = state.clone();
        Rc::new(move |window, cx| {
            let new_name = name.read(cx).value().trim().to_string();
            if new_name.is_empty() {
                notify_error(window, cx, "Enter a new column name.");
                return false;
            }
            if new_name == column {
                notify_error(
                    window,
                    cx,
                    "The new name must differ from the current name.",
                );
                return false;
            }

            let step = TransformStep::rename_column(column.clone(), new_name);
            apply_step(&state, step, window, cx)
        })
    };

    let content_name = name.clone();
    let content_column = column.clone();
    let builder_apply = apply.clone();
    window.open_dialog(cx, move |dialog, _, _| {
        let name = content_name.clone();
        let column = content_column.clone();
        let footer_apply = builder_apply.clone();
        let ok_apply = builder_apply.clone();

        dialog
            .title("Rename Column")
            .content(move |content, _, cx| {
                content.child(
                    v_flex()
                        .w_full()
                        .gap_3()
                        .child(
                            div()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child(column.clone()),
                        )
                        .child(labeled("New name", Input::new(&name), cx)),
                )
            })
            .footer(dialog_actions(
                "rename-cancel",
                "rename-apply",
                footer_apply,
            ))
            .on_ok(move |_, window, cx| ok_apply(window, cx))
    });
}

/// Open the cast dialog for one column.
pub fn open_cast(
    window: &mut Window,
    cx: &mut App,
    state: WeakEntity<WorkspaceState>,
    column: String,
    dtype: String,
) {
    let (choices, selected) = choice_group(&CAST_LABELS, cast_index_for(&dtype), cx);

    let apply: DialogApply = {
        let selected = selected.clone();
        let column = column.clone();
        let state = state.clone();
        Rc::new(move |window, cx| {
            let Some(target) = cast_dtype_at(selected.get()) else {
                notify_error(window, cx, "Choose a target type.");
                return false;
            };

            let step = TransformStep::cast_column(column.clone(), target);
            apply_step(&state, step, window, cx)
        })
    };

    let content_choices = choices.clone();
    let content_column = column.clone();
    let content_dtype = dtype.clone();
    let builder_apply = apply.clone();
    window.open_dialog(cx, move |dialog, _, _| {
        let choices = content_choices.clone();
        let column = content_column.clone();
        let dtype = content_dtype.clone();
        let footer_apply = builder_apply.clone();
        let ok_apply = builder_apply.clone();

        dialog
            .title("Cast Column")
            .content(move |content, _, cx| {
                content.child(
                    v_flex()
                        .w_full()
                        .gap_3()
                        .child(
                            div()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child(format!("{column} · {dtype}")),
                        )
                        .child(labeled("Target type", choices.clone(), cx)),
                )
            })
            .footer(dialog_actions("cast-cancel", "cast-apply", footer_apply))
            .on_ok(move |_, window, cx| ok_apply(window, cx))
    });
}

/// Open the fill-nulls dialog for one column.
pub fn open_fill(
    window: &mut Window,
    cx: &mut App,
    state: WeakEntity<WorkspaceState>,
    column: String,
) {
    let form = cx.new(|cx| FillForm::new(window, cx));

    let apply: DialogApply = {
        let form = form.clone();
        let column = column.clone();
        let state = state.clone();
        Rc::new(move |window, cx| {
            let (choice, literal) = {
                let form = form.read(cx);
                (form.choice(), form.literal(cx))
            };

            let strategy = match choice {
                FillChoice::Literal => FillStrategy::Literal(literal),
                FillChoice::Forward => FillStrategy::Forward,
                FillChoice::Backward => FillStrategy::Backward,
                FillChoice::Mean => FillStrategy::Mean,
                FillChoice::Zero => FillStrategy::Zero,
            };

            let step = TransformStep::fill_null(column.clone(), strategy);
            apply_step(&state, step, window, cx)
        })
    };

    let content_form = form.clone();
    let content_column = column.clone();
    let builder_apply = apply.clone();
    window.open_dialog(cx, move |dialog, _, _| {
        let form = content_form.clone();
        let column = content_column.clone();
        let footer_apply = builder_apply.clone();
        let ok_apply = builder_apply.clone();

        dialog
            .title("Fill Nulls")
            .content(move |content, _, cx| {
                content.child(
                    v_flex()
                        .w_full()
                        .gap_3()
                        .child(
                            div()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child(column.clone()),
                        )
                        .child(form.clone()),
                )
            })
            .footer(dialog_actions("fill-cancel", "fill-apply", footer_apply))
            .on_ok(move |_, window, cx| ok_apply(window, cx))
    });
}

#[cfg(test)]
mod tests {
    use super::{
        CAST_DTYPES, FILL_CHOICES, FILL_LABELS, cast_dtype_at, cast_dtype_labels, cast_index_for,
        fill_choice_labels,
    };
    use crate::engine::SimpleDType;

    #[test]
    fn every_simple_dtype_is_offered() {
        assert_eq!(cast_dtype_labels().len(), CAST_DTYPES.len());
        assert_eq!(cast_dtype_at(0), Some(SimpleDType::String));
        assert_eq!(cast_dtype_at(1), Some(SimpleDType::Int64));
        assert_eq!(cast_dtype_at(2), Some(SimpleDType::Float64));
        assert_eq!(cast_dtype_at(3), Some(SimpleDType::Boolean));
        assert_eq!(cast_dtype_at(4), Some(SimpleDType::Date));
        assert_eq!(cast_dtype_at(5), None);
    }

    #[test]
    fn current_dtype_selects_the_matching_target() {
        assert_eq!(cast_index_for("str"), 0);
        assert_eq!(cast_index_for("i64"), 1);
        assert_eq!(cast_index_for("u32"), 1);
        assert_eq!(cast_index_for("f64"), 2);
        assert_eq!(cast_index_for("bool"), 3);
        assert_eq!(cast_index_for("date"), 4);
        assert_eq!(cast_index_for("list[str]"), 0);
    }

    #[test]
    fn fill_choices_match_their_labels() {
        assert_eq!(FILL_CHOICES.len(), FILL_LABELS.len());
        assert_eq!(fill_choice_labels(), FILL_LABELS.to_vec());
    }
}
