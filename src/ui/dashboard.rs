use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::mpsc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use gpui::{
    AnyWindowHandle, App, AppContext as _, Bounds, ClipboardItem, Context, Div, Entity,
    FocusHandle, Focusable as _, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, Styled as _, Subscription, Window, WindowBounds, WindowDecorations, WindowHandle,
    WindowKind, WindowOptions, div, linear_color_stop, linear_gradient, point,
    prelude::FluentBuilder as _, px, relative, rgb, size,
};
use gpui_component::{
    ActiveTheme as _, Icon, IconName, Root, Sizable as _, StyledExt as _, TitleBar, WindowExt as _,
    button::{Button, ButtonVariants as _},
    chart::AreaChart,
    checkbox::Checkbox,
    h_flex,
    input::{Input, InputEvent, InputState},
    progress::Progress,
    scroll::ScrollableElement as _,
    table::{Table, TableEvent, TableState},
    v_flex,
};
use smol::Timer;

use crate::{
    ConfigureProcessTable, FocusSearch, OpenAlerts, ToggleHistory, ToggleHud, ToggleRecording,
    desktop::{HudMetrics, TrayCommand},
    radar::{BottleneckReport, BottleneckSeverity, evaluate_bottleneck},
    recording::{
        AlertEvaluator, AlertEvent, AlertEventKind, AlertMetric, AlertSeverity, AlertThresholds,
        MetricThreshold, RecordedSample, RecorderState, SessionRecorder,
    },
    settings::SettingsStore,
    state::{
        HistorySample, MetricSnapshot, PollUpdate, ProcessHistorySample, ProcessIdentity,
        ProcessSnapshot, ProcessViewMode, SystemCollector, SystemStats, format_decimal_bytes,
        format_rate,
    },
    ui::{
        connections::ConnectionTableDelegate,
        hud::CompactHud,
        processes::{ProcessColumn, ProcessTableDelegate, ProcessTableLayout},
    },
};

const POLL_INTERVAL: Duration = Duration::from_secs(1);
const ALERT_EVENT_CAPACITY: usize = 100;
const RECORDING_CAPACITY: usize = 86_400;
const CARD_HEIGHT: f32 = 232.0;
const SYSTEM_ROW_HEIGHT: f32 = 138.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum MainView {
    #[default]
    Processes,
    Connections,
}

#[derive(Clone, Copy, Debug, Default)]
struct FrameReport {
    fps: f64,
    average_ms: f64,
    p95_ms: f64,
}

#[derive(Debug, Default)]
struct FrameDiagnostics {
    last_frame: Option<Instant>,
    frame_times_ms: VecDeque<f64>,
}

impl FrameDiagnostics {
    fn record(&mut self, now: Instant) -> FrameReport {
        if let Some(previous) = self.last_frame {
            let elapsed = now.saturating_duration_since(previous).as_secs_f64() * 1_000.0;
            if elapsed.is_finite() && elapsed > 0.0 && elapsed < 250.0 {
                if self.frame_times_ms.len() == 120 {
                    self.frame_times_ms.pop_front();
                }
                self.frame_times_ms.push_back(elapsed);
            }
        }
        self.last_frame = Some(now);
        self.report()
    }

    fn reset(&mut self) {
        self.last_frame = None;
        self.frame_times_ms.clear();
    }

    fn report(&self) -> FrameReport {
        if self.frame_times_ms.is_empty() {
            return FrameReport::default();
        }
        let average_ms = self.frame_times_ms.iter().sum::<f64>() / self.frame_times_ms.len() as f64;
        let mut sorted = self.frame_times_ms.iter().copied().collect::<Vec<_>>();
        sorted.sort_by(f64::total_cmp);
        let p95_index = ((sorted.len() - 1) as f64 * 0.95).round() as usize;
        FrameReport {
            fps: 1_000.0 / average_ms,
            average_ms,
            p95_ms: sorted[p95_index],
        }
    }
}

fn accent() -> Hsla {
    rgb(0xc96b35).into()
}

fn accent_light() -> Hsla {
    rgb(0xf0a06a).into()
}

fn accent_dark() -> Hsla {
    rgb(0x94451f).into()
}

pub struct Dashboard {
    focus_handle: FocusHandle,
    stats: SystemStats,
    process_table: Entity<TableState<ProcessTableDelegate>>,
    connection_table: Entity<TableState<ConnectionTableDelegate>>,
    main_view: MainView,
    main_window: AnyWindowHandle,
    hud_window: Option<WindowHandle<Root>>,
    hud_metrics: HudMetrics,
    tray_sender: mpsc::Sender<TrayCommand>,
    tray_receiver: mpsc::Receiver<TrayCommand>,
    search_input: Entity<InputState>,
    selected_process: Option<ProcessIdentity>,
    copied_process: Option<ProcessIdentity>,
    history_paused: bool,
    show_render_diagnostics: bool,
    frame_diagnostics: FrameDiagnostics,
    alerts_enabled: bool,
    alert_thresholds: AlertThresholds,
    alert_evaluator: AlertEvaluator,
    alert_events: VecDeque<AlertEvent>,
    unread_alerts: usize,
    recorder: SessionRecorder,
    recording_feedback: Option<String>,
    settings: SettingsStore,
    _subscriptions: Vec<Subscription>,
}

