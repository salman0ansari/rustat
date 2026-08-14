use std::{sync::mpsc, time::Duration};

use gpui::{
    Context, Hsla, IntoElement, ParentElement as _, Render, Styled as _, Window, div,
    prelude::FluentBuilder as _, px, rgb,
};
use gpui_component::{
    ActiveTheme as _, IconName, Sizable as _, StyledExt as _, TitleBar,
    button::{Button, ButtonVariants as _},
    h_flex,
    progress::Progress,
    v_flex,
};
use smol::Timer;

use crate::desktop::{HudMetrics, TrayCommand};

fn accent() -> Hsla {
    rgb(0xc96b35).into()
}

fn compact_rate(bytes_per_second: f64) -> String {
    if !bytes_per_second.is_finite() || bytes_per_second <= 0.0 {
        "0B".to_owned()
    } else if bytes_per_second < 1_000.0 {
        format!("{bytes_per_second:.0}B")
    } else if bytes_per_second < 1_000_000.0 {
        format!("{:.1}k", bytes_per_second / 1_000.0)
    } else if bytes_per_second < 1_000_000_000.0 {
        format!("{:.1}M", bytes_per_second / 1_000_000.0)
    } else {
        format!("{:.1}G", bytes_per_second / 1_000_000_000.0)
    }
}

pub struct CompactHud {
    metrics: HudMetrics,
    tray_sender: mpsc::Sender<TrayCommand>,
}

impl CompactHud {
    pub fn new(
        metrics: HudMetrics,
        tray_sender: mpsc::Sender<TrayCommand>,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.spawn(async move |this, cx| {
            loop {
                Timer::after(Duration::from_millis(500)).await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        })
        .detach();
        Self {
            metrics,
            tray_sender,
        }
    }

    fn metric(
        &self,
        label: &'static str,
        value: String,
        percent: Option<f32>,
        compact_value: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        v_flex()
            .flex_1()
            .min_w(px(0.))
            .gap_1()
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(label),
            )
            .child(
                div()
                    .when(compact_value, |value| value.text_sm())
                    .when(!compact_value, |value| value.text_lg())
                    .font_semibold()
                    .text_color(accent())
                    .truncate()
                    .child(value),
            )
            .when_some(percent, |metric, percent| {
                metric.child(
                    Progress::new()
                        .h_1()
                        .w_full()
                        .bg(accent())
                        .value(percent.clamp(0.0, 100.0)),
                )
            })
    }
}

impl Render for CompactHud {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let metrics = self.metrics.snapshot();
        let sender = self.tray_sender.clone();
        v_flex()
            .size_full()
            .overflow_hidden()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(
                TitleBar::new().child(
                    h_flex()
                        .size_full()
                        .pl_3()
                        .pr_1()
                        .justify_between()
                        .child(
                            h_flex()
                                .gap_2()
                                .child(div().font_semibold().child("Rustat"))
                                .child(div().text_xs().text_color(accent()).child("HUD")),
                        )
                        .child(
                            h_flex()
                                .gap_1()
                                .child(
                                    Button::new("open-dashboard-from-hud")
                                        .icon(IconName::ExternalLink)
                                        .xsmall()
                                        .ghost()
                                        .tooltip("Open the full dashboard")
                                        .on_click(move |_, _, _| {
                                            let _ = sender.send(TrayCommand::ShowDashboard);
                                        }),
                                )
                                .child(
                                    Button::new("close-hud")
                                        .icon(IconName::Close)
                                        .xsmall()
                                        .ghost()
                                        .tooltip("Close compact HUD")
                                        .on_click(|_, window, _| window.remove_window()),
                                ),
                        ),
                ),
            )
            .child(
                h_flex()
                    .flex_1()
                    .px_3()
                    .py_2()
                    .gap_4()
                    .child(self.metric(
                        "CPU",
                        format!("{:.0}%", metrics.cpu_percent),
                        Some(metrics.cpu_percent),
                        false,
                        cx,
                    ))
                    .child(self.metric(
                        "MEMORY",
                        format!("{:.0}%", metrics.memory_percent),
                        Some(metrics.memory_percent),
                        false,
                        cx,
                    ))
                    .child(self.metric(
                        "NETWORK",
                        format!(
                            "↓{}  ↑{}",
                            compact_rate(metrics.download_bytes_per_second),
                            compact_rate(metrics.upload_bytes_per_second)
                        ),
                        None,
                        true,
                        cx,
                    )),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::compact_rate;

    #[test]
    fn compact_rates_fit_the_hud() {
        assert_eq!(compact_rate(0.0), "0B");
        assert_eq!(compact_rate(999.0), "999B");
        assert_eq!(compact_rate(1_500.0), "1.5k");
        assert_eq!(compact_rate(2_500_000.0), "2.5M");
    }
}
