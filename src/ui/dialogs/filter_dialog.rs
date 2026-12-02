//! Dialog for adding a [`TransformStep::Filter`].

use std::rc::Rc;

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::select::{Select, SelectState};
use gpui_kit::component::v_flex;
use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::engine::{FilterOp, TransformStep};
use crate::state::WorkspaceState;
use crate::ui::dialogs::{
    DialogApply, apply_step, dialog_actions, labeled, notify_error, select_items,
};

/// Display labels and operators, in selection order.
pub const FILTER_OPS: [(&str, FilterOp); 9] = [
    ("equals", FilterOp::Eq),
    ("not equals", FilterOp::NotEq),
    ("greater than", FilterOp::Gt),
    ("greater than or equal", FilterOp::Gte),
    ("less than", FilterOp::Lt),
    ("less than or equal", FilterOp::Lte),
    ("contains text", FilterOp::Contains),
    ("is null", FilterOp::IsNull),
    ("is not null", FilterOp::IsNotNull),
];

/// Operator for a selected list row.
pub fn filter_op_at(index: usize) -> Option<FilterOp> {
    FILTER_OPS.get(index).map(|(_, op)| *op)
}

/// Labels in selection order.
pub fn filter_op_labels() -> Vec<String> {
    FILTER_OPS
        .iter()
        .map(|(label, _)| (*label).to_string())
        .collect()
}

/// Persistent form state for the filter dialog.
pub struct FilterForm {
    column: Entity<SelectState<Vec<String>>>,
    op: Entity<SelectState<Vec<String>>>,
    value: Entity<InputState>,
    _op_subscription: Subscription,
}

impl FilterForm {
    fn new(
        columns: Vec<String>,
        active: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let selected = active.and_then(|name| columns.iter().position(|column| *column == name));
        let column = select_items(columns, selected, window, cx);
        let op = select_items(filter_op_labels(), Some(0), window, cx);
        let value = cx.new(|cx| InputState::new(window, cx).placeholder("Comparison value"));
        let _op_subscription = cx.observe(&op, |_, _, cx| cx.notify());

        Self {
            column,
            op,
            value,
            _op_subscription,
        }
    }

    fn column(&self, cx: &App) -> Option<String> {
        self.column.read(cx).selected_value().cloned()
    }

    fn op(&self, cx: &App) -> FilterOp {
        self.op
            .read(cx)
            .selected_index(cx)
            .and_then(|index| filter_op_at(index.row))
            .unwrap_or(FilterOp::Eq)
    }

    fn value(&self, cx: &App) -> String {
        self.value.read(cx).value().to_string()
    }
}

impl Render for FilterForm {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let op = self.op(cx);
        let form = v_flex()
            .w_full()
            .gap_3()
            .child(labeled(
                "Column",
                Select::new(&self.column).placeholder("Choose a column"),
                cx,
            ))
            .child(labeled(
                "Operator",
                Select::new(&self.op).placeholder("Choose an operator"),
                cx,
            ));

        if op.needs_value() {
            form.child(labeled("Value", Input::new(&self.value), cx))
        } else {
            form
        }
    }
}

/// Open the filter dialog for the given columns.
pub fn open(
    window: &mut Window,
    cx: &mut App,
    state: WeakEntity<WorkspaceState>,
    columns: Vec<String>,
    active: Option<String>,
) {
    let form = cx.new(|cx| FilterForm::new(columns, active, window, cx));

    let apply: DialogApply = {
        let form = form.clone();
        let state = state.clone();
        Rc::new(move |window, cx| {
            let (column, op, value) = {
                let form = form.read(cx);
                (form.column(cx), form.op(cx), form.value(cx))
            };

            let Some(column) = column else {
                notify_error(window, cx, "Choose a column to filter.");
                return false;
            };
            if op.needs_value() && value.trim().is_empty() {
                notify_error(window, cx, "Enter a value for this operator.");
                return false;
            }

            apply_step(&state, TransformStep::filter(column, op, value), window, cx)
        })
    };

    let content_form = form.clone();
    let builder_apply = apply.clone();
    window.open_dialog(cx, move |dialog, _, _| {
        let form = content_form.clone();
        let footer_apply = builder_apply.clone();
        let ok_apply = builder_apply.clone();

        dialog
            .title("Filter Rows")
            .content(move |content, _, _| content.child(form.clone()))
            .footer(dialog_actions(
                "filter-cancel",
                "filter-apply",
                footer_apply,
            ))
            .on_ok(move |_, window, cx| ok_apply(window, cx))
    });
}

#[cfg(test)]
mod tests {
    use super::{FILTER_OPS, filter_op_at, filter_op_labels};
    use crate::engine::FilterOp;

    #[test]
    fn every_filter_operator_has_a_label() {
        assert_eq!(filter_op_labels().len(), FILTER_OPS.len());
        assert_eq!(filter_op_at(0), Some(FilterOp::Eq));
        assert_eq!(filter_op_at(6), Some(FilterOp::Contains));
        assert_eq!(filter_op_at(7), Some(FilterOp::IsNull));
        assert_eq!(filter_op_at(8), Some(FilterOp::IsNotNull));
        assert_eq!(filter_op_at(99), None);
    }
}
