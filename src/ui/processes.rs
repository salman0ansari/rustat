use std::time::Instant;

use gpui::{
    App, AppContext as _, Context, Entity, IntoElement, ParentElement as _, Styled as _, Window,
    div, prelude::FluentBuilder as _, px,
};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariant, ButtonVariants as _},
    dialog::DialogButtonProps,
    table::{Column, ColumnSort, TableDelegate, TableState},
};
use sysinfo::Signal;

use crate::state::{
    ProcessIdentity, ProcessList, SortColumn, SortDirection, memory_megabytes, signal_process,
};

const COL_PID: usize = 0;
const COL_NAME: usize = 1;
const COL_CPU: usize = 2;
const COL_MEMORY: usize = 3;
const COL_STATUS: usize = 4;
const COL_ACTION: usize = 5;

pub struct ProcessTableDelegate {
    processes: ProcessList,
    columns: Vec<Column>,
}

impl ProcessTableDelegate {
    pub fn new() -> Self {
        Self {
            processes: ProcessList::default(),
            columns: vec![
                Column::new("pid", "PID").width(76.).sortable().text_right(),
                Column::new("name", "Name").width(320.).sortable(),
                Column::new("cpu", "CPU % / core")
                    .width(114.)
                    .sortable()
                    .text_right()
                    .sort(ColumnSort::Descending),
                Column::new("memory", "RAM (MB)")
                    .width(112.)
                    .sortable()
                    .text_right(),
                Column::new("status", "Status").width(130.).sortable(),
                Column::new("action", "Action")
                    .width(112.)
                    .text_right()
                    .resizable(false)
                    .movable(false),
            ],
        }
    }

    pub fn processes(&self) -> &ProcessList {
        &self.processes
    }

    pub fn processes_mut(&mut self) -> &mut ProcessList {
        &mut self.processes
    }

    fn open_signal_dialog(
        table: Entity<TableState<Self>>,
        identity: ProcessIdentity,
        process_name: String,
        force: bool,
        window: &mut Window,
        cx: &mut App,
    ) {
        let title = if force {
            "Force kill process?"
        } else {
            "End process?"
        };
        let description = if force {
            format!(
                "{} (PID {}) ignored SIGTERM. SIGKILL stops it immediately without cleanup.",
                process_name, identity.pid
            )
        } else {
            format!(
                "Send SIGTERM to {} (PID {}) so it can shut down cleanly?",
                process_name, identity.pid
            )
        };
        let action_label = if force { "Force Kill" } else { "End Process" };

        window.open_dialog(cx, move |dialog, _, _| {
            let table = table.clone();
            dialog
                .confirm()
                .title(title)
                .child(description.clone())
                .button_props(
                    DialogButtonProps::default()
                        .cancel_text("Cancel")
                        .ok_text(action_label)
                        .ok_variant(ButtonVariant::Danger),
                )
                .on_ok(move |_, _, cx| {
                    let table = table.clone();
                    cx.spawn(async move |cx| {
                        let signal = if force { Signal::Kill } else { Signal::Term };
                        let result = cx
                            .background_spawn(async move { signal_process(identity, signal) })
                            .await;
                        let _ = table.update(cx, |table, cx| {
                            match result {
                                Ok(_) if force => {
                                    table
                                        .delegate_mut()
                                        .processes_mut()
                                        .mark_force_kill_sent(identity);
                                }
                                Ok(_) => {
                                    table
                                        .delegate_mut()
                                        .processes_mut()
                                        .mark_termination_requested(identity, Instant::now());
                                }
                                Err(error) => {
                                    table
                                        .delegate_mut()
                                        .processes_mut()
                                        .mark_error(error.to_string());
                                }
                            }
                            table.refresh(cx);
                            cx.notify();
                        });
                    })
                    .detach();
                    true
                })
        });
    }
}

impl TableDelegate for ProcessTableDelegate {
    fn columns_count(&self, _: &App) -> usize {
        self.columns.len()
    }

    fn rows_count(&self, _: &App) -> usize {
        self.processes.visible().len()
    }

    fn loading(&self, _: &App) -> bool {
        !self.processes.has_loaded()
    }

    fn render_empty(
        &mut self,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let message = if self.processes.query().is_empty() {
            "No processes available".to_owned()
        } else {
            format!("No processes match ‘{}’", self.processes.query())
        };
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .child(message)
    }

    fn column(&self, col_ix: usize, _: &App) -> &Column {
        &self.columns[col_ix]
    }

    fn perform_sort(
        &mut self,
        col_ix: usize,
        sort: ColumnSort,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        let column = match col_ix {
            COL_PID => SortColumn::Pid,
            COL_NAME => SortColumn::Name,
            COL_CPU => SortColumn::Cpu,
            COL_MEMORY => SortColumn::Memory,
            COL_STATUS => SortColumn::Status,
            _ => return,
        };
        let direction = match sort {
            ColumnSort::Ascending => SortDirection::Ascending,
            ColumnSort::Default | ColumnSort::Descending => SortDirection::Descending,
        };
        self.processes.set_sort(column, direction);
        cx.notify();
    }

    fn render_td(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let Some(process) = self.processes.visible().get(row_ix).cloned() else {
            return div().into_any_element();
        };

        match col_ix {
            COL_PID => div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(process.identity.pid.to_string())
                .into_any_element(),
            COL_NAME => div()
                .pl(px((process.tree_depth as f32) * 16.))
                .text_sm()
                .truncate()
                .child(if process.tree_depth > 0 {
                    format!("↳ {}", process.name)
                } else {
                    process.name
                })
                .into_any_element(),
            COL_CPU => div()
                .text_sm()
                .child(format!("{:.1}%", process.cpu_percent))
                .into_any_element(),
            COL_MEMORY => div()
                .text_sm()
                .child(format!("{:.1}", memory_megabytes(process.memory_bytes)))
                .into_any_element(),
            COL_STATUS => div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(process.status)
                .into_any_element(),
            COL_ACTION => {
                let identity = process.identity;
                let own_process = identity.pid == self.processes.own_pid();
                let force = self.processes.force_available(identity, Instant::now());
                let pending = self.processes.is_pending(identity) && !force;
                let label = if force {
                    "Force Kill"
                } else if pending {
                    "Ending…"
                } else {
                    "End"
                };
                let table = cx.entity().clone();
                let name = process.name;
                Button::new(("process-action", identity.pid))
                    .label(label)
                    .small()
                    .ghost()
                    .when(force, |button| button.danger())
                    .disabled(own_process || pending)
                    .on_click(move |_, window, cx| {
                        Self::open_signal_dialog(
                            table.clone(),
                            identity,
                            name.clone(),
                            force,
                            window,
                            cx,
                        );
                    })
                    .into_any_element()
            }
            _ => div().into_any_element(),
        }
    }
}
