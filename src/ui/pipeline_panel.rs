//! Left pane: the applied transform pipeline.

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::state::{StepSummary, WorkspaceSnapshot};
use crate::ui::workspace::AppWorkspace;

/// Render the pipeline pane.
pub fn render(snapshot: &WorkspaceSnapshot, cx: &mut Context<AppWorkspace>) -> impl IntoElement {
    v_flex()
        .id("pipeline-panel")
        .size_full()
        .min_w_0()
        .min_h_0()
        .bg(cx.theme().sidebar)
        .text_color(cx.theme().sidebar_foreground)
        .border_r_1()
        .border_color(cx.theme().sidebar_border)
        .child(header(snapshot, cx))
        .child(step_list(snapshot, cx))
}

fn header(snapshot: &WorkspaceSnapshot, cx: &App) -> impl IntoElement {
    let count = snapshot.applied_step_count();
    h_flex()
        .id("pipeline-header")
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
                .child("Pipeline"),
        )
        .child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(format!("{count} step{}", if count == 1 { "" } else { "s" })),
        )
}

fn step_list(snapshot: &WorkspaceSnapshot, cx: &mut Context<AppWorkspace>) -> impl IntoElement {
    let list = v_flex()
        .id("pipeline-steps")
        .flex_1()
        .w_full()
        .min_h_0()
        .overflow_y_scroll()
        .p_2()
        .gap_1();

    if snapshot.steps.is_empty() {
        list.child(empty_state(cx))
    } else {
        let total = snapshot.steps.len();
        let mut rows = Vec::new();
        for (index, step) in snapshot.steps.iter().enumerate() {
            rows.push(step_row(index, total, step, cx).into_any_element());
        }
        list.children(rows)
    }
}

fn empty_state(cx: &App) -> impl IntoElement {
    v_flex()
        .id("pipeline-empty")
        .p_2()
        .gap_1()
        .child(div().text_sm().child("No transforms applied."))
        .child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child("Applied steps appear here in order."),
        )
}

fn step_row(
    index: usize,
    total: usize,
    step: &StepSummary,
    cx: &mut Context<AppWorkspace>,
) -> impl IntoElement {
    let can_move_up = index > 0;
    let can_move_down = index + 1 < total;

    h_flex()
        .id(("pipeline-step", index))
        .w_full()
        .gap_1()
        .items_center()
        .px_2()
        .py_1p5()
        .rounded_md()
        .bg(cx.theme().sidebar_accent.alpha(0.35))
        .when(!step.enabled, |row| row.opacity(0.55))
        .child(
            div()
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .w(px(18.))
                .h(px(18.))
                .rounded_full()
                .bg(cx.theme().muted)
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(format!("{}", index + 1)),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_sm()
                .child(step.summary.clone()),
        )
        .child(
            Button::new(("pipeline-toggle", index))
                .xsmall()
                .ghost()
                .label(if step.enabled { "On" } else { "Off" })
                .tooltip(if step.enabled {
                    "Disable this step"
                } else {
                    "Enable this step"
                })
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.toggle_step(index, window, cx)
                })),
        )
        .child(
            Button::new(("pipeline-up", index))
                .xsmall()
                .ghost()
                .label("↑")
                .tooltip("Move this step up")
                .disabled(!can_move_up)
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.move_step(index, index - 1, window, cx)
                })),
        )
        .child(
            Button::new(("pipeline-down", index))
                .xsmall()
                .ghost()
                .label("↓")
                .tooltip("Move this step down")
                .disabled(!can_move_down)
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.move_step(index, index + 1, window, cx)
                })),
        )
        .child(
            Button::new(("pipeline-delete", index))
                .xsmall()
                .ghost()
                .label("✕")
                .tooltip("Delete this step")
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.delete_step(index, window, cx)
                })),
        )
}