impl Dashboard {
    pub fn new(
        window: &mut Window,
        hud_metrics: HudMetrics,
        tray_sender: mpsc::Sender<TrayCommand>,
        tray_receiver: mpsc::Receiver<TrayCommand>,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window);
        let main_window = window.window_handle();
        let settings = SettingsStore::load_default();
        let saved_columns = settings
            .get_list("process.columns")
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let saved_favorites = settings
            .get_list("process.favorites")
            .into_iter()
            .filter_map(ProcessIdentity::from_storage_key)
            .collect::<Vec<_>>();
        let show_render_diagnostics = settings.get_bool("developer.render_diagnostics");
        let search_input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Search · cpu>20 ram>500 status:running")
        });
        let process_table = cx.new(|cx| {
            let saved_ids = saved_columns.iter().map(String::as_str).collect::<Vec<_>>();
            let mut delegate = ProcessTableDelegate::with_column_ids(&saved_ids);
            delegate
                .processes_mut()
                .set_favorites(saved_favorites.iter().copied());
            TableState::new(delegate, window, cx)
                .col_selectable(false)
                .row_selectable(true)
                .col_movable(false)
        });
        let connection_table = cx.new(|cx| {
            TableState::new(ConnectionTableDelegate::new(), window, cx)
                .col_selectable(false)
                .row_selectable(false)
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
                        dashboard.handle_tray_commands(cx);
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();

        Self {
            focus_handle,
            stats: SystemStats::default(),
            process_table,
            connection_table,
            main_view: MainView::Processes,
            main_window,
            hud_window: None,
            hud_metrics,
            tray_sender,
            tray_receiver,
            search_input,
            selected_process: None,
            copied_process: None,
            history_paused: false,
            show_render_diagnostics,
            frame_diagnostics: FrameDiagnostics::default(),
            alerts_enabled: true,
            alert_thresholds: AlertThresholds::recommended(),
            alert_evaluator: AlertEvaluator::default(),
            alert_events: VecDeque::new(),
            unread_alerts: 0,
            recorder: SessionRecorder::new(RECORDING_CAPACITY),
            recording_feedback: None,
            settings,
            _subscriptions: subscriptions,
        }
    }

    fn handle_tray_commands(&mut self, cx: &mut Context<Self>) {
        while let Ok(command) = self.tray_receiver.try_recv() {
            match command {
                TrayCommand::ShowDashboard => {
                    let _ = self.main_window.update(cx, |_, window, _| {
                        window.activate_window();
                    });
                }
                TrayCommand::ToggleHud => self.toggle_hud(cx),
                TrayCommand::Quit => cx.quit(),
            }
        }
    }

    fn toggle_hud(&mut self, cx: &mut Context<Self>) {
        if let Some(handle) = self.hud_window.take()
            && handle
                .update(cx, |_, window, _| window.remove_window())
                .is_ok()
        {
            return;
        }

        let hud_size = size(px(430.), px(132.));
        let display = cx.primary_display();
        let window_bounds = display.as_ref().map_or_else(
            || WindowBounds::centered(hud_size, cx),
            |display| {
                let margin = px(18.);
                WindowBounds::Windowed(Bounds {
                    origin: display.bounds().top_right() - point(hud_size.width + margin, -margin),
                    size: hud_size,
                })
            },
        );
        let options = WindowOptions {
            window_bounds: Some(window_bounds),
            titlebar: None,
            focus: false,
            show: true,
            kind: WindowKind::PopUp,
            is_movable: true,
            is_resizable: false,
            is_minimizable: false,
            display_id: display.map(|display| display.id()),
            app_id: Some("rustat-hud".to_owned()),
            window_min_size: Some(hud_size),
            window_decorations: Some(WindowDecorations::Client),
            ..Default::default()
        };
        let metrics = self.hud_metrics.clone();
        let sender = self.tray_sender.clone();
        match cx.open_window(options, move |window, cx| {
            window.set_window_title("Rustat HUD");
            let hud = cx.new(|cx| CompactHud::new(metrics, sender, cx));
            cx.new(|cx| Root::new(hud, window, cx))
        }) {
            Ok(handle) => self.hud_window = Some(handle),
            Err(error) => {
                self.process_table.update(cx, |table, cx| {
                    table
                        .delegate_mut()
                        .processes_mut()
                        .mark_error(format!("Could not open the compact HUD: {error}"));
                    cx.notify();
                });
            }
        }
        cx.notify();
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
        let processes = table.read(cx).delegate().processes();
        self.selected_process = processes
            .visible()
            .get(row)
            .map(|process| process.identity)
            .filter(|identity| processes.process(*identity).is_some());
        cx.notify();
    }

    fn apply_update(&mut self, update: PollUpdate, cx: &mut Context<Self>) {
        self.hud_metrics.update(&update.metrics);
        let recorded = recorded_sample(&update.metrics);
        if self.alerts_enabled {
            for event in self
                .alert_evaluator
                .evaluate(&self.alert_thresholds, &recorded)
            {
                if matches!(
                    event.kind,
                    AlertEventKind::Triggered | AlertEventKind::Escalated
                ) {
                    self.unread_alerts = self.unread_alerts.saturating_add(1);
                }
                if self.alert_events.len() == ALERT_EVENT_CAPACITY {
                    self.alert_events.pop_front();
                }
                self.alert_events.push_back(event);
            }
        }
        let _ = self.recorder.record(recorded);
        self.stats
            .apply_with_history(update.metrics, !self.history_paused);
        if let Some(connections) = update.connections {
            self.connection_table.update(cx, |table, cx| {
                table.delegate_mut().replace(connections);
                table.refresh(cx);
                cx.notify();
            });
        }
        if let Some(processes) = update.processes {
            self.process_table.update(cx, |table, cx| {
                table.delegate_mut().processes_mut().replace_with_history(
                    processes,
                    Instant::now(),
                    !self.history_paused,
                );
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

    fn cycle_history_range(&mut self, cx: &mut Context<Self>) {
        let next = self.stats.history_range().next();
        self.stats.set_history_range(next);
        self.process_table.update(cx, |table, cx| {
            table.delegate_mut().processes_mut().set_history_range(next);
            table.refresh(cx);
            cx.notify();
        });
        cx.notify();
    }

    fn persist_process_columns(&mut self, cx: &mut Context<Self>) {
        let ids = self
            .process_table
            .read(cx)
            .delegate()
            .active_columns()
            .iter()
            .map(|column| column.id())
            .collect::<Vec<_>>();
        self.settings
            .set_list("process.columns", ids.iter().copied());
        if let Err(error) = self.settings.save() {
            self.process_table.update(cx, |table, cx| {
                table
                    .delegate_mut()
                    .processes_mut()
                    .mark_error(format!("Could not save the table layout: {error}"));
                cx.notify();
            });
        }
    }

    fn set_process_layout(&mut self, layout: ProcessTableLayout, cx: &mut Context<Self>) {
        self.process_table.update(cx, |table, cx| {
            table.delegate_mut().set_layout(layout);
            table.refresh(cx);
            cx.notify();
        });
        self.persist_process_columns(cx);
        cx.notify();
    }

    fn toggle_process_column(
        &mut self,
        column: ProcessColumn,
        visible: bool,
        cx: &mut Context<Self>,
    ) {
        self.process_table.update(cx, |table, cx| {
            table.delegate_mut().toggle_column(column, visible);
            table.refresh(cx);
            cx.notify();
        });
        self.persist_process_columns(cx);
        cx.notify();
    }

    fn toggle_process_favorite(&mut self, identity: ProcessIdentity, cx: &mut Context<Self>) {
        self.process_table.update(cx, |table, cx| {
            table
                .delegate_mut()
                .processes_mut()
                .toggle_favorite(identity);
            table.refresh(cx);
            cx.notify();
        });
        let mut favorite_keys = self
            .process_table
            .read(cx)
            .delegate()
            .processes()
            .favorites()
            .iter()
            .copied()
            .map(ProcessIdentity::storage_key)
            .collect::<Vec<_>>();
        favorite_keys.sort_unstable();
        self.settings.set_list(
            "process.favorites",
            favorite_keys.iter().map(String::as_str),
        );
        if let Err(error) = self.settings.save() {
            self.process_table.update(cx, |table, cx| {
                table
                    .delegate_mut()
                    .processes_mut()
                    .mark_error(format!("Could not save process favorites: {error}"));
                cx.notify();
            });
        }
        cx.notify();
    }

    fn copy_process_details(&mut self, process: ProcessSnapshot, cx: &mut Context<Self>) {
        let identity = process.identity;
        cx.write_to_clipboard(ClipboardItem::new_string(format_process_details(&process)));
        self.copied_process = Some(identity);
        cx.spawn(async move |this, cx| {
            Timer::after(Duration::from_millis(1_500)).await;
            let _ = this.update(cx, |dashboard, cx| {
                if dashboard.copied_process == Some(identity) {
                    dashboard.copied_process = None;
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn set_render_diagnostics(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.show_render_diagnostics = enabled;
        self.frame_diagnostics.reset();
        self.settings
            .set_bool("developer.render_diagnostics", enabled);
        if let Err(error) = self.settings.save() {
            self.process_table.update(cx, |table, cx| {
                table
                    .delegate_mut()
                    .processes_mut()
                    .mark_error(format!("Could not save the developer setting: {error}"));
                cx.notify();
            });
        }
        cx.notify();
    }

    fn bottleneck_report(&self, cx: &App) -> BottleneckReport {
        let table = self.process_table.read(cx);
        evaluate_bottleneck(self.stats.latest(), table.delegate().processes().source())
    }

    fn open_bottleneck_radar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let report = self.bottleneck_report(cx);
        let points = [
            ("CPU", report.scores.cpu),
            ("Memory", report.scores.memory),
            ("I/O", report.scores.io),
            ("GPU", report.scores.gpu),
        ];
        window.open_dialog(cx, move |dialog, _, cx| {
            dialog
                .title("Resource Bottleneck Radar")
                .width(px(560.))
                .child(
                    v_flex()
                        .gap_4()
                        .child(
                            h_flex()
                                .justify_between()
                                .child(
                                    v_flex()
                                        .gap_1()
                                        .child(
                                            div()
                                                .text_xl()
                                                .font_semibold()
                                                .text_color(match report.severity {
                                                    BottleneckSeverity::Severe => cx.theme().danger,
                                                    BottleneckSeverity::Elevated => accent(),
                                                    BottleneckSeverity::Healthy => {
                                                        cx.theme().success
                                                    }
                                                })
                                                .child(report.kind.label()),
                                        )
                                        .child(
                                            div()
                                                .text_sm()
                                                .text_color(cx.theme().muted_foreground)
                                                .child(report.severity.label()),
                                        ),
                                )
                                .child(
                                    v_flex()
                                        .items_end()
                                        .child(
                                            div()
                                                .text_lg()
                                                .font_semibold()
                                                .child(format!("{:.0}/100", report.score)),
                                        )
                                        .child(
                                            div()
                                                .text_xs()
                                                .text_color(cx.theme().muted_foreground)
                                                .child(format!(
                                                    "{} confidence",
                                                    report.confidence
                                                )),
                                        ),
                                ),
                        )
                        .child(v_flex().gap_3().children(points.iter().map(
                            |(label, score)| {
                                v_flex()
                                    .gap_1()
                                    .child(
                                        h_flex()
                                            .justify_between()
                                            .child(div().text_sm().font_medium().child(*label))
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(cx.theme().muted_foreground)
                                                    .child(format!("{score:.0}")),
                                            ),
                                    )
                                    .child(
                                        Progress::new()
                                            .h_1()
                                            .w_full()
                                            .bg(accent())
                                            .value(*score as f32),
                                    )
                            },
                        )))
                        .child(
                            div()
                                .text_sm()
                                .font_medium()
                                .child(report.summary.clone()),
                        )
                        .child(
                            v_flex()
                                .gap_2()
                                .children(report.evidence.iter().enumerate().map(
                                    |(index, evidence)| {
                                        h_flex()
                                            .items_start()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .w_4()
                                                    .text_color(accent())
                                                    .child(format!("{}.", index + 1)),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .text_sm()
                                                    .child(evidence.clone()),
                                            )
                                    },
                                )),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child("Scores combine Linux PSI stall time with utilization; throughput alone is never treated as proof of a bottleneck."),
                        ),
                )
        });
    }

    fn open_process_columns_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let dashboard = cx.entity().clone();
        let process_table = self.process_table.clone();
        let render_diagnostics = self.show_render_diagnostics;
        window.open_dialog(cx, move |dialog, _, cx| {
            let (active, matching_layout) = {
                let table = process_table.read(cx);
                let delegate = table.delegate();
                (
                    delegate.active_columns().to_vec(),
                    delegate.matching_layout(),
                )
            };
            dialog.title("Rustat settings").width(px(520.)).child(
                v_flex()
                    .gap_5()
                    .child(
                        v_flex()
                            .gap_2()
                            .child(div().font_semibold().child("Saved layouts"))
                            .child(h_flex().gap_2().children(
                                ProcessTableLayout::ALL.into_iter().enumerate().map(
                                    |(index, layout)| {
                                        let dashboard = dashboard.clone();
                                        Button::new(("process-layout", index))
                                            .label(layout.label())
                                            .small()
                                            .outline()
                                            .when(matching_layout == Some(layout), |button| {
                                                button.primary()
                                            })
                                            .on_click(move |_, _, cx| {
                                                dashboard.update(cx, |dashboard, cx| {
                                                    dashboard.set_process_layout(layout, cx);
                                                });
                                            })
                                    },
                                ),
                            ))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child("The selected layout is restored on the next launch."),
                            ),
                    )
                    .child(
                        v_flex()
                            .gap_2()
                            .child(div().font_semibold().child("Visible columns"))
                            .children(ProcessColumn::OPTIONAL.into_iter().enumerate().map(
                                |(index, column)| {
                                    let dashboard = dashboard.clone();
                                    Checkbox::new(("process-column", index))
                                        .label(column.label())
                                        .checked(active.contains(&column))
                                        .on_click(move |checked: &bool, _, cx| {
                                            dashboard.update(cx, |dashboard, cx| {
                                                dashboard
                                                    .toggle_process_column(column, *checked, cx);
                                            });
                                        })
                                },
                            ))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child("Name and Action are always shown for safety."),
                            ),
                    )
                    .child(
                        v_flex()
                            .gap_2()
                            .child(div().font_semibold().child("Developer"))
                            .child(
                                Checkbox::new("render-diagnostics")
                                    .label("Show FPS and frame-time overlay")
                                    .checked(render_diagnostics)
                                    .on_click({
                                        let dashboard = dashboard.clone();
                                        move |checked: &bool, _, cx| {
                                            dashboard.update(cx, |dashboard, cx| {
                                                dashboard
                                                    .set_render_diagnostics(*checked, cx);
                                            });
                                        }
                                    }),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child("Disabled by default. Enabling it requests continuous animation frames for accurate timing."),
                            ),
                    ),
            )
        });
        cx.notify();
    }

    fn start_recording(&mut self, cx: &mut Context<Self>) {
        self.recorder.start();
        self.recording_feedback = Some("Recording started.".to_owned());
        cx.notify();
    }

    fn toggle_recording_pause(&mut self, cx: &mut Context<Self>) {
        match self.recorder.state() {
            RecorderState::Recording => {
                let _ = self.recorder.pause();
                self.recording_feedback = Some("Recording paused.".to_owned());
            }
            RecorderState::Paused => {
                let _ = self.recorder.resume();
                self.recording_feedback = Some("Recording resumed.".to_owned());
            }
            RecorderState::Stopped => return,
        }
        cx.notify();
    }

    fn stop_recording_and_export(&mut self, cx: &mut Context<Self>) {
        if !self.recorder.stop() {
            return;
        }
        let sample_count = self.recorder.samples().len();
        let mut csv = Vec::new();
        if let Err(error) = self.recorder.write_csv(&mut csv) {
            self.recording_feedback = Some(format!("Could not prepare CSV: {error}"));
            cx.notify();
            return;
        }

        let timestamp = unix_timestamp_millis() / 1_000;
        let suggested_name = format!("rustat-recording-{timestamp}.csv");
        let directory = std::env::current_dir().unwrap_or_else(|_| PathBuf::new());
        let save_dialog = cx.prompt_for_new_path(&directory, Some(&suggested_name));
        cx.spawn(async move |this, cx| {
            let path = match save_dialog.await {
                Ok(Ok(Some(path))) => path,
                Ok(Ok(None)) => {
                    let _ = this.update(cx, |dashboard, cx| {
                        dashboard.recording_feedback =
                            Some("Recording stopped; CSV export was canceled.".to_owned());
                        cx.notify();
                    });
                    return;
                }
                Ok(Err(error)) => {
                    let _ = this.update(cx, |dashboard, cx| {
                        dashboard.recording_feedback =
                            Some(format!("Could not open the save dialog: {error}"));
                        cx.notify();
                    });
                    return;
                }
                Err(error) => {
                    let _ = this.update(cx, |dashboard, cx| {
                        dashboard.recording_feedback =
                            Some(format!("The save dialog closed unexpectedly: {error}"));
                        cx.notify();
                    });
                    return;
                }
            };
            let output_path = path.clone();
            let result = cx
                .background_spawn(async move { std::fs::write(&output_path, csv) })
                .await;
            let _ = this.update(cx, |dashboard, cx| {
                dashboard.recording_feedback = Some(match result {
                    Ok(()) => format!(
                        "Saved {sample_count} samples to {}.",
                        path.to_string_lossy()
                    ),
                    Err(error) => format!("Could not save recording: {error}"),
                });
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn open_alerts_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.unread_alerts = 0;
        let dashboard = cx.entity().clone();
        let enabled = self.alerts_enabled;
        let threshold_rows = alert_threshold_rows(&self.alert_thresholds);
        let event_rows = self
            .alert_events
            .iter()
            .rev()
            .take(20)
            .map(format_alert_event)
            .collect::<Vec<_>>();

        window.open_dialog(cx, move |dialog, _, cx| {
            let toggle_dashboard = dashboard.clone();
            let recommended_dashboard = dashboard.clone();
            let sensitive_dashboard = dashboard.clone();
            let clear_dashboard = dashboard.clone();
            dialog
                .title("Alerts")
                .width(px(620.))
                .child(
                    div().max_h(px(560.)).overflow_y_scrollbar().child(
                        v_flex()
                            .p_1()
                            .gap_5()
                        .child(
                            v_flex()
                                .gap_2()
                                .child(div().font_semibold().child("Alert profile"))
                                .child(
                                    div()
                                        .text_sm()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(
                                            "Alerts are edge-triggered and use hysteresis, so sustained load does not create a notification every second.",
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .gap_2()
                                        .child(
                                            Button::new("toggle-alerts")
                                                .label(if enabled {
                                                    "Disable alerts"
                                                } else {
                                                    "Enable alerts"
                                                })
                                                .small()
                                                .when(enabled, |button| button.danger())
                                                .on_click(move |_, _, cx| {
                                                    toggle_dashboard.update(cx, |dashboard, cx| {
                                                        dashboard.alerts_enabled =
                                                            !dashboard.alerts_enabled;
                                                        dashboard.alert_evaluator.reset();
                                                        cx.notify();
                                                    });
                                                }),
                                        )
                                        .child(
                                            Button::new("recommended-alerts")
                                                .label("Balanced")
                                                .small()
                                                .outline()
                                                .on_click(move |_, _, cx| {
                                                    recommended_dashboard.update(
                                                        cx,
                                                        |dashboard, cx| {
                                                            dashboard.alerts_enabled = true;
                                                            dashboard.alert_thresholds =
                                                                AlertThresholds::recommended();
                                                            dashboard.alert_evaluator.reset();
                                                            cx.notify();
                                                        },
                                                    );
                                                }),
                                        )
                                        .child(
                                            Button::new("sensitive-alerts")
                                                .label("Sensitive")
                                                .small()
                                                .outline()
                                                .on_click(move |_, _, cx| {
                                                    sensitive_dashboard.update(
                                                        cx,
                                                        |dashboard, cx| {
                                                            dashboard.alerts_enabled = true;
                                                            dashboard.alert_thresholds =
                                                                AlertThresholds::sensitive();
                                                            dashboard.alert_evaluator.reset();
                                                            cx.notify();
                                                        },
                                                    );
                                                }),
                                        ),
                                ),
                        )
                        .child(
                            v_flex()
                                .gap_2()
                                .child(div().font_semibold().child("Active thresholds"))
                                .children(threshold_rows.clone().into_iter().map(|row| {
                                    div()
                                        .rounded_md()
                                        .bg(cx.theme().muted.opacity(0.45))
                                        .px_3()
                                        .py_2()
                                        .text_sm()
                                        .child(row)
                                })),
                        )
                        .child(
                            v_flex()
                                .gap_2()
                                .child(
                                    h_flex()
                                        .justify_between()
                                        .child(div().font_semibold().child("Recent events"))
                                        .child(
                                            Button::new("clear-alert-events")
                                                .label("Clear")
                                                .small()
                                                .ghost()
                                                .on_click(move |_, _, cx| {
                                                    clear_dashboard.update(cx, |dashboard, cx| {
                                                        dashboard.alert_events.clear();
                                                        dashboard.unread_alerts = 0;
                                                        cx.notify();
                                                    });
                                                }),
                                        ),
                                )
                                .when(event_rows.is_empty(), |events| {
                                    events.child(
                                        div()
                                            .rounded_md()
                                            .border_1()
                                            .border_color(cx.theme().border)
                                            .p_3()
                                            .text_sm()
                                            .text_color(cx.theme().muted_foreground)
                                            .child("No alert transitions recorded yet."),
                                    )
                                })
                                .children(event_rows.clone().into_iter().map(|row| {
                                    div()
                                        .border_b_1()
                                        .border_color(cx.theme().border)
                                        .py_2()
                                        .text_sm()
                                        .child(row)
                                })),
                        ),
                    ),
                )
        });
        cx.notify();
    }

    fn on_toggle_history(&mut self, _: &ToggleHistory, _: &mut Window, cx: &mut Context<Self>) {
        self.history_paused = !self.history_paused;
        cx.notify();
    }

    fn on_toggle_hud(&mut self, _: &ToggleHud, _: &mut Window, cx: &mut Context<Self>) {
        self.toggle_hud(cx);
    }

    fn on_toggle_recording(&mut self, _: &ToggleRecording, _: &mut Window, cx: &mut Context<Self>) {
        if self.recorder.state() == RecorderState::Stopped {
            self.start_recording(cx);
        } else {
            self.stop_recording_and_export(cx);
        }
    }

    fn on_focus_search(&mut self, _: &FocusSearch, window: &mut Window, cx: &mut Context<Self>) {
        self.search_input.read(cx).focus_handle(cx).focus(window);
    }

    fn on_open_alerts(&mut self, _: &OpenAlerts, window: &mut Window, cx: &mut Context<Self>) {
        self.open_alerts_dialog(window, cx);
    }

    fn on_configure_process_table(
        &mut self,
        _: &ConfigureProcessTable,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_process_columns_dialog(window, cx);
    }

    fn card_shell(
        &self,
        title: &'static str,
        icon: IconName,
        width: gpui::Pixels,
        cx: &App,
    ) -> Div {
        v_flex()
            .h(px(CARD_HEIGHT))
            .w(width)
            .flex_none()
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

    fn render_cpu_card(&self, width: gpui::Pixels, cx: &App) -> impl IntoElement {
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

        self.card_shell("CPU", IconName::ChartPie, width, cx).child(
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

    fn render_memory_card(&self, width: gpui::Pixels, cx: &App) -> impl IntoElement {
        let current = self.stats.latest();
        let used = format_decimal_bytes(current.memory_used as f64);
        let total = format_decimal_bytes(current.memory_total as f64);
        let percent = current.memory_percent();
        let swap_used = format_decimal_bytes(current.swap_used as f64);
        let swap_total = format_decimal_bytes(current.swap_total as f64);
        let swap_percent = current.swap_percent();

        self.card_shell("Memory", IconName::Frame, width, cx).child(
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

    fn render_network_card(&self, width: gpui::Pixels, cx: &App) -> impl IntoElement {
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

        self.card_shell("Network", IconName::Globe, width, cx)
            .child(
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
                    .child(div().h(px(92.)).w_full().flex_none().child(chart))
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!(
                                "Non-loopback interfaces · rolling {}",
                                self.stats.history_range().label()
                            )),
                    ),
            )
    }

    fn render_disk_overview(&self, width: gpui::Pixels, cx: &App) -> impl IntoElement {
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

        v_flex()
            .h(px(SYSTEM_ROW_HEIGHT))
            .w(width)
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
                    .child(Icon::new(IconName::GalleryVerticalEnd).text_color(accent()))
                    .child(div().font_medium().child("Disk I/O & Storage"))
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!("{} mounts", current.disks.len())),
                    ),
            )
            .child(
                v_flex()
                    .flex_1()
                    .p_2()
                    .gap_1()
                    .child(
                        h_flex()
                            .gap_4()
                            .child(div().text_sm().font_semibold().text_color(accent()).child(
                                format!("R {}", format_rate(current.disk_read_bytes_per_second)),
                            ))
                            .child(
                                div()
                                    .text_sm()
                                    .font_semibold()
                                    .text_color(accent_light())
                                    .child(format!(
                                        "W {}",
                                        format_rate(current.disk_write_bytes_per_second)
                                    )),
                            ),
                    )
                    .child(div().h(px(32.)).w_full().child(chart))
                    .when_some(primary, |panel, disk| {
                        panel
                            .child(
                                h_flex()
                                    .justify_between()
                                    .child(div().text_xs().font_medium().truncate().child(format!(
                                        "{} · {} · {}",
                                        disk.mount_point, disk.file_system, disk.name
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
                                    .h_1()
                                    .w_full()
                                    .bg(accent())
                                    .value(disk.used_percent()),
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

    fn render_hardware_overview(&self, width: gpui::Pixels, cx: &App) -> impl IntoElement {
        let current = self.stats.latest();
        let hottest = current.temperatures.iter().max_by(|left, right| {
            left.celsius
                .partial_cmp(&right.celsius)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let gpu = current.gpus.first();

        v_flex()
            .h(px(SYSTEM_ROW_HEIGHT))
            .w(width)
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
                    .gap_2()
                    .child(
                        v_flex()
                            .w(px(100.))
                            .gap_1()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child("HOTTEST"),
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
                                        "{} / {}",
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
                                            .child(compact_gpu_name(&gpu.name)),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .truncate()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(format!("{utilization} · {temperature}")),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .truncate()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(vram),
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

    fn render_pressure_metric(
        &self,
        label: &'static str,
        value: Option<f64>,
        color: Hsla,
        cx: &App,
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
                div().text_sm().font_semibold().text_color(color).child(
                    value
                        .map(|value| format!("{value:.2}%"))
                        .unwrap_or_else(|| "Unavailable".to_owned()),
                ),
            )
    }

    fn render_pressure_overview(
        &self,
        width: gpui::Pixels,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let current = self.stats.latest();
        let report = self.bottleneck_report(cx);
        let pressure_available = current.pressure.cpu.available
            || current.pressure.memory.available
            || current.pressure.io.available;
        let history: Vec<HistorySample> = self.stats.history().iter().cloned().collect();
        let chart = AreaChart::new(history)
            .x(|sample| sample.sequence.to_string())
            .y(|sample| sample.cpu_pressure_avg10)
            .stroke(accent())
            .fill(accent().opacity(0.12))
            .natural()
            .y(|sample| sample.memory_pressure_avg10)
            .stroke(accent_light())
            .fill(accent_light().opacity(0.06))
            .natural()
            .y(|sample| sample.io_pressure_avg10)
            .stroke(accent_dark())
            .fill(accent_dark().opacity(0.04))
            .natural()
            .tick_margin(8);

        v_flex()
            .h(px(SYSTEM_ROW_HEIGHT))
            .w(width)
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
                    .justify_between()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        h_flex()
                            .gap_2()
                            .child(Icon::new(IconName::PanelBottomOpen).text_color(accent()))
                            .child(div().font_medium().child("System Pressure")),
                    )
                    .child(
                        Button::new("open-bottleneck-radar")
                            .label(report.kind.label())
                            .xsmall()
                            .ghost()
                            .when(report.severity == BottleneckSeverity::Elevated, |button| {
                                button.primary()
                            })
                            .when(report.severity == BottleneckSeverity::Severe, |button| {
                                button.danger()
                            })
                            .tooltip("Open Resource Bottleneck Radar")
                            .on_click(cx.listener(|dashboard, _, window, cx| {
                                dashboard.open_bottleneck_radar(window, cx);
                            })),
                    ),
            )
            .child(
                v_flex()
                    .flex_1()
                    .p_2()
                    .gap_2()
                    .child(
                        h_flex()
                            .gap_3()
                            .child(self.render_pressure_metric(
                                "CPU",
                                current.pressure.cpu.headline_avg10(),
                                accent(),
                                cx,
                            ))
                            .child(self.render_pressure_metric(
                                "MEMORY",
                                current.pressure.memory.headline_avg10(),
                                accent_light(),
                                cx,
                            ))
                            .child(self.render_pressure_metric(
                                "I/O",
                                current.pressure.io.headline_avg10(),
                                accent_dark(),
                                cx,
                            )),
                    )
                    .when(pressure_available, |body| {
                        body.child(div().h(px(50.)).w_full().child(chart))
                    })
                    .when(!pressure_available, |body| {
                        body.child(
                            div()
                                .h(px(50.))
                                .w_full()
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child("PSI unavailable on this kernel"),
                        )
                    }),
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
        let is_favorite = self
            .process_table
            .read(cx)
            .delegate()
            .processes()
            .is_favorite(process.identity);
        let favorite_identity = process.identity;
        let copy_process = process.clone();
        let was_copied = self.copied_process == Some(process.identity);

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
                        h_flex()
                            .gap_1()
                            .child(
                                Button::new("copy-process-details")
                                    .icon(if was_copied {
                                        IconName::Check
                                    } else {
                                        IconName::Copy
                                    })
                                    .label(if was_copied { "Copied" } else { "Copy" })
                                    .small()
                                    .ghost()
                                    .tooltip("Copy all process details to the clipboard")
                                    .on_click(cx.listener(move |dashboard, _, _, cx| {
                                        dashboard.copy_process_details(copy_process.clone(), cx);
                                    })),
                            )
                            .child(
                                Button::new("favorite-process")
                                    .icon(IconName::Star)
                                    .small()
                                    .ghost()
                                    .when(is_favorite, |button| button.primary())
                                    .tooltip(if is_favorite {
                                        "Remove process from favorites"
                                    } else {
                                        "Pin process to the top of the flat list"
                                    })
                                    .on_click(cx.listener(move |dashboard, _, _, cx| {
                                        dashboard.toggle_process_favorite(favorite_identity, cx);
                                    })),
                            )
                            .child(
                                Button::new("close-process-inspector")
                                    .icon(IconName::Close)
                                    .ghost()
                                    .small()
                                    .tooltip("Close process inspector")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.selected_process = None;
                                        cx.notify();
                                    })),
                            ),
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

    fn render_main_view_switch(&self, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .rounded_md()
            .border_1()
            .border_color(cx.theme().border)
            .child(
                Button::new("show-processes")
                    .label("Processes")
                    .xsmall()
                    .ghost()
                    .when(self.main_view == MainView::Processes, |button| {
                        button.primary()
                    })
                    .on_click(cx.listener(|dashboard, _, _, cx| {
                        dashboard.main_view = MainView::Processes;
                        cx.notify();
                    })),
            )
            .child(
                Button::new("show-connections")
                    .label("Connections")
                    .xsmall()
                    .ghost()
                    .when(self.main_view == MainView::Connections, |button| {
                        button.primary()
                    })
                    .on_click(cx.listener(|dashboard, _, _, cx| {
                        dashboard.main_view = MainView::Connections;
                        cx.notify();
                    })),
            )
    }

    fn render_processes(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (total, visible, exited, feedback, view_mode, layout_label, inspector) = {
            let table = self.process_table.read(cx);
            let processes = table.delegate().processes();
            (
                processes.total_count(),
                processes.visible_live_count(),
                processes.visible_exited_count(),
                processes.feedback().cloned(),
                processes.view_mode(),
                table
                    .delegate()
                    .matching_layout()
                    .map(ProcessTableLayout::label)
                    .unwrap_or("Custom"),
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
                                    .child(if exited > 0 && visible == total {
                                        format!("{total} running · {exited} exited recently")
                                    } else if exited > 0 {
                                        format!("{visible} of {total} · {exited} exited recently")
                                    } else if visible == total {
                                        format!("{total} running")
                                    } else {
                                        format!("{visible} of {total}")
                                    }),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(self.render_main_view_switch(cx))
                            .child(
                                h_flex()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(cx.theme().border)
                                    .child(
                                        Button::new("flat-process-view")
                                            .label("Flat")
                                            .xsmall()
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
                                            .xsmall()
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
                                Button::new("process-columns")
                                    .icon(IconName::Settings)
                                    .xsmall()
                                    .ghost()
                                    .tooltip(format!(
                                        "{layout_label} layout · configure process columns and developer options"
                                    ))
                                    .on_click(cx.listener(|dashboard, _, window, cx| {
                                        dashboard.open_process_columns_dialog(window, cx);
                                    })),
                            )
                            .child(
                                Input::new(&self.search_input)
                                    .w(px(240.))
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
                                .flex_1()
                                .min_w(px(0.))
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
                                .tooltip("Dismiss process feedback")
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

    fn render_connections(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let count = self.connection_table.read(cx).delegate().len();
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
                    .justify_between()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().font_semibold().child("Network connections"))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(format!("{count} sockets")),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child("Ownership is limited by /proc permissions"),
                            ),
                    )
                    .child(self.render_main_view_switch(cx)),
            )
            .child(
                div().flex_1().h_full().overflow_hidden().child(
                    Table::new(&self.connection_table)
                        .bordered(false)
                        .stripe(true)
                        .small(),
                ),
            )
    }
}

fn compact_gpu_name(name: &str) -> String {
    ["NVIDIA GeForce ", "AMD Radeon ", "Intel(R) "]
        .into_iter()
        .find_map(|prefix| name.strip_prefix(prefix))
        .unwrap_or(name)
        .to_owned()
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

fn format_process_details(process: &ProcessSnapshot) -> String {
    let parent_pid = process
        .parent_pid
        .map(|pid| pid.to_string())
        .unwrap_or_else(|| "None".to_owned());
    format!(
        "Rustat process details\n\
Name: {}\n\
PID: {}\n\
Start time: {}\n\
Parent PID: {parent_pid}\n\
User: {}\n\
Status: {}\n\
CPU: {:.1}%\n\
Resident memory: {}\n\
Virtual memory: {}\n\
Run time: {}\n\
Disk read rate: {}\n\
Disk write rate: {}\n\
Total disk read: {}\n\
Total disk write: {}\n\
Executable: {}\n\
Working directory: {}\n\
Command: {}",
        process.name,
        process.identity.pid,
        process.identity.start_time,
        process.user,
        process.status,
        process.cpu_percent,
        format_decimal_bytes(process.memory_bytes as f64),
        format_decimal_bytes(process.virtual_memory_bytes as f64),
        format_duration(process.run_time_seconds),
        format_rate(process.disk_read_bytes_per_second),
        format_rate(process.disk_write_bytes_per_second),
        format_decimal_bytes(process.total_disk_read_bytes as f64),
        format_decimal_bytes(process.total_disk_write_bytes as f64),
        process.executable,
        process.current_directory,
        process.command,
    )
}

fn unix_timestamp_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

fn recorded_sample(metrics: &MetricSnapshot) -> RecordedSample {
    let primary_disk = metrics
        .disks
        .iter()
        .find(|disk| disk.mount_point == "/")
        .or_else(|| {
            metrics
                .disks
                .iter()
                .max_by(|left, right| left.used_percent().total_cmp(&right.used_percent()))
        });
    RecordedSample {
        timestamp_millis: unix_timestamp_millis(),
        sequence: metrics.sequence,
        cpu_percent: f64::from(metrics.cpu_percent),
        memory_used_bytes: metrics.memory_used,
        memory_total_bytes: metrics.memory_total,
        swap_used_bytes: metrics.swap_used,
        swap_total_bytes: metrics.swap_total,
        disk_used_percent: primary_disk.map(|disk| f64::from(disk.used_percent())),
        download_bytes_per_second: metrics.download_bytes_per_second,
        upload_bytes_per_second: metrics.upload_bytes_per_second,
        disk_read_bytes_per_second: metrics.disk_read_bytes_per_second,
        disk_write_bytes_per_second: metrics.disk_write_bytes_per_second,
        hottest_temperature_celsius: metrics
            .temperatures
            .iter()
            .map(|temperature| f64::from(temperature.celsius))
            .max_by(f64::total_cmp),
        psi_cpu_avg10: metrics.pressure.cpu.headline_avg10(),
        psi_memory_avg10: metrics.pressure.memory.headline_avg10(),
        psi_io_avg10: metrics.pressure.io.headline_avg10(),
    }
}

fn threshold_text(metric: AlertMetric, threshold: MetricThreshold) -> String {
    let warning = threshold
        .warning_value()
        .map(|value| format!("{value:.0}{}", metric.unit()))
        .unwrap_or_else(|| "off".to_owned());
    let critical = threshold
        .critical_value()
        .map(|value| format!("{value:.0}{}", metric.unit()))
        .unwrap_or_else(|| "off".to_owned());
    format!(
        "{} · warning {warning} · critical {critical} · re-arm −{:.0}{}",
        metric.label(),
        threshold.hysteresis(),
        metric.unit()
    )
}

fn alert_threshold_rows(thresholds: &AlertThresholds) -> Vec<String> {
    [
        AlertMetric::CpuPercent,
        AlertMetric::MemoryPercent,
        AlertMetric::SwapPercent,
        AlertMetric::DiskUsedPercent,
        AlertMetric::HottestTemperature,
        AlertMetric::PsiCpuAvg10,
        AlertMetric::PsiMemoryAvg10,
        AlertMetric::PsiIoAvg10,
    ]
    .into_iter()
    .map(|metric| threshold_text(metric, thresholds.get(metric)))
    .collect()
}

fn format_alert_event(event: &AlertEvent) -> String {
    let action = match event.kind {
        AlertEventKind::Triggered => "triggered",
        AlertEventKind::Escalated => "escalated",
        AlertEventKind::Deescalated => "de-escalated",
        AlertEventKind::Recovered => "recovered",
    };
    let severity = match event.severity {
        AlertSeverity::Warning => "warning",
        AlertSeverity::Critical => "critical",
    };
    format!(
        "{} {action} {severity} at {:.1}{} (threshold {:.1}{})",
        event.metric.label(),
        event.value,
        event.metric.unit(),
        event.threshold,
        event.metric.unit()
    )
}

impl Render for Dashboard {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Three equal cards must fit at the advertised 900 px minimum. Explicit
        // pixel widths avoid chart intrinsic sizes expanding the flex row.
        let dashboard_card_width = (window.viewport_size().width - px(64.)) / 3.;
        let frame_report = self.show_render_diagnostics.then(|| {
            window.request_animation_frame();
            self.frame_diagnostics.record(Instant::now())
        });
        let recorder_state = self.recorder.state();
        // This gpui-component revision leaves modal layers to the application view.
        // Mounting them here makes dialogs and sheets visible above dashboard content.
        let sheet_layer = Root::render_sheet_layer(window, cx);
        let dialog_layer = Root::render_dialog_layer(window, cx);
        let recorded_seconds = self.recorder.samples().len() as u64;
        let recording_tooltip = self.recording_feedback.clone().unwrap_or_else(|| {
            format!(
                "Record live metrics to CSV · retains {} samples · {} dropped",
                self.recorder.capacity(),
                self.recorder.dropped_samples()
            )
        });
        v_flex()
            .size_full()
            .relative()
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::on_toggle_history))
            .on_action(cx.listener(Self::on_toggle_hud))
            .on_action(cx.listener(Self::on_toggle_recording))
            .on_action(cx.listener(Self::on_focus_search))
            .on_action(cx.listener(Self::on_open_alerts))
            .on_action(cx.listener(Self::on_configure_process_table))
            .overflow_hidden()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(
                TitleBar::new().child(
                    h_flex()
                        .w_full()
                        .h_full()
                        .pr_2()
                        .justify_between()
                        .child(
                            h_flex()
                                .gap_2()
                                .child(div().text_lg().font_semibold().child("Rustat"))
                                .child(div().text_xs().text_color(accent()).child("LIVE"))
                                .when(self.history_paused, |header| {
                                    header.child(
                                        div()
                                            .text_xs()
                                            .text_color(accent_light())
                                            .child("HISTORY PAUSED"),
                                    )
                                })
                                .when(recorder_state != RecorderState::Stopped, |header| {
                                    header.child(
                                        div().text_xs().text_color(cx.theme().danger).child(
                                            match recorder_state {
                                                RecorderState::Recording => format!(
                                                    "● REC {}",
                                                    format_duration(recorded_seconds)
                                                ),
                                                RecorderState::Paused => format!(
                                                    "● REC PAUSED {}",
                                                    format_duration(recorded_seconds)
                                                ),
                                                RecorderState::Stopped => String::new(),
                                            },
                                        ),
                                    )
                                }),
                        )
                        .child(
                            h_flex()
                                .gap_1()
                                .child(
                                    Button::new("cycle-history-range")
                                        .label(self.stats.history_range().label())
                                        .xsmall()
                                        .ghost()
                                        .tooltip("Chart history range · click for 60s, 5m, or 30m")
                                        .on_click(cx.listener(|dashboard, _, _, cx| {
                                            dashboard.cycle_history_range(cx);
                                        })),
                                )
                                .child(
                                    Button::new("toggle-compact-hud")
                                        .label("HUD")
                                        .xsmall()
                                        .ghost()
                                        .tooltip("Toggle the compact always-on-top monitor")
                                        .on_click(cx.listener(|dashboard, _, _, cx| {
                                            dashboard.toggle_hud(cx);
                                        })),
                                )
                                .child(
                                    Button::new("toggle-history-pause")
                                        .label(if self.history_paused {
                                            "Resume"
                                        } else {
                                            "Pause"
                                        })
                                        .xsmall()
                                        .ghost()
                                        .tooltip(if self.history_paused {
                                            "Resume all rolling chart histories"
                                        } else {
                                            "Freeze chart history while live values keep updating"
                                        })
                                        .on_click(cx.listener(|dashboard, _, _, cx| {
                                            dashboard.history_paused = !dashboard.history_paused;
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    Button::new("open-alerts")
                                        .icon(IconName::Bell)
                                        .label(if self.unread_alerts == 0 {
                                            "Alerts".to_owned()
                                        } else {
                                            format!("Alerts ({})", self.unread_alerts)
                                        })
                                        .xsmall()
                                        .ghost()
                                        .tooltip("Alert profiles, thresholds, and event history")
                                        .on_click(cx.listener(|dashboard, _, window, cx| {
                                            dashboard.open_alerts_dialog(window, cx);
                                        })),
                                )
                                .when(recorder_state == RecorderState::Stopped, |controls| {
                                    controls.child(
                                        Button::new("start-recording")
                                            .label("Record")
                                            .xsmall()
                                            .ghost()
                                            .tooltip(recording_tooltip.clone())
                                            .on_click(cx.listener(|dashboard, _, _, cx| {
                                                dashboard.start_recording(cx);
                                            })),
                                    )
                                })
                                .when(recorder_state != RecorderState::Stopped, |controls| {
                                    controls
                                        .child(
                                            Button::new("pause-recording")
                                                .label(if recorder_state == RecorderState::Paused {
                                                    "Resume rec"
                                                } else {
                                                    "Pause rec"
                                                })
                                                .xsmall()
                                                .ghost()
                                                .tooltip("Pause or resume CSV sample capture")
                                                .on_click(cx.listener(|dashboard, _, _, cx| {
                                                    dashboard.toggle_recording_pause(cx);
                                                })),
                                        )
                                        .child(
                                            Button::new("stop-recording")
                                                .label("Stop & save")
                                                .xsmall()
                                                .danger()
                                                .tooltip(
                                                    "Stop recording and choose a CSV destination",
                                                )
                                                .on_click(cx.listener(|dashboard, _, _, cx| {
                                                    dashboard.stop_recording_and_export(cx);
                                                })),
                                        )
                                }),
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
                            .child(self.render_cpu_card(dashboard_card_width, cx))
                            .child(self.render_memory_card(dashboard_card_width, cx))
                            .child(self.render_network_card(dashboard_card_width, cx)),
                    )
                    .child(
                        h_flex()
                            .w_full()
                            .gap_4()
                            .child(self.render_disk_overview(dashboard_card_width, cx))
                            .child(self.render_pressure_overview(dashboard_card_width, cx))
                            .child(self.render_hardware_overview(dashboard_card_width, cx)),
                    )
                    .child(match self.main_view {
                        MainView::Processes => self.render_processes(cx).into_any_element(),
                        MainView::Connections => self.render_connections(cx).into_any_element(),
                    }),
            )
            .when_some(frame_report, |dashboard, report| {
                dashboard.child(
                    v_flex()
                        .absolute()
                        .right_3()
                        .bottom_3()
                        .px_3()
                        .py_2()
                        .gap_1()
                        .rounded_md()
                        .border_1()
                        .border_color(cx.theme().border)
                        .bg(cx.theme().background.opacity(0.94))
                        .child(
                            h_flex()
                                .gap_2()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_semibold()
                                        .text_color(if report.p95_ms > 33.3 {
                                            cx.theme().danger
                                        } else {
                                            accent()
                                        })
                                        .child(format!("{:.0} FPS", report.fps)),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(format!("avg {:.1} ms", report.average_ms)),
                                ),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(format!("p95 {:.1} ms · 120-frame window", report.p95_ms)),
                        ),
                )
            })
            .children(sheet_layer)
            .children(dialog_layer)
    }
}

#[cfg(test)]
mod tests {
    use super::{FrameDiagnostics, format_process_details};
    use crate::state::{ProcessIdentity, ProcessSnapshot};
    use std::time::{Duration, Instant};

    #[test]
    fn render_diagnostics_report_a_bounded_frame_window() {
        let mut diagnostics = FrameDiagnostics::default();
        let start = Instant::now();
        diagnostics.record(start);
        for frame in 1..=150 {
            diagnostics.record(start + Duration::from_millis(frame * 16));
        }
        let report = diagnostics.report();
        assert_eq!(diagnostics.frame_times_ms.len(), 120);
        assert!((report.fps - 62.5).abs() < 0.01);
        assert!((report.p95_ms - 16.0).abs() < 0.01);
        diagnostics.reset();
        assert_eq!(diagnostics.report().fps, 0.0);
    }

    #[test]
    fn copied_process_details_include_identity_and_diagnostics() {
        let process = ProcessSnapshot {
            identity: ProcessIdentity {
                pid: 42,
                start_time: 123,
            },
            parent_pid: Some(7),
            tree_depth: 0,
            name: "worker".to_owned(),
            command: "worker --serve".to_owned(),
            executable: "/usr/bin/worker".to_owned(),
            current_directory: "/srv/app".to_owned(),
            user: "apex".to_owned(),
            cpu_percent: 12.5,
            memory_bytes: 250_000_000,
            virtual_memory_bytes: 500_000_000,
            run_time_seconds: 125,
            disk_read_bytes_per_second: 2_000.0,
            disk_write_bytes_per_second: 3_000.0,
            total_disk_read_bytes: 4_000,
            total_disk_write_bytes: 5_000,
            status: "Running".to_owned(),
        };

        let details = format_process_details(&process);
        assert!(details.starts_with("Rustat process details\nName: worker\nPID: 42"));
        assert!(details.contains("Start time: 123\nParent PID: 7"));
        assert!(details.contains("CPU: 12.5%"));
        assert!(details.contains("Resident memory: 250.0 MB"));
        assert!(details.contains("Command: worker --serve"));
    }
}
