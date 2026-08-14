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
    table::{Table, TableEvent, TableState},
    v_flex,
};
use smol::Timer;

use crate::{
    state::{
        HistorySample, PollUpdate, ProcessHistorySample, ProcessIdentity, ProcessSnapshot,
        ProcessViewMode, SystemCollector, SystemStats, format_decimal_bytes, format_rate,
    },
    ui::processes::ProcessTableDelegate,
};

const POLL_INTERVAL: Duration = Duration::from_secs(1);
const CARD_HEIGHT: f32 = 232.0;
const SYSTEM_ROW_HEIGHT: f32 = 112.0;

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
    selected_process: Option<ProcessIdentity>,
    _subscriptions: Vec<Subscription>,
}

impl Dashboard {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Filter processes by name…"));
        let process_table = cx.new(|cx| {
            TableState::new(ProcessTableDelegate::new(), window, cx)
                .col_selectable(false)
                .row_selectable(true)
                .col_movable(false)
        });

        let table_for_search = process_table.clone();
        let input_for_search = search_input.clone();
        let subscriptions = vec![
            cx.subscribe_in(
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
            ),
            cx.subscribe_in(&process_table, window, Self::on_table_event),
        ];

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
            selected_process: None,
            _subscriptions: subscriptions,
        }
    }

    fn on_table_event(
        &mut self,
        table: &Entity<TableState<ProcessTableDelegate>>,
        event: &TableEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let row = match event {
            TableEvent::SelectRow(row) | TableEvent::DoubleClickedRow(row) => *row,
            _ => return,
        };
        self.selected_process = table
            .read(cx)
            .delegate()
            .processes()
            .visible()
            .get(row)
            .map(|process| process.identity);
        cx.notify();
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
            if self.selected_process.is_some_and(|identity| {
                self.process_table
                    .read(cx)
                    .delegate()
                    .processes()
                    .process(identity)
                    .is_none()
            }) {
                self.selected_process = None;
            }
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
        let swap_used = format_decimal_bytes(current.swap_used as f64);
        let swap_total = format_decimal_bytes(current.swap_total as f64);
        let swap_percent = current.swap_percent();

        self.card_shell("Memory", IconName::Frame, cx).child(
            v_flex()
                .flex_1()
                .p_3()
                .justify_center()
                .gap_3()
                .child(
                    v_flex()
                        .gap_1()
                        .child(
                            div()
                                .text_2xl()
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
                    v_flex()
                        .gap_2()
                        .pt_1()
                        .child(
                            h_flex()
                                .justify_between()
                                .child(div().text_sm().font_medium().child("Swap"))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(if current.swap_total == 0 {
                                            "Not configured".to_owned()
                                        } else {
                                            format!(
                                                "{swap_used} of {swap_total} · {swap_percent:.1}%"
                                            )
                                        }),
                                ),
                        )
                        .child(
                            Progress::new()
                                .h_2()
                                .w_full()
                                .bg(accent_light())
                                .value(swap_percent),
                        ),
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

    fn render_disk_overview(&self, cx: &App) -> impl IntoElement {
        let current = self.stats.latest();
        let history: Vec<HistorySample> = self.stats.history().iter().cloned().collect();
        let chart = AreaChart::new(history)
            .x(|sample| sample.sequence.to_string())
            .y(|sample| sample.disk_read_bytes_per_second)
            .stroke(accent())
            .fill(accent().opacity(0.16))
            .natural()
            .y(|sample| sample.disk_write_bytes_per_second)
            .stroke(accent_light())
            .fill(accent_light().opacity(0.07))
            .natural()
            .tick_margin(8);
        let primary = current
            .disks
            .iter()
            .find(|disk| disk.mount_point == "/")
            .or_else(|| current.disks.iter().max_by_key(|disk| disk.total_bytes));

        h_flex()
            .h(px(SYSTEM_ROW_HEIGHT))
            .min_w(px(0.))
            .flex_1()
            .overflow_hidden()
            .rounded_lg()
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().secondary)
            .child(
                v_flex()
                    .h_full()
                    .w(px(190.))
                    .flex_none()
                    .px_3()
                    .justify_center()
                    .gap_2()
                    .border_r_1()
                    .border_color(cx.theme().border)
                    .child(
                        h_flex()
                            .gap_2()
                            .child(Icon::new(IconName::GalleryVerticalEnd).text_color(accent()))
                            .child(div().font_medium().child("Disk I/O"))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(format!("{} mounts", current.disks.len())),
                            ),
                    )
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
                                            .child("READ"),
                                    )
                                    .child(
                                        div()
                                            .font_semibold()
                                            .text_color(accent())
                                            .child(format_rate(current.disk_read_bytes_per_second)),
                                    ),
                            )
                            .child(
                                v_flex()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .child("WRITE"),
                                    )
                                    .child(
                                        div().font_semibold().text_color(accent_light()).child(
                                            format_rate(current.disk_write_bytes_per_second),
                                        ),
                                    ),
                            ),
                    ),
            )
            .child(div().h_full().flex_1().p_2().child(chart))
            .child(
                v_flex()
                    .h_full()
                    .w(px(215.))
                    .flex_none()
                    .px_3()
                    .justify_center()
                    .gap_2()
                    .border_l_1()
                    .border_color(cx.theme().border)
                    .when_some(primary, |panel, disk| {
                        panel
                            .child(
                                h_flex()
                                    .justify_between()
                                    .child(div().font_medium().child(format!(
                                        "{} · {}",
                                        disk.mount_point, disk.file_system
                                    )))
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(format!("{:.1}% used", disk.used_percent())),
                                    ),
                            )
                            .child(
                                Progress::new()
                                    .h_2()
                                    .w_full()
                                    .bg(accent())
                                    .value(disk.used_percent()),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(format!(
                                        "{} used of {} · {}",
                                        format_decimal_bytes(disk.used_bytes() as f64),
                                        format_decimal_bytes(disk.total_bytes as f64),
                                        disk.name
                                    )),
                            )
                    })
                    .when(primary.is_none(), |panel| {
                        panel.child(
                            div()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child("No mounted storage detected"),
                        )
                    }),
            )
    }

    fn render_hardware_overview(&self, cx: &App) -> impl IntoElement {
        let current = self.stats.latest();
        let hottest = current.temperatures.iter().max_by(|left, right| {
            left.celsius
                .partial_cmp(&right.celsius)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let gpu = current.gpus.first();

        v_flex()
            .h(px(SYSTEM_ROW_HEIGHT))
            .w(px(330.))
            .flex_none()
            .overflow_hidden()
            .rounded_lg()
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().secondary)
            .child(
                h_flex()
                    .h_9()
                    .flex_none()
                    .px_3()
                    .gap_2()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(Icon::new(IconName::Asterisk).text_color(accent()))
                    .child(div().font_medium().child("Sensors & GPU")),
            )
            .child(
                h_flex()
                    .flex_1()
                    .px_3()
                    .gap_4()
                    .child(
                        v_flex()
                            .w(px(112.))
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child("HOTTEST SENSOR"),
                            )
                            .when_some(hottest, |column, sensor| {
                                column
                                    .child(
                                        div()
                                            .text_lg()
                                            .font_semibold()
                                            .text_color(accent())
                                            .child(format!("{:.1}°C", sensor.celsius)),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .truncate()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(sensor.label.clone()),
                                    )
                            })
                            .when(hottest.is_none(), |column| {
                                column.child(
                                    div()
                                        .text_sm()
                                        .text_color(cx.theme().muted_foreground)
                                        .child("Unavailable"),
                                )
                            }),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w(px(0.))
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child("GPU"),
                            )
                            .when_some(gpu, |column, gpu| {
                                let utilization = gpu
                                    .utilization_percent
                                    .map(|value| format!("{value:.0}%"))
                                    .unwrap_or_else(|| "Usage n/a".to_owned());
                                let temperature = gpu
                                    .temperature_celsius
                                    .map(|value| format!("{value:.0}°C"))
                                    .unwrap_or_else(|| "Temp n/a".to_owned());
                                let vram = match (gpu.memory_used_bytes, gpu.memory_total_bytes) {
                                    (Some(used), Some(total)) => format!(
                                        "{} / {} VRAM",
                                        format_decimal_bytes(used as f64),
                                        format_decimal_bytes(total as f64)
                                    ),
                                    _ => "VRAM n/a".to_owned(),
                                };
                                column
                                    .child(
                                        div()
                                            .text_sm()
                                            .font_medium()
                                            .truncate()
                                            .child(gpu.name.clone()),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(format!(
                                                "{utilization} · {temperature} · {vram}"
                                            )),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(gpu.source),
                                    )
                            })
                            .when(gpu.is_none(), |column| {
                                column.child(
                                    div()
                                        .text_sm()
                                        .text_color(cx.theme().muted_foreground)
                                        .child("Unavailable on this system"),
                                )
                            }),
                    ),
            )
    }

    fn render_inspector_field(
        &self,
        label: &'static str,
        value: String,
        cx: &App,
    ) -> impl IntoElement {
        v_flex()
            .gap_1()
            .child(
                div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child(label),
            )
            .child(div().text_sm().child(if value.is_empty() {
                "Not available".to_owned()
            } else {
                value
            }))
    }

    fn render_process_inspector(
        &self,
        process: ProcessSnapshot,
        history: Vec<ProcessHistorySample>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let cpu_chart = AreaChart::new(history.clone())
            .x(|sample| sample.sequence.to_string())
            .y(|sample| sample.cpu_percent)
            .stroke(accent())
            .fill(accent().opacity(0.16))
            .natural()
            .tick_margin(8);
        let memory_chart = AreaChart::new(history)
            .x(|sample| sample.sequence.to_string())
            .y(|sample| sample.memory_bytes)
            .stroke(accent_light())
            .fill(accent_light().opacity(0.10))
            .natural()
            .tick_margin(8);

        v_flex()
            .w(px(360.))
            .h_full()
            .flex_none()
            .border_l_1()
            .border_color(cx.theme().border)
            .overflow_hidden()
            .child(
                h_flex()
                    .h_11()
                    .flex_none()
                    .px_3()
                    .justify_between()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        h_flex()
                            .gap_2()
                            .child(Icon::new(IconName::Inspector).text_color(accent()))
                            .child(div().font_semibold().child("Process inspector")),
                    )
                    .child(
                        Button::new("close-process-inspector")
                            .icon(IconName::Close)
                            .ghost()
                            .small()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.selected_process = None;
                                cx.notify();
                            })),
                    ),
            )
            .child(
                v_flex()
                    .flex_1()
                    .overflow_y_scrollbar()
                    .p_3()
                    .gap_4()
                    .child(
                        v_flex()
                            .gap_1()
                            .child(div().text_lg().font_semibold().child(process.name.clone()))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(format!(
                                        "PID {} · {} · {}",
                                        process.identity.pid, process.status, process.user
                                    )),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_3()
                            .child(
                                v_flex()
                                    .flex_1()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .child("CPU / CORE"),
                                    )
                                    .child(
                                        div()
                                            .text_lg()
                                            .font_semibold()
                                            .text_color(accent())
                                            .child(format!("{:.1}%", process.cpu_percent)),
                                    ),
                            )
                            .child(
                                v_flex()
                                    .flex_1()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .child("RESIDENT RAM"),
                                    )
                                    .child(
                                        div()
                                            .text_lg()
                                            .font_semibold()
                                            .text_color(accent_light())
                                            .child(format_decimal_bytes(
                                                process.memory_bytes as f64,
                                            )),
                                    ),
                            ),
                    )
                    .child(
                        v_flex()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child("CPU HISTORY"),
                            )
                            .child(div().h(px(58.)).w_full().child(cpu_chart)),
                    )
                    .child(
                        v_flex()
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child("RAM HISTORY"),
                            )
                            .child(div().h(px(58.)).w_full().child(memory_chart)),
                    )
                    .child(self.render_inspector_field("COMMAND", process.command.clone(), cx))
                    .child(self.render_inspector_field(
                        "EXECUTABLE",
                        process.executable.clone(),
                        cx,
                    ))
                    .child(self.render_inspector_field(
                        "WORKING DIRECTORY",
                        process.current_directory.clone(),
                        cx,
                    ))
                    .child(
                        self.render_inspector_field(
                            "PARENT PID",
                            process
                                .parent_pid
                                .map(|pid| pid.to_string())
                                .unwrap_or_else(|| "None".to_owned()),
                            cx,
                        ),
                    )
                    .child(self.render_inspector_field(
                        "VIRTUAL MEMORY",
                        format_decimal_bytes(process.virtual_memory_bytes as f64),
                        cx,
                    ))
                    .child(self.render_inspector_field(
                        "RUN TIME",
                        format_duration(process.run_time_seconds),
                        cx,
                    ))
                    .child(self.render_inspector_field(
                        "DISK I/O",
                        format!(
                            "Read {} · Write {}",
                            format_rate(process.disk_read_bytes_per_second),
                            format_rate(process.disk_write_bytes_per_second)
                        ),
                        cx,
                    ))
                    .child(self.render_inspector_field(
                        "TOTAL DISK I/O",
                        format!(
                            "Read {} · Write {}",
                            format_decimal_bytes(process.total_disk_read_bytes as f64),
                            format_decimal_bytes(process.total_disk_write_bytes as f64)
                        ),
                        cx,
                    )),
            )
    }

    fn render_processes(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (total, visible, feedback, view_mode, inspector) = {
            let table = self.process_table.read(cx);
            let processes = table.delegate().processes();
            (
                processes.total_count(),
                processes.visible().len(),
                processes.feedback().cloned(),
                processes.view_mode(),
                self.selected_process.and_then(|identity| {
                    processes.process(identity).cloned().map(|process| {
                        let history = processes
                            .history(identity)
                            .map(|history| history.iter().cloned().collect())
                            .unwrap_or_default();
                        (process, history)
                    })
                }),
            )
        };

        let table_for_dismiss = self.process_table.clone();
        let table_for_flat = self.process_table.clone();
        let table_for_tree = self.process_table.clone();
        v_flex()
            .flex_1()
            .min_h(px(180.))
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
                        h_flex()
                            .gap_2()
                            .child(
                                h_flex()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(cx.theme().border)
                                    .child(
                                        Button::new("flat-process-view")
                                            .label("Flat")
                                            .small()
                                            .ghost()
                                            .when(view_mode == ProcessViewMode::Flat, |button| {
                                                button.primary()
                                            })
                                            .on_click(move |_, _, cx| {
                                                table_for_flat.update(cx, |table, cx| {
                                                    table
                                                        .delegate_mut()
                                                        .processes_mut()
                                                        .set_view_mode(ProcessViewMode::Flat);
                                                    table.refresh(cx);
                                                    cx.notify();
                                                });
                                            }),
                                    )
                                    .child(
                                        Button::new("tree-process-view")
                                            .label("Tree")
                                            .small()
                                            .ghost()
                                            .when(view_mode == ProcessViewMode::Tree, |button| {
                                                button.primary()
                                            })
                                            .on_click(move |_, _, cx| {
                                                table_for_tree.update(cx, |table, cx| {
                                                    table
                                                        .delegate_mut()
                                                        .processes_mut()
                                                        .set_view_mode(ProcessViewMode::Tree);
                                                    table.refresh(cx);
                                                    cx.notify();
                                                });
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
                h_flex()
                    .flex_1()
                    .overflow_hidden()
                    .child(
                        div().flex_1().h_full().overflow_hidden().child(
                            Table::new(&self.process_table)
                                .bordered(false)
                                .stripe(true)
                                .small(),
                        ),
                    )
                    .when_some(inspector, |panel, (process, history)| {
                        panel.child(self.render_process_inspector(process, history, cx))
                    }),
            )
    }
}

fn format_duration(seconds: u64) -> String {
    let days = seconds / 86_400;
    let hours = (seconds % 86_400) / 3_600;
    let minutes = (seconds % 3_600) / 60;
    if days > 0 {
        format!("{days}d {hours}h {minutes}m")
    } else if hours > 0 {
        format!("{hours}h {minutes}m")
    } else {
        format!("{minutes}m {}s", seconds % 60)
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
                    .child(
                        h_flex()
                            .w_full()
                            .gap_4()
                            .child(self.render_disk_overview(cx))
                            .child(self.render_hardware_overview(cx)),
                    )
                    .child(self.render_processes(cx)),
            )
    }
}
