use std::time::{Duration, Instant};

use gpui::{
    App, AppContext as _, Context, Div, Entity, Hsla, IntoElement, ParentElement as _, Render,
    Styled as _, Subscription, Window, div, linear_color_stop, linear_gradient,
    prelude::FluentBuilder as _, px, relative, rgb,
};
use gpui_component::{
    ActiveTheme as _, Icon, IconName, Sizable as _, StyledExt as _, TitleBar,
    button::{Button, ButtonVariants as _},
    chart::AreaChart,
    h_flex,
    input::{Input, InputEvent, InputState},
    progress::Progress,
    scroll::ScrollableElement as _,
    table::{Table, TableState},
    v_flex,
};
use smol::Timer;

use crate::{
    state::{
        HistorySample, PollUpdate, SystemCollector, SystemStats, format_decimal_bytes, format_rate,
    },
    ui::processes::ProcessTableDelegate,
};

const POLL_INTERVAL: Duration = Duration::from_secs(1);
const CARD_HEIGHT: f32 = 252.0;

fn accent() -> Hsla {
    rgb(0xc96b35).into()
}

fn accent_light() -> Hsla {
    rgb(0xf0a06a).into()
}

pub struct Dashboard {
    stats: SystemStats,
    process_table: Entity<TableState<ProcessTableDelegate>>,
    search_input: Entity<InputState>,
    _subscriptions: Vec<Subscription>,
}

impl Dashboard {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Filter processes by name…"));
        let process_table = cx.new(|cx| {
            TableState::new(ProcessTableDelegate::new(), window, cx)
                .col_selectable(false)
                .row_selectable(false)
                .col_movable(false)
        });

