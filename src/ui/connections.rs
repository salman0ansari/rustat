use std::cmp::Ordering;

use gpui::{
    App, Context, IntoElement, ParentElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _,
};
use gpui_component::{
    ActiveTheme as _,
    table::{Column, ColumnSort, TableDelegate, TableState},
};

use crate::network::ConnectionSnapshot;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ConnectionColumn {
    Protocol,
    Local,
    Remote,
    State,
    Pid,
    Process,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SortDirection {
    Ascending,
    Descending,
}

pub struct ConnectionTableDelegate {
    rows: Vec<ConnectionSnapshot>,
    columns: Vec<Column>,
    sort_column: ConnectionColumn,
    sort_direction: SortDirection,
    loaded: bool,
}

impl ConnectionTableDelegate {
    pub fn new() -> Self {
        let columns = [
            ConnectionColumn::Protocol,
            ConnectionColumn::Local,
            ConnectionColumn::Remote,
            ConnectionColumn::State,
            ConnectionColumn::Pid,
            ConnectionColumn::Process,
        ]
        .into_iter()
        .map(build_column)
        .collect();
        Self {
            rows: Vec::new(),
            columns,
            sort_column: ConnectionColumn::Protocol,
            sort_direction: SortDirection::Ascending,
            loaded: false,
        }
    }

    pub fn replace(&mut self, rows: Vec<ConnectionSnapshot>) {
        self.rows = rows;
        self.loaded = true;
        self.sort_rows();
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    fn sort_rows(&mut self) {
        let column = self.sort_column;
        let direction = self.sort_direction;
        self.rows.sort_by(|left, right| {
            let ordering = match column {
                ConnectionColumn::Protocol => left.protocol.cmp(&right.protocol),
                ConnectionColumn::Local => left.local_address.cmp(&right.local_address),
                ConnectionColumn::Remote => left.remote_address.cmp(&right.remote_address),
                ConnectionColumn::State => left.state.cmp(&right.state),
                ConnectionColumn::Pid => left.pid.cmp(&right.pid),
                ConnectionColumn::Process => left.process_name.cmp(&right.process_name),
            };
            match direction {
                SortDirection::Ascending => ordering,
                SortDirection::Descending => ordering.reverse(),
            }
            .then_with(|| compare_identity(left, right))
        });
    }
}

fn compare_identity(left: &ConnectionSnapshot, right: &ConnectionSnapshot) -> Ordering {
    left.protocol
        .cmp(&right.protocol)
        .then_with(|| left.local_address.cmp(&right.local_address))
        .then_with(|| left.remote_address.cmp(&right.remote_address))
        .then_with(|| left.pid.cmp(&right.pid))
}

impl TableDelegate for ConnectionTableDelegate {
    fn columns_count(&self, _: &App) -> usize {
        self.columns.len()
    }

    fn rows_count(&self, _: &App) -> usize {
        self.rows.len()
    }

    fn loading(&self, _: &App) -> bool {
        !self.loaded
    }

    fn render_empty(
        &mut self,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .child("No network sockets are visible to this user")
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
        self.sort_column = match col_ix {
            0 => ConnectionColumn::Protocol,
            1 => ConnectionColumn::Local,
            2 => ConnectionColumn::Remote,
            3 => ConnectionColumn::State,
            4 => ConnectionColumn::Pid,
            5 => ConnectionColumn::Process,
            _ => return,
        };
        self.sort_direction = match sort {
            ColumnSort::Descending => SortDirection::Descending,
            ColumnSort::Ascending | ColumnSort::Default => SortDirection::Ascending,
        };
        self.sort_rows();
        cx.notify();
    }

    fn render_td(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let Some(row) = self.rows.get(row_ix) else {
            return div().into_any_element();
        };
        match col_ix {
            0 => div()
                .text_xs()
                .child(row.protocol.label())
                .into_any_element(),
            1 => div()
                .text_xs()
                .truncate()
                .child(row.local_address.clone())
                .into_any_element(),
            2 => div()
                .text_xs()
                .truncate()
                .child(row.remote_address.clone())
                .into_any_element(),
            3 => div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(row.state.clone())
                .into_any_element(),
            4 => div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(
                    row.pid
                        .map(|pid| pid.to_string())
                        .unwrap_or_else(|| "—".to_owned()),
                )
                .into_any_element(),
            5 => div()
                .text_sm()
                .truncate()
                .when(row.pid.is_none(), |cell| {
                    cell.text_color(cx.theme().muted_foreground)
                })
                .child(row.process_name.clone())
                .into_any_element(),
            _ => div().into_any_element(),
        }
    }
}

fn build_column(column: ConnectionColumn) -> Column {
    match column {
        ConnectionColumn::Protocol => Column::new("protocol", "Protocol")
            .width(90.)
            .sortable()
            .sort(ColumnSort::Ascending),
        ConnectionColumn::Local => Column::new("local", "Local address").width(270.).sortable(),
        ConnectionColumn::Remote => Column::new("remote", "Remote address")
            .width(270.)
            .sortable(),
        ConnectionColumn::State => Column::new("state", "State").width(140.).sortable(),
        ConnectionColumn::Pid => Column::new("pid", "PID").width(90.).sortable().text_right(),
        ConnectionColumn::Process => Column::new("process", "Process").width(220.).sortable(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::network::ConnectionProtocol;

    fn row(pid: Option<u32>, process: &str, local: &str) -> ConnectionSnapshot {
        ConnectionSnapshot {
            protocol: ConnectionProtocol::Tcp,
            local_address: local.to_owned(),
            remote_address: "*".to_owned(),
            state: "Listening".to_owned(),
            pid,
            process_name: process.to_owned(),
        }
    }

    #[test]
    fn connection_sorting_is_deterministic() {
        let mut delegate = ConnectionTableDelegate::new();
        delegate.replace(vec![
            row(Some(9), "zeta", "127.0.0.1:9"),
            row(Some(2), "alpha", "127.0.0.1:2"),
        ]);
        delegate.sort_column = ConnectionColumn::Process;
        delegate.sort_rows();
        assert_eq!(delegate.rows[0].pid, Some(2));
        delegate.sort_direction = SortDirection::Descending;
        delegate.sort_rows();
        assert_eq!(delegate.rows[0].pid, Some(9));
    }
}
