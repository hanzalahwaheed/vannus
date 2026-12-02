//! Dialog for adding a [`TransformStep::GroupBy`].

use std::rc::Rc;

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::select::Select;
use gpui_kit::component::{ActiveTheme as _, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::engine::{AggFunc, TransformStep};
use crate::state::WorkspaceState;
use crate::ui::dialogs::{
    DialogApply, apply_step, dialog_actions, labeled, notify_error, parse_keys, select_items,
};

/// Display labels and aggregates, in selection order.
pub const AGG_FUNCS: [(&str, AggFunc); 5] = [
    ("Count", AggFunc::Count),
    ("Sum", AggFunc::Sum),
    ("Mean", AggFunc::Mean),
    ("Minimum", AggFunc::Min),
    ("Maximum", AggFunc::Max),
];

/// Aggregate for a selected list row.
pub fn agg_func_at(index: usize) -> Option<AggFunc> {
    AGG_FUNCS.get(index).map(|(_, func)| *func)
}

/// Labels in selection order.
pub fn agg_func_labels() -> Vec<String> {
    AGG_FUNCS
        .iter()
        .map(|(label, _)| (*label).to_string())
        .collect()
}

/// Open the group-by dialog for the given columns.
pub fn open(
    window: &mut Window,
    cx: &mut App,
    state: WeakEntity<WorkspaceState>,
    columns: Vec<String>,
    active: Option<String>,
) {
    let keys = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder("Comma-separated key columns, for example region, month")
    });
    let selected = active
        .and_then(|name| columns.iter().position(|column| *column == name))
        .or(if columns.is_empty() { None } else { Some(0) });
    let column = select_items(columns, selected, window, cx);
    let agg = select_items(agg_func_labels(), Some(0), window, cx);

    let apply: DialogApply = {
        let keys = keys.clone();
        let column = column.clone();
        let agg = agg.clone();
        let state = state.clone();
        Rc::new(move |window, cx| {
            let keys = parse_keys(&keys.read(cx).value());
            if keys.is_empty() {
                notify_error(window, cx, "Enter at least one key column.");
                return false;
            }

            let Some(column) = column.read(cx).selected_value().cloned() else {
                notify_error(window, cx, "Choose a column to aggregate.");
                return false;
            };
            let func = agg
                .read(cx)
                .selected_index(cx)
                .and_then(|index| agg_func_at(index.row))
                .unwrap_or(AggFunc::Count);

            let step = TransformStep::group_by(keys, vec![(column, func)]);
            apply_step(&state, step, window, cx)
        })
    };

    let content_keys = keys.clone();
    let content_column = column.clone();
    let content_agg = agg.clone();
    let builder_apply = apply.clone();
    window.open_dialog(cx, move |dialog, _, _| {
        let keys = content_keys.clone();
        let column = content_column.clone();
        let agg = content_agg.clone();
        let footer_apply = builder_apply.clone();
        let ok_apply = builder_apply.clone();

        dialog
            .title("Group By")
            .content(move |content, _, cx| {
                content.child(
                    v_flex()
                        .w_full()
                        .gap_3()
                        .child(labeled("Group by columns", Input::new(&keys), cx))
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child("Separate multiple columns with commas."),
                        )
                        .child(labeled(
                            "Aggregate column",
                            Select::new(&column).placeholder("Choose a column"),
                            cx,
                        ))
                        .child(labeled(
                            "Aggregation",
                            Select::new(&agg).placeholder("Choose an aggregation"),
                            cx,
                        )),
                )
            })
            .footer(dialog_actions("group-cancel", "group-apply", footer_apply))
            .on_ok(move |_, window, cx| ok_apply(window, cx))
    });
}

#[cfg(test)]
mod tests {
    use super::{AGG_FUNCS, agg_func_at, agg_func_labels};
    use crate::engine::AggFunc;

    #[test]
    fn every_aggregate_has_a_label() {
        assert_eq!(agg_func_labels().len(), AGG_FUNCS.len());
        assert_eq!(agg_func_at(0), Some(AggFunc::Count));
        assert_eq!(agg_func_at(1), Some(AggFunc::Sum));
        assert_eq!(agg_func_at(4), Some(AggFunc::Max));
        assert_eq!(agg_func_at(9), None);
    }
}
