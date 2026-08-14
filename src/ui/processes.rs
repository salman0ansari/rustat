use std::time::Instant;

use gpui::{
    App, AppContext as _, Context, Div, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Stateful, Styled as _, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::{
    ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariant, ButtonVariants as _},
    dialog::DialogButtonProps,
    table::{Column, ColumnSort, TableDelegate, TableState},
};
use sysinfo::Signal;

use crate::state::{
    ProcessIdentity, ProcessLifecycle, ProcessList, SortColumn, SortDirection, format_rate,
    memory_megabytes, signal_process,
};

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub enum ProcessColumn {
    Pid,
    Name,
    User,
    Cpu,
    Memory,
    DiskRead,
    DiskWrite,
    Uptime,
    Status,
    Action,
}

impl ProcessColumn {
    pub const OPTIONAL: [Self; 8] = [
        Self::Pid,
        Self::User,
        Self::Cpu,
        Self::Memory,
        Self::DiskRead,
        Self::DiskWrite,
        Self::Uptime,
        Self::Status,
    ];

    pub const fn id(self) -> &'static str {
        match self {
            Self::Pid => "pid",
            Self::Name => "name",
            Self::User => "user",
            Self::Cpu => "cpu",
            Self::Memory => "memory",
            Self::DiskRead => "disk_read",
            Self::DiskWrite => "disk_write",
            Self::Uptime => "uptime",
            Self::Status => "status",
            Self::Action => "action",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Pid => "PID",
            Self::Name => "Name",
            Self::User => "User",
            Self::Cpu => "CPU % / core",
            Self::Memory => "RAM (MB)",
            Self::DiskRead => "Disk read",
            Self::DiskWrite => "Disk write",
            Self::Uptime => "Uptime",
            Self::Status => "Status",
            Self::Action => "Action",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Some(match id {
            "pid" => Self::Pid,
            "name" => Self::Name,
            "user" => Self::User,
            "cpu" => Self::Cpu,
            "memory" => Self::Memory,
            "disk_read" => Self::DiskRead,
            "disk_write" => Self::DiskWrite,
            "uptime" => Self::Uptime,
            "status" => Self::Status,
            "action" => Self::Action,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcessTableLayout {
    Standard,
    Compact,
    Io,
    Details,
}

impl ProcessTableLayout {
    pub const ALL: [Self; 4] = [Self::Standard, Self::Compact, Self::Io, Self::Details];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Standard => "Standard",
            Self::Compact => "Compact",
            Self::Io => "I/O",
            Self::Details => "Details",
        }
    }

    pub fn columns(self) -> Vec<ProcessColumn> {
        use ProcessColumn as C;
        match self {
            Self::Standard => vec![C::Pid, C::Name, C::Cpu, C::Memory, C::Status, C::Action],
            Self::Compact => vec![C::Name, C::Cpu, C::Memory, C::Action],
            Self::Io => vec![
                C::Pid,
                C::Name,
                C::DiskRead,
                C::DiskWrite,
                C::Status,
                C::Action,
            ],
            Self::Details => vec![
                C::Pid,
                C::Name,
                C::User,
                C::Cpu,
                C::Memory,
                C::Uptime,
                C::Status,
                C::Action,
            ],
        }
    }
}

pub struct ProcessTableDelegate {
    processes: ProcessList,
    active_columns: Vec<ProcessColumn>,
    columns: Vec<Column>,
}

impl ProcessTableDelegate {
    pub fn with_column_ids(ids: &[&str]) -> Self {
        let requested = ids
            .iter()
            .filter_map(|id| ProcessColumn::from_id(id))
            .collect::<Vec<_>>();
        let active_columns = normalize_columns(if requested.is_empty() {
            ProcessTableLayout::Standard.columns()
        } else {
            requested
        });
        let columns = active_columns.iter().copied().map(build_column).collect();
        Self {
            processes: ProcessList::default(),
            active_columns,
            columns,
        }
    }

    pub fn processes(&self) -> &ProcessList {
        &self.processes
    }

    pub fn processes_mut(&mut self) -> &mut ProcessList {
        &mut self.processes
    }

    pub fn active_columns(&self) -> &[ProcessColumn] {
        &self.active_columns
    }

    pub fn set_layout(&mut self, layout: ProcessTableLayout) {
        self.set_columns(layout.columns());
    }

    pub fn toggle_column(&mut self, column: ProcessColumn, visible: bool) {
        if matches!(column, ProcessColumn::Name | ProcessColumn::Action) {
            return;
        }
        let mut columns = self.active_columns.clone();
        if visible && !columns.contains(&column) {
            columns.push(column);
        } else if !visible {
            columns.retain(|candidate| *candidate != column);
        }
        self.set_columns(columns);
    }

    pub fn matching_layout(&self) -> Option<ProcessTableLayout> {
        ProcessTableLayout::ALL
            .into_iter()
            .find(|layout| layout.columns() == self.active_columns)
    }

    fn set_columns(&mut self, columns: Vec<ProcessColumn>) {
        self.active_columns = normalize_columns(columns);
        self.columns = self
            .active_columns
            .iter()
            .copied()
            .map(build_column)
            .collect();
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
        let column = match self.active_columns.get(col_ix) {
            Some(ProcessColumn::Pid) => SortColumn::Pid,
            Some(ProcessColumn::Name) => SortColumn::Name,
            Some(ProcessColumn::User) => SortColumn::User,
            Some(ProcessColumn::Cpu) => SortColumn::Cpu,
            Some(ProcessColumn::Memory) => SortColumn::Memory,
            Some(ProcessColumn::DiskRead) => SortColumn::DiskRead,
            Some(ProcessColumn::DiskWrite) => SortColumn::DiskWrite,
            Some(ProcessColumn::Uptime) => SortColumn::Uptime,
            Some(ProcessColumn::Status) => SortColumn::Status,
            Some(ProcessColumn::Action) | None => return,
        };
        let direction = match sort {
            ColumnSort::Ascending => SortDirection::Ascending,
            ColumnSort::Default | ColumnSort::Descending => SortDirection::Descending,
        };
        self.processes.set_sort(column, direction);
        cx.notify();
    }

    fn render_tr(
        &mut self,
        row_ix: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> Stateful<Div> {
        let lifecycle = self
            .processes
            .visible()
            .get(row_ix)
            .map(|process| self.processes.lifecycle(process.identity, Instant::now()))
            .unwrap_or_default();
        div()
            .id(("row", row_ix))
            .when(lifecycle == ProcessLifecycle::Started, |row| {
                row.bg(cx.theme().success.opacity(0.08))
            })
            .when(lifecycle == ProcessLifecycle::Exited, |row| {
                row.bg(cx.theme().danger.opacity(0.08))
            })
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

        match self.active_columns.get(col_ix) {
            Some(ProcessColumn::Pid) => div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(process.identity.pid.to_string())
                .into_any_element(),
            Some(ProcessColumn::Name) => {
                let is_favorite = self.processes.is_favorite(process.identity);
                let lifecycle = self.processes.lifecycle(process.identity, Instant::now());
                let tree_prefix = if process.tree_depth > 0 { "↳ " } else { "" };
                let favorite_prefix = if is_favorite { "★ " } else { "" };
                let lifecycle_suffix = match lifecycle {
                    ProcessLifecycle::Started => "  NEW",
                    ProcessLifecycle::Exited => "  EXITED",
                    ProcessLifecycle::Live => "",
                };
                div()
                    .pl(px((process.tree_depth as f32) * 16.))
                    .text_sm()
                    .truncate()
                    .when(is_favorite, |cell| cell.text_color(cx.theme().primary))
                    .when(lifecycle == ProcessLifecycle::Started, |cell| {
                        cell.text_color(cx.theme().success)
                    })
                    .when(lifecycle == ProcessLifecycle::Exited, |cell| {
                        cell.text_color(cx.theme().danger)
                    })
                    .child(format!(
                        "{tree_prefix}{favorite_prefix}{}{lifecycle_suffix}",
                        process.name
                    ))
                    .into_any_element()
            }
            Some(ProcessColumn::User) => div()
                .text_xs()
                .truncate()
                .child(process.user)
                .into_any_element(),
            Some(ProcessColumn::Cpu) => div()
                .text_sm()
                .child(format!("{:.1}%", process.cpu_percent))
                .into_any_element(),
            Some(ProcessColumn::Memory) => div()
                .text_sm()
                .child(format!("{:.1}", memory_megabytes(process.memory_bytes)))
                .into_any_element(),
            Some(ProcessColumn::DiskRead) => div()
                .text_xs()
                .child(format_rate(process.disk_read_bytes_per_second))
                .into_any_element(),
            Some(ProcessColumn::DiskWrite) => div()
                .text_xs()
                .child(format_rate(process.disk_write_bytes_per_second))
                .into_any_element(),
            Some(ProcessColumn::Uptime) => div()
                .text_xs()
                .child(format_uptime(process.run_time_seconds))
                .into_any_element(),
            Some(ProcessColumn::Status) => div()
                .text_xs()
                .text_color(
                    if self.processes.lifecycle(process.identity, Instant::now())
                        == ProcessLifecycle::Exited
                    {
                        cx.theme().danger
                    } else {
                        cx.theme().muted_foreground
                    },
                )
                .child(process.status)
                .into_any_element(),
            Some(ProcessColumn::Action) => {
                let identity = process.identity;
                let own_process = identity.pid == self.processes.own_pid();
                let exited =
                    self.processes.lifecycle(identity, Instant::now()) == ProcessLifecycle::Exited;
                let force = self.processes.force_available(identity, Instant::now());
                let pending = self.processes.is_pending(identity) && !force;
                let label = if exited {
                    "Exited"
                } else if force {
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
                    .disabled(own_process || pending || exited)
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
            None => div().into_any_element(),
        }
    }
}

fn normalize_columns(columns: Vec<ProcessColumn>) -> Vec<ProcessColumn> {
    use ProcessColumn as C;
    const ORDER: [C; 10] = [
        C::Pid,
        C::Name,
        C::User,
        C::Cpu,
        C::Memory,
        C::DiskRead,
        C::DiskWrite,
        C::Uptime,
        C::Status,
        C::Action,
    ];
    ORDER
        .into_iter()
        .filter(|column| matches!(column, C::Name | C::Action) || columns.contains(column))
        .collect()
}

fn build_column(column: ProcessColumn) -> Column {
    match column {
        ProcessColumn::Pid => Column::new(column.id(), column.label())
            .width(76.)
            .sortable()
            .text_right(),
        ProcessColumn::Name => Column::new(column.id(), column.label())
            .width(300.)
            .sortable(),
        ProcessColumn::User => Column::new(column.id(), column.label())
            .width(132.)
            .sortable(),
        ProcessColumn::Cpu => Column::new(column.id(), column.label())
            .width(114.)
            .sortable()
            .text_right()
            .sort(ColumnSort::Descending),
        ProcessColumn::Memory => Column::new(column.id(), column.label())
            .width(112.)
            .sortable()
            .text_right(),
        ProcessColumn::DiskRead | ProcessColumn::DiskWrite => {
            Column::new(column.id(), column.label())
                .width(116.)
                .sortable()
                .text_right()
        }
        ProcessColumn::Uptime => Column::new(column.id(), column.label())
            .width(100.)
            .sortable()
            .text_right(),
        ProcessColumn::Status => Column::new(column.id(), column.label())
            .width(126.)
            .sortable(),
        ProcessColumn::Action => Column::new(column.id(), column.label())
            .width(112.)
            .text_right()
            .resizable(false)
            .movable(false),
    }
}

fn format_uptime(seconds: u64) -> String {
    let days = seconds / 86_400;
    let hours = (seconds % 86_400) / 3_600;
    let minutes = (seconds % 3_600) / 60;
    if days > 0 {
        format!("{days}d {hours}h")
    } else if hours > 0 {
        format!("{hours}h {minutes}m")
    } else {
        format!("{minutes}m")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persisted_column_ids_are_sanitized_and_ordered() {
        let delegate =
            ProcessTableDelegate::with_column_ids(&["disk_write", "unknown", "cpu", "cpu"]);
        assert_eq!(
            delegate.active_columns(),
            &[
                ProcessColumn::Name,
                ProcessColumn::Cpu,
                ProcessColumn::DiskWrite,
                ProcessColumn::Action,
            ]
        );
    }

    #[test]
    fn built_in_layouts_keep_required_columns() {
        for layout in ProcessTableLayout::ALL {
            let columns = layout.columns();
            assert!(columns.contains(&ProcessColumn::Name));
            assert!(columns.contains(&ProcessColumn::Action));
        }
    }
}
