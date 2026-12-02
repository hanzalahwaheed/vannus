//! Right pane: schema, selection and the selected column profile.

use gpui_kit::component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::engine::{ColumnInfo, ColumnProfile};
use crate::state::{WorkspaceSnapshot, format_count};
use crate::ui::workspace::AppWorkspace;

/// Render the inspector pane.
pub fn render(snapshot: &WorkspaceSnapshot, cx: &mut Context<AppWorkspace>) -> impl IntoElement {
    v_flex()
        .id("inspector-panel")
        .size_full()
        .min_w_0()
        .min_h_0()
        .bg(cx.theme().sidebar)
        .text_color(cx.theme().sidebar_foreground)
        .border_l_1()
        .border_color(cx.theme().sidebar_border)
        .child(header(snapshot, cx))
        .child(column_list(snapshot, cx))
        .child(profile_section(snapshot, cx))
}

fn header(snapshot: &WorkspaceSnapshot, cx: &App) -> impl IntoElement {
    let count = snapshot.column_count();
    h_flex()
        .id("inspector-header")
        .h(px(40.))
        .px_3()
        .gap_2()
        .items_center()
        .justify_between()
        .border_b_1()
        .border_color(cx.theme().sidebar_border)
        .child(
            div()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .child("Inspector"),
        )
        .child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(format!(
                    "{count} column{}",
                    if count == 1 { "" } else { "s" }
                )),
        )
}

fn column_list(snapshot: &WorkspaceSnapshot, cx: &mut Context<AppWorkspace>) -> impl IntoElement {
    let list = v_flex()
        .id("inspector-columns")
        .flex_1()
        .w_full()
        .min_h_0()
        .overflow_y_scroll()
        .p_2()
        .gap_1();

    if snapshot.schema.is_empty() {
        list.child(
            div()
                .p_2()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child("No columns loaded."),
        )
    } else {
        let mut rows: Vec<AnyElement> = Vec::with_capacity(snapshot.schema.len());
        for (index, column) in snapshot.schema.iter().enumerate() {
            rows.push(column_row(index, column, snapshot, cx).into_any_element());
        }
        list.children(rows)
    }
}

fn column_row(
    index: usize,
    column: &ColumnInfo,
    snapshot: &WorkspaceSnapshot,
    cx: &mut Context<AppWorkspace>,
) -> impl IntoElement {
    let selected = snapshot.selected_column.as_deref() == Some(column.name.as_str());
    let selected_bg = cx.theme().sidebar_accent.alpha(0.6);
    let hover_bg = cx.theme().sidebar_accent.alpha(0.3);
    let name = column.name.clone();

    h_flex()
        .id(("inspector-column", index))
        .w_full()
        .gap_2()
        .items_center()
        .px_2()
        .py_1p5()
        .rounded_md()
        .cursor_pointer()
        .when(selected, |row| row.bg(selected_bg))
        .hover(move |row| row.bg(hover_bg))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_sm()
                .child(column.name.clone()),
        )
        .child(dtype_badge(&column.dtype, cx))
        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
            this.inspect_column(name.clone(), cx);
        }))
}

fn dtype_badge(dtype: &str, cx: &App) -> impl IntoElement {
    div()
        .flex_none()
        .px_1p5()
        .py_0p5()
        .rounded_sm()
        .bg(cx.theme().muted)
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .font_family(cx.theme().mono_font_family.clone())
        .child(dtype.to_string())
}

fn profile_section(snapshot: &WorkspaceSnapshot, cx: &App) -> impl IntoElement {
    let section = v_flex()
        .id("inspector-profile")
        .w_full()
        .flex_none()
        .gap_2()
        .p_3()
        .border_t_1()
        .border_color(cx.theme().sidebar_border)
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(cx.theme().muted_foreground)
                .child("Profile"),
        );

    let Some(column) = &snapshot.selected_column else {
        return section.child(hint("Select a column to inspect it.", cx));
    };

    let section = section.child(
        h_flex()
            .w_full()
            .min_w_0()
            .gap_2()
            .items_center()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .child(column.clone()),
            )
            .when_some(snapshot.selected_column_info(), |row, info| {
                row.child(dtype_badge(&info.dtype, cx))
            }),
    );

    if let Some(error) = &snapshot.profile_error {
        section.child(error_text(error.clone(), cx))
    } else if snapshot.profile_loading {
        section.child(hint("Profiling column…", cx))
    } else if let Some(profile) = &snapshot.profile {
        if profile.rows == 0 {
            section.child(hint("No rows in the active result.", cx))
        } else {
            section.child(profile_stats(profile, cx))
        }
    } else {
        section.child(hint("No profile available for this column.", cx))
    }
}