        let table_for_search = process_table.clone();
        let input_for_search = search_input.clone();
        let subscriptions = vec![cx.subscribe_in(
            &search_input,
            window,
            move |_, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::Change) {
                    let query = input_for_search.read(cx).value().to_string();
                    table_for_search.update(cx, |table, cx| {
                        table.delegate_mut().processes_mut().set_query(query);
                        table.refresh(cx);
                        cx.notify();
                    });
                }
            },
        )];

        cx.spawn(async move |this, cx| {
            let mut collector = cx.background_spawn(async { SystemCollector::new() }).await;

            loop {
                Timer::after(POLL_INTERVAL).await;
                let (next_collector, update) = cx
                    .background_spawn(async move {
                        let update = collector.poll();
                        (collector, update)
                    })
                    .await;
                collector = next_collector;

                if this
                    .update(cx, |dashboard, cx| {
                        dashboard.apply_update(update, cx);
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();

        Self {
            stats: SystemStats::default(),
            process_table,
            search_input,
            _subscriptions: subscriptions,
        }
    }

    fn apply_update(&mut self, update: PollUpdate, cx: &mut Context<Self>) {
        self.stats.apply(update.metrics);
        if let Some(processes) = update.processes {
            self.process_table.update(cx, |table, cx| {
                table
                    .delegate_mut()
                    .processes_mut()
                    .replace(processes, Instant::now());
                table.refresh(cx);
                cx.notify();
            });
        }
        cx.notify();
    }

    fn card_shell(&self, title: &'static str, icon: IconName, cx: &App) -> Div {
        v_flex()
            .h(px(CARD_HEIGHT))
            .min_w(px(260.))
            .flex_1()
            .overflow_hidden()
            .rounded_lg()
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().secondary)
            .child(
                h_flex()
                    .h_10()
                    .flex_none()
                    .px_3()
                    .gap_2()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .text_sm()
                    .font_medium()
                    .child(Icon::new(icon).text_color(accent()))
                    .child(title),
            )
    }

    fn render_cpu_card(&self, cx: &App) -> impl IntoElement {
        let current = self.stats.latest();
        let history: Vec<HistorySample> = self.stats.history().iter().cloned().collect();
        let chart = AreaChart::new(history)
            .x(|sample| sample.sequence.to_string())
            .y(|sample| sample.cpu_percent)
            .stroke(accent())
            .fill(linear_gradient(
                0.,
                linear_color_stop(accent().opacity(0.36), 1.),
                linear_color_stop(accent().opacity(0.02), 0.),
            ))
            .tick_margin(15);

        self.card_shell("CPU", IconName::ChartPie, cx).child(
            v_flex()
                .flex_1()
                .p_3()
                .justify_center()
                .gap_2()
                .child(
                    h_flex()
                        .items_end()
                        .gap_2()
                        .child(
                            div()
                                .text_2xl()
                                .font_semibold()
                                .text_color(accent())
                                .child(format!("{:.1}%", current.cpu_percent)),
                        )
                        .child(
                            div()
                                .pb_1()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(format!("{} logical cores", current.per_core_percent.len())),
                        ),
                )
                .child(div().h(px(72.)).w_full().flex_none().child(chart))
                .child(
                    v_flex()
                        .w_full()
                        .max_h(px(52.))
                        .flex_none()
                        .gap_y_1()
                        .overflow_y_scrollbar()
                        .children(current.per_core_percent.chunks(6).enumerate().map(
                            |(row_index, row)| {
                                h_flex()
                                    .w_full()
                                    .gap_2()
                                    .children(row.iter().enumerate().map(
                                        |(column_index, usage)| {
                                            let core_index = row_index * 6 + column_index;
                                            v_flex()
                                                .flex_1()
                                                .gap_1()
                                                .child(
                                                    div()
                                                        .text_xs()
                                                        .text_color(cx.theme().muted_foreground)
                                                        .child(format!("C{}", core_index + 1)),
                                                )
                                                .child(
                                                    div()
                                                        .h(px(3.))
                                                        .w_full()
                                                        .rounded_full()
                                                        .bg(cx.theme().muted)
                                                        .child(
                                                            div()
                                                                .h_full()
                                                                .w(relative(
                                                                    (*usage / 100.0)
                                                                        .clamp(0.0, 1.0),
                                                                ))
                                                                .rounded_full()
                                                                .bg(accent()),
                                                        ),
                                                )
                                        },
                                    ))
                            },
                        )),
                ),
        )
    }

    fn render_memory_card(&self, cx: &App) -> impl IntoElement {
        let current = self.stats.latest();
        let used = format_decimal_bytes(current.memory_used as f64);
        let total = format_decimal_bytes(current.memory_total as f64);
        let percent = current.memory_percent();

        self.card_shell("Memory", IconName::Frame, cx).child(
            v_flex()
                .flex_1()
                .p_4()
                .justify_center()
                .gap_4()
                .child(
                    v_flex()
                        .gap_1()
                        .child(
                            div()
                                .text_3xl()
                                .font_semibold()
                                .text_color(accent())
                                .child(format!("{percent:.1}%")),
                        )
                        .child(
                            div()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child(format!("{used} used of {total}")),
                        ),
                )
                .child(Progress::new().h_2().w_full().bg(accent()).value(percent))
                .child(
                    div()
                        .rounded_lg()
                        .bg(cx.theme().muted.opacity(0.5))
                        .p_3()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("Physical memory currently in use across the system."),
                ),
        )
    }

    fn render_network_card(&self, cx: &App) -> impl IntoElement {
        let current = self.stats.latest();
        let history: Vec<HistorySample> = self.stats.history().iter().cloned().collect();
        let chart = AreaChart::new(history)
            .x(|sample| sample.sequence.to_string())
            .y(|sample| sample.download_bytes_per_second)
            .stroke(accent())
            .fill(accent().opacity(0.20))
            .natural()
            .y(|sample| sample.upload_bytes_per_second)
            .stroke(accent_light())
            .fill(accent_light().opacity(0.08))
            .natural()
            .tick_margin(15);

        self.card_shell("Network", IconName::Globe, cx).child(
            v_flex()
                .flex_1()
                .p_3()
                .justify_center()
                .gap_2()
                .child(
                    h_flex()
                        .gap_5()
                        .child(
                            v_flex()
                                .gap_1()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child("DOWNLOAD"),
                                )
                                .child(
                                    div()
                                        .font_semibold()
                                        .text_color(accent())
                                        .child(format_rate(current.download_bytes_per_second)),
                                ),
                        )
                        .child(
                            v_flex()
                                .gap_1()
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child("UPLOAD"),
                                )
                                .child(
                                    div()
                                        .font_semibold()
                                        .text_color(accent_light())
                                        .child(format_rate(current.upload_bytes_per_second)),
                                ),
                        ),
                )
                .child(div().h(px(108.)).w_full().flex_none().child(chart))
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child("Non-loopback interfaces · rolling 60s"),
                ),
        )
    }

    fn render_processes(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (total, visible, feedback) = {
            let table = self.process_table.read(cx);
            let processes = table.delegate().processes();
            (
                processes.total_count(),
                processes.visible().len(),
                processes.feedback().cloned(),
            )
        };

        let table_for_dismiss = self.process_table.clone();
        v_flex()
            .flex_1()
            .min_h(px(260.))
            .overflow_hidden()
            .rounded_lg()
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().secondary)
            .child(
                h_flex()
                    .h_12()
                    .px_3()
                    .gap_3()
                    .justify_between()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().font_semibold().child("Processes"))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(if visible == total {
                                        format!("{total} running")
                                    } else {
                                        format!("{visible} of {total}")
                                    }),
                            ),
                    )
                    .child(
                        Input::new(&self.search_input)
                            .w(px(300.))
                            .small()
                            .cleanable(true)
                            .prefix(Icon::new(IconName::Search)),
                    ),
            )
            .when_some(feedback, |panel, feedback| {
                panel.child(
                    h_flex()
                        .px_3()
                        .py_2()
                        .gap_2()
                        .justify_between()
                        .border_b_1()
                        .border_color(cx.theme().border)
                        .bg(if feedback.is_error {
                            cx.theme().danger.opacity(0.12)
                        } else {
                            accent().opacity(0.10)
                        })
                        .child(
                            div()
                                .text_sm()
                                .text_color(if feedback.is_error {
                                    cx.theme().danger
                                } else {
                                    cx.theme().foreground
                                })
                                .child(feedback.message),
                        )
                        .child(
                            Button::new("dismiss-process-feedback")
                                .icon(IconName::Close)
                                .ghost()
                                .small()
                                .on_click(move |_, _, cx| {
                                    table_for_dismiss.update(cx, |table, cx| {
                                        table.delegate_mut().processes_mut().clear_feedback();
                                        cx.notify();
                                    });
                                }),
                        ),
                )
            })
            .child(
                div().flex_1().overflow_hidden().child(
                    Table::new(&self.process_table)
                        .bordered(false)
                        .stripe(true)
                        .small(),
                ),
            )
    }
}

impl Render for Dashboard {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .size_full()
            .overflow_hidden()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(
                TitleBar::new().child(
                    h_flex()
                        .h_full()
                        .gap_2()
                        .child(div().text_lg().font_semibold().child("Rustat"))
                        .child(div().text_xs().text_color(accent()).child("LIVE"))
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child("Rust + stats"),
                        ),
                ),
            )
            .child(
                v_flex()
                    .flex_1()
                    .overflow_hidden()
                    .p_4()
                    .gap_4()
                    .child(
                        h_flex()
                            .gap_4()
                            .items_start()
                            .child(self.render_cpu_card(cx))
                            .child(self.render_memory_card(cx))
                            .child(self.render_network_card(cx)),
                    )
                    .child(self.render_processes(cx)),
            )
    }
}