fn profile_stats(profile: &ColumnProfile, cx: &App) -> impl IntoElement {
    let mut rows = vec![
        stat_row(0, "Rows", format_count(profile.rows), cx).into_any_element(),
        stat_row(1, "Nulls", null_label(profile), cx).into_any_element(),
        stat_row(2, "Distinct", format_count(profile.distinct), cx).into_any_element(),
        stat_row(
            3,
            "Min",
            profile.min.clone().unwrap_or_else(|| "—".to_string()),
            cx,
        )
        .into_any_element(),
        stat_row(
            4,
            "Max",
            profile.max.clone().unwrap_or_else(|| "—".to_string()),
            cx,
        )
        .into_any_element(),
    ];

    if let Some(mean) = profile.mean {
        rows.push(stat_row(5, "Mean", format_float(mean), cx).into_any_element());
    }

    v_flex()
        .id("inspector-profile-stats")
        .w_full()
        .gap_1()
        .children(rows)
}

fn stat_row(index: usize, label: &'static str, value: String, cx: &App) -> impl IntoElement {
    h_flex()
        .id(("profile-stat", index))
        .w_full()
        .min_w_0()
        .gap_3()
        .items_center()
        .justify_between()
        .text_xs()
        .child(
            div()
                .flex_none()
                .text_color(cx.theme().muted_foreground)
                .child(label),
        )
        .child(
            div()
                .min_w_0()
                .truncate()
                .font_family(cx.theme().mono_font_family.clone())
                .child(value),
        )
}

fn hint(message: &'static str, cx: &App) -> impl IntoElement {
    div()
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .child(message)
}

fn error_text(message: String, cx: &App) -> impl IntoElement {
    div().text_xs().text_color(cx.theme().danger).child(message)
}

/// Null count with its share of the profiled rows.
fn null_label(profile: &ColumnProfile) -> String {
    format!(
        "{} ({}%)",
        format_count(profile.null_count),
        format_float(profile.null_percentage)
    )
}

/// Format a float with up to two decimals and no trailing zeros.
fn format_float(value: f64) -> String {
    let text = format!("{value:.2}");
    text.trim_end_matches('0').trim_end_matches('.').to_string()
}

#[cfg(test)]
mod tests {
    // A glob import of the parent would also import GPUI's `test` macro and
    // shadow the built-in attribute.
    use super::{ColumnProfile, format_float, null_label};

    fn profile(null_count: usize, null_percentage: f64, rows: usize) -> ColumnProfile {
        ColumnProfile {
            column: "score".to_string(),
            dtype: "i64".to_string(),
            rows,
            null_count,
            null_percentage,
            distinct: rows,
            min: Some("10".to_string()),
            max: Some("40".to_string()),
            mean: Some(25.0),
        }
    }

    #[test]
    fn null_label_includes_count_and_percentage() {
        assert_eq!(null_label(&profile(1, 20.0, 5)), "1 (20%)");
        assert_eq!(null_label(&profile(0, 0.0, 5)), "0 (0%)");
        assert_eq!(null_label(&profile(1_000, 33.333, 3_000)), "1,000 (33.33%)");
    }

    #[test]
    fn floats_trim_trailing_zeros() {
        assert_eq!(format_float(25.0), "25");
        assert_eq!(format_float(20.0), "20");
        assert_eq!(format_float(12.5), "12.5");
        assert_eq!(format_float(12.346), "12.35");
        assert_eq!(format_float(0.0), "0");
    }
}
