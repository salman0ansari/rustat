use std::{
    cmp::Ordering,
    collections::{HashMap, HashSet, VecDeque},
    fmt,
    net::IpAddr,
    time::{Duration, Instant},
};

use sysinfo::{
    Components, Disks, Networks, Pid, ProcessRefreshKind, ProcessStatus, ProcessesToUpdate, Signal,
    System, UpdateKind, Users,
};

use crate::hardware::{GpuSnapshot, collect_gpus};
use crate::network::{ConnectionSnapshot, collect_connections};
use crate::psi::{PsiCollector, PsiSnapshot};

pub const FORCE_KILL_GRACE: Duration = Duration::from_secs(3);
pub const PROCESS_LIFECYCLE_HIGHLIGHT: Duration = Duration::from_secs(6);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HistoryRange {
    #[default]
    SixtySeconds,
    FiveMinutes,
    ThirtyMinutes,
}

impl HistoryRange {
    pub const fn label(self) -> &'static str {
        match self {
            Self::SixtySeconds => "60s",
            Self::FiveMinutes => "5m",
            Self::ThirtyMinutes => "30m",
        }
    }

    pub const fn metric_capacity(self) -> usize {
        match self {
            Self::SixtySeconds => 60,
            Self::FiveMinutes => 300,
            Self::ThirtyMinutes => 1_800,
        }
    }

    pub const fn process_capacity(self) -> usize {
        // Process snapshots arrive every two seconds.
        self.metric_capacity() / 2
    }

    pub const fn next(self) -> Self {
        match self {
            Self::SixtySeconds => Self::FiveMinutes,
            Self::FiveMinutes => Self::ThirtyMinutes,
            Self::ThirtyMinutes => Self::SixtySeconds,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct MetricSnapshot {
    pub sequence: u64,
    pub cpu_percent: f32,
    pub per_core_percent: Vec<f32>,
    pub memory_used: u64,
    pub memory_total: u64,
    pub swap_used: u64,
    pub swap_total: u64,
    pub download_bytes_per_second: f64,
    pub upload_bytes_per_second: f64,
    pub disk_read_bytes_per_second: f64,
    pub disk_write_bytes_per_second: f64,
    pub disks: Vec<DiskSnapshot>,
    pub temperatures: Vec<TemperatureSnapshot>,
    pub gpus: Vec<GpuSnapshot>,
    pub pressure: PsiSnapshot,
}

impl MetricSnapshot {
    pub fn memory_percent(&self) -> f32 {
        percent(self.memory_used, self.memory_total)
    }

    pub fn swap_percent(&self) -> f32 {
        percent(self.swap_used, self.swap_total)
    }
}

#[derive(Clone, Debug)]
pub struct HistorySample {
    pub sequence: u64,
    pub cpu_percent: f64,
    pub download_bytes_per_second: f64,
    pub upload_bytes_per_second: f64,
    pub disk_read_bytes_per_second: f64,
    pub disk_write_bytes_per_second: f64,
    pub cpu_pressure_avg10: f64,
    pub memory_pressure_avg10: f64,
    pub io_pressure_avg10: f64,
}

#[derive(Clone, Debug)]
pub struct DiskSnapshot {
    pub name: String,
    pub mount_point: String,
    pub file_system: String,
    pub total_bytes: u64,
    pub available_bytes: u64,
    pub read_bytes_per_second: f64,
    pub write_bytes_per_second: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TemperatureSnapshot {
    pub label: String,
    pub celsius: f32,
    pub critical_celsius: Option<f32>,
}

impl DiskSnapshot {
    pub fn used_bytes(&self) -> u64 {
        self.total_bytes.saturating_sub(self.available_bytes)
    }

    pub fn used_percent(&self) -> f32 {
        percent(self.used_bytes(), self.total_bytes)
    }
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub struct ProcessIdentity {
    pub pid: u32,
    pub start_time: u64,
}

impl ProcessIdentity {
    pub fn storage_key(self) -> String {
        format!("{}:{}", self.pid, self.start_time)
    }

    pub fn from_storage_key(value: &str) -> Option<Self> {
        let (pid, start_time) = value.split_once(':')?;
        Some(Self {
            pid: pid.parse().ok()?,
            start_time: start_time.parse().ok()?,
        })
    }
}

#[derive(Clone, Debug)]
pub struct ProcessSnapshot {
    pub identity: ProcessIdentity,
    pub parent_pid: Option<u32>,
    pub tree_depth: usize,
    pub name: String,
    pub command: String,
    pub executable: String,
    pub current_directory: String,
    pub user: String,
    pub cpu_percent: f32,
    pub memory_bytes: u64,
    pub virtual_memory_bytes: u64,
    pub run_time_seconds: u64,
    pub disk_read_bytes_per_second: f64,
    pub disk_write_bytes_per_second: f64,
    pub total_disk_read_bytes: u64,
    pub total_disk_write_bytes: u64,
    pub status: String,
}

#[derive(Clone, Debug)]
pub struct ProcessHistorySample {
    pub sequence: u64,
    pub cpu_percent: f64,
    pub memory_bytes: f64,
}

#[derive(Clone, Debug)]
pub struct PollUpdate {
    pub metrics: MetricSnapshot,
    pub processes: Option<Vec<ProcessSnapshot>>,
    pub connections: Option<Vec<ConnectionSnapshot>>,
}

#[derive(Debug, Default)]
pub struct SystemStats {
    latest: MetricSnapshot,
    history: VecDeque<HistorySample>,
    history_range: HistoryRange,
}

impl SystemStats {
    #[cfg(test)]
    pub fn apply(&mut self, metrics: MetricSnapshot) {
        self.apply_with_history(metrics, true);
    }

    pub fn apply_with_history(&mut self, metrics: MetricSnapshot, capture_history: bool) {
        if !capture_history {
            self.latest = metrics;
            return;
        }
        let capacity = self.history_range.metric_capacity();
        while self.history.len() >= capacity {
            self.history.pop_front();
        }
        self.history.push_back(HistorySample {
            sequence: metrics.sequence,
            cpu_percent: f64::from(metrics.cpu_percent),
            download_bytes_per_second: metrics.download_bytes_per_second,
            upload_bytes_per_second: metrics.upload_bytes_per_second,
            disk_read_bytes_per_second: metrics.disk_read_bytes_per_second,
            disk_write_bytes_per_second: metrics.disk_write_bytes_per_second,
            cpu_pressure_avg10: metrics.pressure.cpu.headline_avg10().unwrap_or(0.0),
            memory_pressure_avg10: metrics.pressure.memory.headline_avg10().unwrap_or(0.0),
            io_pressure_avg10: metrics.pressure.io.headline_avg10().unwrap_or(0.0),
        });
        self.latest = metrics;
    }

    pub fn latest(&self) -> &MetricSnapshot {
        &self.latest
    }

    pub fn history(&self) -> &VecDeque<HistorySample> {
        &self.history
    }

    pub fn history_range(&self) -> HistoryRange {
        self.history_range
    }

    pub fn set_history_range(&mut self, range: HistoryRange) {
        self.history_range = range;
        let capacity = range.metric_capacity();
        while self.history.len() > capacity {
            self.history.pop_front();
        }
    }
}

/// Owns sysinfo's mutable samplers and is intended to live on GPUI's background executor.
pub struct SystemCollector {
    system: System,
    networks: Networks,
    disks: Disks,
    components: Components,
    gpus: Vec<GpuSnapshot>,
    pressure: PsiCollector,
    users: Users,
    sequence: u64,
    last_sample: Instant,
    last_process_sample: Instant,
}

impl SystemCollector {
    pub fn new() -> Self {
        let mut system = System::new_all();
        system.refresh_cpu_usage();
        let mut networks = Networks::new_with_refreshed_list();
        networks.refresh(true);
        let disks = Disks::new_with_refreshed_list();
        let components = Components::new_with_refreshed_list();
        let now = Instant::now();
        Self {
            system,
            networks,
            disks,
            components,
            gpus: Vec::new(),
            pressure: PsiCollector::new(),
            users: Users::new_with_refreshed_list(),
            sequence: 0,
            last_sample: now,
            last_process_sample: now,
        }
    }

    pub fn poll(&mut self) -> PollUpdate {
        let now = Instant::now();
        let elapsed = now.duration_since(self.last_sample).as_secs_f64();
        self.last_sample = now;

        self.system.refresh_cpu_usage();
        self.system.refresh_memory();
        self.networks.refresh(true);
        self.disks.refresh(true);
        self.components.refresh(true);

        self.sequence += 1;
        let (processes, connections) = if self.sequence % 2 == 1 {
            self.gpus = collect_gpus();
            let process_elapsed = now
                .saturating_duration_since(self.last_process_sample)
                .as_secs_f64();
            self.last_process_sample = now;
            self.system.refresh_processes_specifics(
                ProcessesToUpdate::All,
                true,
                ProcessRefreshKind::nothing()
                    .with_cpu()
                    .with_memory()
                    .with_disk_usage()
                    .with_user(UpdateKind::OnlyIfNotSet)
                    .with_cmd(UpdateKind::OnlyIfNotSet)
                    .with_exe(UpdateKind::OnlyIfNotSet)
                    .with_cwd(UpdateKind::OnlyIfNotSet)
                    .without_tasks(),
            );
            let processes = self.collect_processes(process_elapsed);
            let connections = (self.sequence % 4 == 1).then(|| collect_connections(&processes));
            (Some(processes), connections)
        } else {
            (None, None)
        };

        let (received, transmitted) = self
            .networks
            .iter()
            .filter(|(name, data)| {
                is_non_loopback_interface(
                    name,
                    &data
                        .ip_networks()
                        .iter()
                        .map(|ip| ip.addr)
                        .collect::<Vec<_>>(),
                )
            })
            .fold((0_u64, 0_u64), |(received, transmitted), (_, data)| {
                (
                    received.saturating_add(data.received()),
                    transmitted.saturating_add(data.transmitted()),
                )
            });

        let disks = self
            .disks
            .list()
            .iter()
            .map(|disk| {
                let usage = disk.usage();
                DiskSnapshot {
                    name: disk.name().to_string_lossy().into_owned(),
                    mount_point: disk.mount_point().to_string_lossy().into_owned(),
                    file_system: disk.file_system().to_string_lossy().into_owned(),
                    total_bytes: disk.total_space(),
                    available_bytes: disk.available_space(),
                    read_bytes_per_second: rate_per_second(usage.read_bytes, elapsed),
                    write_bytes_per_second: rate_per_second(usage.written_bytes, elapsed),
                }
            })
            .collect::<Vec<_>>();
        let disk_read_bytes_per_second = disks.iter().map(|disk| disk.read_bytes_per_second).sum();
        let disk_write_bytes_per_second =
            disks.iter().map(|disk| disk.write_bytes_per_second).sum();
        let temperatures = self
            .components
            .list()
            .iter()
            .filter_map(|component| {
                let celsius = component.temperature()?;
                if !celsius.is_finite() {
                    return None;
                }
                Some(TemperatureSnapshot {
                    label: component.label().to_owned(),
                    celsius,
                    critical_celsius: component.critical().filter(|value| value.is_finite()),
                })
            })
            .collect();
        let pressure = self.pressure.collect();

        PollUpdate {
            metrics: MetricSnapshot {
                sequence: self.sequence,
                cpu_percent: self.system.global_cpu_usage(),
                per_core_percent: self
                    .system
                    .cpus()
                    .iter()
                    .map(|cpu| cpu.cpu_usage())
                    .collect(),
                memory_used: self.system.used_memory(),
                memory_total: self.system.total_memory(),
                swap_used: self.system.used_swap(),
                swap_total: self.system.total_swap(),
                download_bytes_per_second: rate_per_second(received, elapsed),
                upload_bytes_per_second: rate_per_second(transmitted, elapsed),
                disk_read_bytes_per_second,
                disk_write_bytes_per_second,
                disks,
                temperatures,
                gpus: self.gpus.clone(),
                pressure,
            },
            processes,
            connections,
        }
    }

    fn collect_processes(&self, elapsed: f64) -> Vec<ProcessSnapshot> {
        self.system
            .processes()
            .iter()
            .map(|(pid, process)| {
                let disk_usage = process.disk_usage();
                ProcessSnapshot {
                    identity: ProcessIdentity {
                        pid: pid.as_u32(),
                        start_time: process.start_time(),
                    },
                    parent_pid: process.parent().map(|pid| pid.as_u32()),
                    tree_depth: 0,
                    name: process.name().to_string_lossy().into_owned(),
                    command: process
                        .cmd()
                        .iter()
                        .map(|part| part.to_string_lossy().into_owned())
                        .collect::<Vec<_>>()
                        .join(" "),
                    executable: process
                        .exe()
                        .map(|path| path.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    current_directory: process
                        .cwd()
                        .map(|path| path.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    user: process
                        .user_id()
                        .and_then(|id| self.users.get_user_by_id(id))
                        .map(|user| user.name().to_owned())
                        .unwrap_or_else(|| "Unknown".to_owned()),
                    cpu_percent: process.cpu_usage(),
                    memory_bytes: process.memory(),
                    virtual_memory_bytes: process.virtual_memory(),
                    run_time_seconds: process.run_time(),
                    disk_read_bytes_per_second: rate_per_second(disk_usage.read_bytes, elapsed),
                    disk_write_bytes_per_second: rate_per_second(disk_usage.written_bytes, elapsed),
                    total_disk_read_bytes: disk_usage.total_read_bytes,
                    total_disk_write_bytes: disk_usage.total_written_bytes,
                    status: format_process_status(process.status()).to_owned(),
                }
            })
            .collect()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SortColumn {
    Pid,
    Name,
    User,
    #[default]
    Cpu,
    Memory,
    DiskRead,
    DiskWrite,
    Uptime,
    Status,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SortDirection {
    Ascending,
    #[default]
    Descending,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProcessViewMode {
    #[default]
    Flat,
    Tree,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProcessLifecycle {
    #[default]
    Live,
    Started,
    Exited,
}

#[derive(Debug)]
struct ExitedProcess {
    snapshot: ProcessSnapshot,
    exited_at: Instant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NumericOperator {
    Greater,
    GreaterOrEqual,
    Less,
    LessOrEqual,
    Equal,
}

impl NumericOperator {
    fn matches(self, actual: f64, expected: f64) -> bool {
        match self {
            Self::Greater => actual > expected,
            Self::GreaterOrEqual => actual >= expected,
            Self::Less => actual < expected,
            Self::LessOrEqual => actual <= expected,
            Self::Equal => (actual - expected).abs() < 0.000_1,
        }
    }
}

#[derive(Clone, Debug)]
enum ProcessPredicate {
    Text(String),
    Name(String),
    User(String),
    Status(String),
    Command(String),
    Pid(u32),
    Cpu(NumericOperator, f64),
    RamMegabytes(NumericOperator, f64),
}

#[derive(Clone, Debug, Default)]
struct ProcessQuery {
    predicates: Vec<ProcessPredicate>,
}

impl ProcessQuery {
    fn parse(raw: &str) -> Self {
        let predicates = raw
            .split_whitespace()
            .map(|token| {
                let lowered = token.to_lowercase();
                if let Some((field, value)) = lowered.split_once(':') {
                    let predicate = match field {
                        "name" if !value.is_empty() => ProcessPredicate::Name(value.to_owned()),
                        "user" if !value.is_empty() => ProcessPredicate::User(value.to_owned()),
                        "status" if !value.is_empty() => ProcessPredicate::Status(value.to_owned()),
                        "cmd" | "command" if !value.is_empty() => {
                            ProcessPredicate::Command(value.to_owned())
                        }
                        "pid" => value
                            .parse()
                            .map(ProcessPredicate::Pid)
                            .unwrap_or_else(|_| ProcessPredicate::Text(lowered.clone())),
                        _ => ProcessPredicate::Text(lowered.clone()),
                    };
                    return predicate;
                }

                if let Some((field, operator, value)) = split_numeric_predicate(&lowered) {
                    let number = value
                        .trim_end_matches('%')
                        .trim_end_matches("mb")
                        .parse::<f64>();
                    if let Ok(number) = number {
                        return match field {
                            "cpu" => ProcessPredicate::Cpu(operator, number),
                            "ram" | "mem" | "memory" => {
                                ProcessPredicate::RamMegabytes(operator, number)
                            }
                            "pid" if operator == NumericOperator::Equal => value
                                .parse()
                                .map(ProcessPredicate::Pid)
                                .unwrap_or_else(|_| ProcessPredicate::Text(lowered.clone())),
                            _ => ProcessPredicate::Text(lowered.clone()),
                        };
                    }
                }
                ProcessPredicate::Text(lowered)
            })
            .collect();
        Self { predicates }
    }

    fn matches(&self, process: &ProcessSnapshot) -> bool {
        self.predicates.iter().all(|predicate| match predicate {
            ProcessPredicate::Text(value) | ProcessPredicate::Name(value) => {
                process.name.to_lowercase().contains(value)
            }
            ProcessPredicate::User(value) => process.user.to_lowercase().contains(value),
            ProcessPredicate::Status(value) => process.status.to_lowercase().contains(value),
            ProcessPredicate::Command(value) => process.command.to_lowercase().contains(value),
            ProcessPredicate::Pid(pid) => process.identity.pid == *pid,
            ProcessPredicate::Cpu(operator, value) => {
                operator.matches(f64::from(process.cpu_percent), *value)
            }
            ProcessPredicate::RamMegabytes(operator, value) => {
                operator.matches(process.memory_bytes as f64 / 1_000_000.0, *value)
            }
        })
    }
}

fn split_numeric_predicate(value: &str) -> Option<(&str, NumericOperator, &str)> {
    for (symbol, operator) in [
        (">=", NumericOperator::GreaterOrEqual),
        ("<=", NumericOperator::LessOrEqual),
        (">", NumericOperator::Greater),
        ("<", NumericOperator::Less),
        ("=", NumericOperator::Equal),
    ] {
        if let Some((field, value)) = value.split_once(symbol)
            && !field.is_empty()
            && !value.is_empty()
        {
            return Some((field, operator, value));
        }
    }
    None
}

#[derive(Clone, Debug)]
pub struct InlineFeedback {
    pub message: String,
    pub is_error: bool,
}

#[derive(Debug)]
pub struct ProcessList {
    source: Vec<ProcessSnapshot>,
    visible: Vec<ProcessSnapshot>,
    query: String,
    parsed_query: ProcessQuery,
    sort_column: SortColumn,
    sort_direction: SortDirection,
    view_mode: ProcessViewMode,
    pending_termination: HashMap<ProcessIdentity, Instant>,
    history: HashMap<ProcessIdentity, VecDeque<ProcessHistorySample>>,
    history_capacity: usize,
    favorites: HashSet<ProcessIdentity>,
    started_at: HashMap<ProcessIdentity, Instant>,
    recently_exited: HashMap<ProcessIdentity, ExitedProcess>,
    refresh_sequence: u64,
    feedback: Option<InlineFeedback>,
    own_pid: u32,
    has_loaded: bool,
}

impl Default for ProcessList {
    fn default() -> Self {
        Self::new(std::process::id())
    }
}

impl ProcessList {
    pub fn new(own_pid: u32) -> Self {
        Self {
            source: Vec::new(),
            visible: Vec::new(),
            query: String::new(),
            parsed_query: ProcessQuery::default(),
            sort_column: SortColumn::Cpu,
            sort_direction: SortDirection::Descending,
            view_mode: ProcessViewMode::Flat,
            pending_termination: HashMap::new(),
            history: HashMap::new(),
            history_capacity: HistoryRange::default().process_capacity(),
            favorites: HashSet::new(),
            started_at: HashMap::new(),
            recently_exited: HashMap::new(),
            refresh_sequence: 0,
            feedback: None,
            own_pid,
            has_loaded: false,
        }
    }

    #[cfg(test)]
    pub fn replace(&mut self, processes: Vec<ProcessSnapshot>, now: Instant) {
        self.replace_with_history(processes, now, true);
    }

    pub fn replace_with_history(
        &mut self,
        mut processes: Vec<ProcessSnapshot>,
        now: Instant,
        capture_history: bool,
    ) {
        let was_loaded = self.has_loaded;
        let previous = self
            .source
            .iter()
            .map(|process| (process.identity, process.clone()))
            .collect::<HashMap<_, _>>();
        let incoming = processes
            .iter()
            .map(|process| process.identity)
            .collect::<HashSet<_>>();

        if was_loaded {
            for (identity, snapshot) in previous
                .iter()
                .filter(|(identity, _)| !incoming.contains(identity))
            {
                let mut snapshot = snapshot.clone();
                snapshot.status = "Exited".to_owned();
                snapshot.cpu_percent = 0.0;
                snapshot.disk_read_bytes_per_second = 0.0;
                snapshot.disk_write_bytes_per_second = 0.0;
                self.recently_exited.insert(
                    *identity,
                    ExitedProcess {
                        snapshot,
                        exited_at: now,
                    },
                );
            }
            for process in &processes {
                if !previous.contains_key(&process.identity) {
                    self.started_at.insert(process.identity, now);
                }
            }
        }

        for process in &processes {
            self.recently_exited.remove(&process.identity);
        }
        self.started_at.retain(|identity, started_at| {
            incoming.contains(identity)
                && now.saturating_duration_since(*started_at) < PROCESS_LIFECYCLE_HIGHLIGHT
        });
        self.recently_exited.retain(|_, exited| {
            now.saturating_duration_since(exited.exited_at) < PROCESS_LIFECYCLE_HIGHLIGHT
        });
        for process in &mut processes {
            process.tree_depth = 0;
        }
        self.source = processes;
        self.has_loaded = true;
        if capture_history {
            self.refresh_sequence += 1;
            for process in &self.source {
                let history = self.history.entry(process.identity).or_default();
                while history.len() >= self.history_capacity {
                    history.pop_front();
                }
                history.push_back(ProcessHistorySample {
                    sequence: self.refresh_sequence,
                    cpu_percent: f64::from(process.cpu_percent),
                    memory_bytes: process.memory_bytes as f64,
                });
            }
        }
        self.history.retain(|identity, _| {
            self.source
                .iter()
                .any(|process| process.identity == *identity)
        });
        self.pending_termination.retain(|identity, _| {
            self.source
                .iter()
                .any(|process| process.identity == *identity)
        });
        self.rebuild_visible();

        if self
            .pending_termination
            .values()
            .any(|requested| now.saturating_duration_since(*requested) >= FORCE_KILL_GRACE)
        {
            self.feedback = Some(InlineFeedback {
                message: "A process ignored SIGTERM. Force Kill is now available.".to_owned(),
                is_error: false,
            });
        }
    }

    pub fn set_query(&mut self, query: impl Into<String>) {
        self.query = query.into().trim().to_owned();
        self.parsed_query = ProcessQuery::parse(&self.query);
        self.rebuild_visible();
    }

    pub fn set_sort(&mut self, column: SortColumn, direction: SortDirection) {
        self.sort_column = column;
        self.sort_direction = direction;
        self.rebuild_visible();
    }

    pub fn set_view_mode(&mut self, mode: ProcessViewMode) {
        self.view_mode = mode;
        self.rebuild_visible();
    }

    pub fn view_mode(&self) -> ProcessViewMode {
        self.view_mode
    }

    pub fn visible(&self) -> &[ProcessSnapshot] {
        &self.visible
    }

    pub fn source(&self) -> &[ProcessSnapshot] {
        &self.source
    }

    pub fn process(&self, identity: ProcessIdentity) -> Option<&ProcessSnapshot> {
        self.source
            .iter()
            .find(|process| process.identity == identity)
    }

    pub fn lifecycle(&self, identity: ProcessIdentity, now: Instant) -> ProcessLifecycle {
        if self.recently_exited.contains_key(&identity) {
            ProcessLifecycle::Exited
        } else if self.started_at.get(&identity).is_some_and(|started_at| {
            now.saturating_duration_since(*started_at) < PROCESS_LIFECYCLE_HIGHLIGHT
        }) {
            ProcessLifecycle::Started
        } else {
            ProcessLifecycle::Live
        }
    }

    pub fn set_favorites(&mut self, favorites: impl IntoIterator<Item = ProcessIdentity>) {
        self.favorites = favorites.into_iter().collect();
        self.rebuild_visible();
    }

    pub fn toggle_favorite(&mut self, identity: ProcessIdentity) -> bool {
        let is_favorite = if self.favorites.remove(&identity) {
            false
        } else {
            self.favorites.insert(identity);
            true
        };
        self.rebuild_visible();
        is_favorite
    }

    pub fn is_favorite(&self, identity: ProcessIdentity) -> bool {
        self.favorites.contains(&identity)
    }

    pub fn favorites(&self) -> &HashSet<ProcessIdentity> {
        &self.favorites
    }

    pub fn history(&self, identity: ProcessIdentity) -> Option<&VecDeque<ProcessHistorySample>> {
        self.history.get(&identity)
    }

    pub fn set_history_range(&mut self, range: HistoryRange) {
        self.history_capacity = range.process_capacity();
        for history in self.history.values_mut() {
            while history.len() > self.history_capacity {
                history.pop_front();
            }
        }
    }

    pub fn total_count(&self) -> usize {
        self.source.len()
    }

    pub fn visible_live_count(&self) -> usize {
        self.visible
            .iter()
            .filter(|process| !self.recently_exited.contains_key(&process.identity))
            .count()
    }

    pub fn visible_exited_count(&self) -> usize {
        self.visible
            .iter()
            .filter(|process| self.recently_exited.contains_key(&process.identity))
            .count()
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    pub fn has_loaded(&self) -> bool {
        self.has_loaded
    }

    pub fn own_pid(&self) -> u32 {
        self.own_pid
    }

    pub fn mark_termination_requested(&mut self, identity: ProcessIdentity, now: Instant) {
        self.pending_termination.insert(identity, now);
        self.feedback = Some(InlineFeedback {
            message: format!("SIGTERM sent to PID {}.", identity.pid),
            is_error: false,
        });
    }

    pub fn mark_force_kill_sent(&mut self, identity: ProcessIdentity) {
        self.pending_termination.remove(&identity);
        self.feedback = Some(InlineFeedback {
            message: format!("SIGKILL sent to PID {}.", identity.pid),
            is_error: false,
        });
    }

    pub fn mark_error(&mut self, error: impl Into<String>) {
        self.feedback = Some(InlineFeedback {
            message: error.into(),
            is_error: true,
        });
    }

    pub fn clear_feedback(&mut self) {
        self.feedback = None;
    }

    pub fn feedback(&self) -> Option<&InlineFeedback> {
        self.feedback.as_ref()
    }

    pub fn is_pending(&self, identity: ProcessIdentity) -> bool {
        self.pending_termination.contains_key(&identity)
    }

    pub fn force_available(&self, identity: ProcessIdentity, now: Instant) -> bool {
        self.pending_termination
            .get(&identity)
            .is_some_and(|requested| now.saturating_duration_since(*requested) >= FORCE_KILL_GRACE)
    }

    fn rebuild_visible(&mut self) {
        let column = self.sort_column;
        let direction = self.sort_direction;
        match self.view_mode {
            ProcessViewMode::Flat => {
                self.visible = self
                    .source
                    .iter()
                    .chain(self.recently_exited.values().map(|exited| &exited.snapshot))
                    .filter(|process| self.parsed_query.matches(process))
                    .cloned()
                    .map(|mut process| {
                        process.tree_depth = 0;
                        process
                    })
                    .collect();
                self.visible.sort_by(|left, right| {
                    self.recently_exited
                        .contains_key(&left.identity)
                        .cmp(&self.recently_exited.contains_key(&right.identity))
                        .then_with(|| {
                            self.favorites
                                .contains(&right.identity)
                                .cmp(&self.favorites.contains(&left.identity))
                        })
                        .then_with(|| compare_processes(left, right, column, direction))
                });
            }
            ProcessViewMode::Tree => {
                self.visible = build_process_tree(
                    &self.source,
                    &self.parsed_query,
                    self.sort_column,
                    self.sort_direction,
                );
                self.visible.extend(
                    self.recently_exited
                        .values()
                        .filter(|exited| self.parsed_query.matches(&exited.snapshot))
                        .map(|exited| exited.snapshot.clone()),
                );
            }
        }
    }
}

fn compare_processes(
    left: &ProcessSnapshot,
    right: &ProcessSnapshot,
    column: SortColumn,
    direction: SortDirection,
) -> Ordering {
    let primary = match column {
        SortColumn::Pid => left.identity.pid.cmp(&right.identity.pid),
        SortColumn::Name => left.name.to_lowercase().cmp(&right.name.to_lowercase()),
        SortColumn::User => left.user.to_lowercase().cmp(&right.user.to_lowercase()),
        SortColumn::Cpu => left.cpu_percent.total_cmp(&right.cpu_percent),
        SortColumn::Memory => left.memory_bytes.cmp(&right.memory_bytes),
        SortColumn::DiskRead => left
            .disk_read_bytes_per_second
            .total_cmp(&right.disk_read_bytes_per_second),
        SortColumn::DiskWrite => left
            .disk_write_bytes_per_second
            .total_cmp(&right.disk_write_bytes_per_second),
        SortColumn::Uptime => left.run_time_seconds.cmp(&right.run_time_seconds),
        SortColumn::Status => left.status.cmp(&right.status),
    };
    let primary = match direction {
        SortDirection::Ascending => primary,
        SortDirection::Descending => primary.reverse(),
    };
    primary.then_with(|| left.identity.pid.cmp(&right.identity.pid))
}

fn build_process_tree(
    processes: &[ProcessSnapshot],
    query: &ProcessQuery,
    column: SortColumn,
    direction: SortDirection,
) -> Vec<ProcessSnapshot> {
    let by_pid = processes
        .iter()
        .map(|process| (process.identity.pid, process))
        .collect::<HashMap<_, _>>();
    let mut included = HashSet::new();
    for process in processes.iter().filter(|process| query.matches(process)) {
        let mut cursor = Some(process.identity.pid);
        let mut chain = HashSet::new();
        while let Some(pid) = cursor {
            if !chain.insert(pid) {
                break;
            }
            included.insert(pid);
            cursor = by_pid.get(&pid).and_then(|process| process.parent_pid);
        }
    }

    let mut children: HashMap<Option<u32>, Vec<u32>> = HashMap::new();
    for pid in &included {
        let parent = by_pid
            .get(pid)
            .and_then(|process| process.parent_pid)
            .filter(|parent| *parent != *pid && included.contains(parent));
        children.entry(parent).or_default().push(*pid);
    }
    for siblings in children.values_mut() {
        siblings.sort_by(|left, right| {
            compare_processes(by_pid[left], by_pid[right], column, direction)
        });
    }

    fn append_subtree(
        pid: u32,
        depth: usize,
        by_pid: &HashMap<u32, &ProcessSnapshot>,
        children: &HashMap<Option<u32>, Vec<u32>>,
        visited: &mut HashSet<u32>,
        output: &mut Vec<ProcessSnapshot>,
    ) {
        if !visited.insert(pid) {
            return;
        }
        if let Some(process) = by_pid.get(&pid) {
            let mut process = (*process).clone();
            process.tree_depth = depth;
            output.push(process);
        }
        if let Some(child_pids) = children.get(&Some(pid)) {
            for child in child_pids {
                append_subtree(*child, depth + 1, by_pid, children, visited, output);
            }
        }
    }

    let mut output = Vec::with_capacity(included.len());
    let mut visited = HashSet::new();
    for root in children.get(&None).into_iter().flatten() {
        append_subtree(*root, 0, &by_pid, &children, &mut visited, &mut output);
    }

    let mut disconnected = included.into_iter().collect::<Vec<_>>();
    disconnected
        .sort_by(|left, right| compare_processes(by_pid[left], by_pid[right], column, direction));
    for pid in disconnected {
        append_subtree(pid, 0, &by_pid, &children, &mut visited, &mut output);
    }
    output
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignalOutcome {
    Sent,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProcessSignalError {
    Missing(u32),
    ReusedPid(u32),
    Unsupported,
    PermissionOrExited(u32),
}

impl fmt::Display for ProcessSignalError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing(pid) => write!(f, "PID {pid} no longer exists."),
            Self::ReusedPid(pid) => write!(
                f,
                "PID {pid} now belongs to a different process; no signal was sent."
            ),
            Self::Unsupported => f.write_str("The requested signal is not supported."),
            Self::PermissionOrExited(pid) => write!(
                f,
                "Could not signal PID {pid}. It may have exited or require elevated permissions."
            ),
        }
    }
}

impl std::error::Error for ProcessSignalError {}

pub fn signal_process(
    identity: ProcessIdentity,
    signal: Signal,
) -> Result<SignalOutcome, ProcessSignalError> {
    let pid = Pid::from_u32(identity.pid);
    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[pid]),
        true,
        ProcessRefreshKind::nothing().without_tasks(),
    );
    let process = system.process(pid);
    validate_signal_target(identity, process.map(|process| process.start_time()))?;
    let process = process.ok_or(ProcessSignalError::Missing(identity.pid))?;
    interpret_signal_result(identity.pid, process.kill_with(signal))
}

fn validate_signal_target(
    identity: ProcessIdentity,
    actual_start_time: Option<u64>,
) -> Result<(), ProcessSignalError> {
    let actual_start_time = actual_start_time.ok_or(ProcessSignalError::Missing(identity.pid))?;
    if actual_start_time != identity.start_time {
        return Err(ProcessSignalError::ReusedPid(identity.pid));
    }
    Ok(())
}

fn interpret_signal_result(
    pid: u32,
    result: Option<bool>,
) -> Result<SignalOutcome, ProcessSignalError> {
    match result {
        None => Err(ProcessSignalError::Unsupported),
        Some(false) => Err(ProcessSignalError::PermissionOrExited(pid)),
        Some(true) => Ok(SignalOutcome::Sent),
    }
}

pub fn percent(used: u64, total: u64) -> f32 {
    if total == 0 {
        0.0
    } else {
        ((used as f64 / total as f64) * 100.0).clamp(0.0, 100.0) as f32
    }
}

pub fn rate_per_second(bytes: u64, elapsed_seconds: f64) -> f64 {
    if !elapsed_seconds.is_finite() || elapsed_seconds <= f64::EPSILON {
        0.0
    } else {
        bytes as f64 / elapsed_seconds
    }
}

pub fn is_non_loopback_interface(name: &str, addresses: &[IpAddr]) -> bool {
    if name == "lo" || name.starts_with("lo:") {
        return false;
    }
    addresses.is_empty() || addresses.iter().any(|address| !address.is_loopback())
}

pub fn format_process_status(status: ProcessStatus) -> &'static str {
    match status {
        ProcessStatus::Idle => "Idle",
        ProcessStatus::Run => "Running",
        ProcessStatus::Sleep => "Sleeping",
        ProcessStatus::Stop => "Stopped",
        ProcessStatus::Zombie => "Zombie",
        ProcessStatus::Tracing => "Tracing",
        ProcessStatus::Dead => "Dead",
        ProcessStatus::Wakekill => "Wakekill",
        ProcessStatus::Waking => "Waking",
        ProcessStatus::Parked => "Parked",
        ProcessStatus::LockBlocked => "Lock blocked",
        ProcessStatus::UninterruptibleDiskSleep => "Disk sleep",
        ProcessStatus::Suspended => "Suspended",
        ProcessStatus::Unknown(_) => "Unknown",
    }
}

pub fn format_decimal_bytes(bytes: f64) -> String {
    const KB: f64 = 1_000.0;
    const MB: f64 = 1_000_000.0;
    const GB: f64 = 1_000_000_000.0;
    if bytes >= GB {
        format!("{:.1} GB", bytes / GB)
    } else if bytes >= MB {
        format!("{:.1} MB", bytes / MB)
    } else if bytes >= KB {
        format!("{:.1} kB", bytes / KB)
    } else {
        format!("{bytes:.0} B")
    }
}

pub fn format_rate(bytes_per_second: f64) -> String {
    format!("{}/s", format_decimal_bytes(bytes_per_second.max(0.0)))
}

pub fn memory_megabytes(bytes: u64) -> f64 {
    bytes as f64 / 1_000_000.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        net::{Ipv4Addr, Ipv6Addr},
        process::{Child, Command},
        thread,
    };

    fn process(pid: u32, name: &str, cpu: f32, memory: u64, status: &str) -> ProcessSnapshot {
        ProcessSnapshot {
            identity: ProcessIdentity {
                pid,
                start_time: u64::from(pid),
            },
            parent_pid: None,
            tree_depth: 0,
            name: name.to_owned(),
            command: name.to_owned(),
            executable: format!("/usr/bin/{name}"),
            current_directory: "/tmp".to_owned(),
            user: "tester".to_owned(),
            cpu_percent: cpu,
            memory_bytes: memory,
            virtual_memory_bytes: memory.saturating_mul(2),
            run_time_seconds: 60,
            disk_read_bytes_per_second: 0.0,
            disk_write_bytes_per_second: 0.0,
            total_disk_read_bytes: 0,
            total_disk_write_bytes: 0,
            status: status.to_owned(),
        }
    }

    fn child_identity(child: &Child) -> ProcessIdentity {
        let pid = Pid::from_u32(child.id());
        let mut system = System::new();
        system.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[pid]),
            true,
            ProcessRefreshKind::nothing().without_tasks(),
        );
        ProcessIdentity {
            pid: child.id(),
            start_time: system.process(pid).unwrap().start_time(),
        }
    }

    #[test]
    fn history_is_bounded_to_sixty_samples() {
        let mut stats = SystemStats::default();
        for sequence in 0..65 {
            stats.apply(MetricSnapshot {
                sequence,
                ..MetricSnapshot::default()
            });
        }
        assert_eq!(
            stats.history().len(),
            HistoryRange::SixtySeconds.metric_capacity()
        );
        assert_eq!(stats.history().front().unwrap().sequence, 5);
        assert_eq!(stats.history().back().unwrap().sequence, 64);
    }

    #[test]
    fn history_starts_empty_and_accepts_its_first_sample() {
        let mut stats = SystemStats::default();
        assert!(stats.history().is_empty());

        stats.apply(MetricSnapshot {
            sequence: 1,
            cpu_percent: 27.5,
            ..MetricSnapshot::default()
        });

        assert_eq!(stats.history().len(), 1);
        assert_eq!(stats.history().front().unwrap().sequence, 1);
        assert_eq!(stats.latest().cpu_percent, 27.5);
    }

    #[test]
    fn history_range_changes_capacity_and_trims_old_samples() {
        let mut stats = SystemStats::default();
        stats.set_history_range(HistoryRange::FiveMinutes);
        for sequence in 0..305 {
            stats.apply(MetricSnapshot {
                sequence,
                ..MetricSnapshot::default()
            });
        }
        assert_eq!(stats.history().len(), 300);
        assert_eq!(stats.history().front().unwrap().sequence, 5);

        stats.set_history_range(HistoryRange::SixtySeconds);
        assert_eq!(stats.history().len(), 60);
        assert_eq!(stats.history().front().unwrap().sequence, 245);
        assert_eq!(stats.history_range(), HistoryRange::SixtySeconds);
    }

    #[test]
    fn paused_history_keeps_live_values_without_appending() {
        let mut stats = SystemStats::default();
        stats.apply(MetricSnapshot {
            sequence: 1,
            cpu_percent: 10.0,
            ..MetricSnapshot::default()
        });
        stats.apply_with_history(
            MetricSnapshot {
                sequence: 2,
                cpu_percent: 80.0,
                ..MetricSnapshot::default()
            },
            false,
        );

        assert_eq!(stats.latest().cpu_percent, 80.0);
        assert_eq!(stats.history().len(), 1);
        assert_eq!(stats.history().back().unwrap().sequence, 1);
    }

    #[test]
    fn percentages_and_rates_handle_empty_or_invalid_inputs() {
        assert_eq!(percent(50, 0), 0.0);
        assert_eq!(percent(75, 100), 75.0);
        assert_eq!(rate_per_second(1_000, 2.0), 500.0);
        assert_eq!(rate_per_second(1_000, 0.0), 0.0);
        assert_eq!(rate_per_second(1_000, f64::NAN), 0.0);

        let metrics = MetricSnapshot {
            swap_used: 512,
            swap_total: 1_024,
            ..MetricSnapshot::default()
        };
        assert_eq!(metrics.swap_percent(), 50.0);
        assert_eq!(MetricSnapshot::default().swap_percent(), 0.0);
    }

    #[test]
    fn interface_filter_excludes_loopback() {
        assert!(!is_non_loopback_interface(
            "lo",
            &[IpAddr::V4(Ipv4Addr::LOCALHOST)]
        ));
        assert!(!is_non_loopback_interface(
            "loopback0",
            &[IpAddr::V6(Ipv6Addr::LOCALHOST)]
        ));
        assert!(is_non_loopback_interface(
            "eth0",
            &[IpAddr::V4(Ipv4Addr::new(192, 168, 1, 4))]
        ));
        assert!(is_non_loopback_interface("wg0", &[]));
    }

    #[test]
    fn process_filter_is_case_insensitive() {
        let mut list = ProcessList::new(999);
        list.replace(
            vec![
                process(1, "Firefox", 4.0, 10, "Sleeping"),
                process(2, "rust-analyzer", 2.0, 20, "Running"),
            ],
            Instant::now(),
        );
        list.set_query("FIRE");
        assert_eq!(list.visible().len(), 1);
        assert_eq!(list.visible()[0].name, "Firefox");
    }

    #[test]
    fn structured_process_query_combines_text_and_fields() {
        let mut list = ProcessList::new(999);
        let mut chrome = process(42, "Chrome Renderer", 211.2, 750_000_000, "Running");
        chrome.user = "Apex".to_owned();
        chrome.command = "chrome --type=renderer".to_owned();
        list.replace(
            vec![
                chrome,
                process(7, "chrome helper", 5.0, 100_000_000, "Sleeping"),
                process(8, "worker", 90.0, 900_000_000, "Running"),
            ],
            Instant::now(),
        );

        list.set_query("chrome cpu>200 ram>=750 status:RUN user:apex cmd:renderer");
        assert_eq!(list.visible().len(), 1);
        assert_eq!(list.visible()[0].identity.pid, 42);

        list.set_query("pid=42 cpu<=211.2 memory<751mb");
        assert_eq!(list.visible().len(), 1);
        assert_eq!(list.visible()[0].identity.pid, 42);

        list.set_query("ram>2000");
        assert!(list.visible().is_empty());
    }

    #[test]
    fn structured_query_in_tree_view_keeps_matching_ancestors() {
        let mut parent = process(1, "supervisor", 1.0, 10, "Sleeping");
        let mut child = process(2, "worker", 75.0, 10, "Running");
        child.parent_pid = Some(parent.identity.pid);
        parent.user = "root".to_owned();
        let mut list = ProcessList::new(999);
        list.replace(vec![parent, child], Instant::now());
        list.set_view_mode(ProcessViewMode::Tree);
        list.set_query("cpu>50 status:running");

        assert_eq!(
            list.visible()
                .iter()
                .map(|process| process.identity.pid)
                .collect::<Vec<_>>(),
            vec![1, 2]
        );
    }

    #[test]
    fn favorite_processes_are_pinned_in_flat_view() {
        let mut list = ProcessList::new(999);
        list.replace(
            vec![
                process(1, "busy", 90.0, 10, "Running"),
                process(2, "favorite", 1.0, 10, "Sleeping"),
            ],
            Instant::now(),
        );
        let identity = ProcessIdentity {
            pid: 2,
            start_time: 2,
        };
        assert!(list.toggle_favorite(identity));
        assert_eq!(list.visible()[0].identity, identity);
        assert!(list.is_favorite(identity));
        assert!(!list.toggle_favorite(identity));
        assert_eq!(list.visible()[0].identity.pid, 1);
    }

    #[test]
    fn favorite_identity_storage_rejects_reused_or_malformed_keys() {
        let identity = ProcessIdentity {
            pid: 42,
            start_time: 123_456,
        };
        assert_eq!(
            ProcessIdentity::from_storage_key(&identity.storage_key()),
            Some(identity)
        );
        assert_eq!(ProcessIdentity::from_storage_key("42"), None);
        assert_eq!(ProcessIdentity::from_storage_key("x:1"), None);
    }

    #[test]
    fn lifecycle_highlights_changes_without_flashing_initial_rows() {
        let now = Instant::now();
        let mut list = ProcessList::new(999);
        let original = process(7, "original", 1.0, 10, "Running");
        let original_identity = original.identity;
        list.replace(vec![original.clone()], now);
        assert_eq!(
            list.lifecycle(original_identity, now),
            ProcessLifecycle::Live
        );

        let newcomer = process(8, "newcomer", 2.0, 20, "Running");
        let newcomer_identity = newcomer.identity;
        list.replace(vec![original, newcomer], now + Duration::from_secs(1));
        assert_eq!(
            list.lifecycle(newcomer_identity, now + Duration::from_secs(1)),
            ProcessLifecycle::Started
        );

        list.replace(Vec::new(), now + Duration::from_secs(2));
        assert_eq!(
            list.lifecycle(original_identity, now + Duration::from_secs(2)),
            ProcessLifecycle::Exited
        );
        assert!(
            list.visible()
                .iter()
                .any(|process| process.identity == original_identity && process.status == "Exited")
        );

        list.replace(
            Vec::new(),
            now + PROCESS_LIFECYCLE_HIGHLIGHT + Duration::from_secs(3),
        );
        assert!(list.visible().is_empty());
    }

    #[test]
    fn lifecycle_distinguishes_pid_reuse() {
        let now = Instant::now();
        let mut list = ProcessList::new(999);
        let old = process(7, "old", 1.0, 10, "Running");
        let old_identity = old.identity;
        list.replace(vec![old], now);

        let mut reused = process(7, "reused", 1.0, 10, "Running");
        reused.identity.start_time += 100;
        let reused_identity = reused.identity;
        list.replace(vec![reused], now + Duration::from_secs(1));

        assert_eq!(
            list.lifecycle(old_identity, now + Duration::from_secs(1)),
            ProcessLifecycle::Exited
        );
        assert_eq!(
            list.lifecycle(reused_identity, now + Duration::from_secs(1)),
            ProcessLifecycle::Started
        );
        assert_eq!(list.visible().len(), 2);
    }

    #[test]
    fn process_history_is_bounded_and_removed_when_process_exits() {
        let mut list = ProcessList::new(999);
        for sample in 0..65 {
            list.replace(
                vec![process(7, "worker", sample as f32, sample, "Running")],
                Instant::now(),
            );
        }
        let identity = ProcessIdentity {
            pid: 7,
            start_time: 7,
        };
        let history = list.history(identity).unwrap();
        assert_eq!(history.len(), HistoryRange::SixtySeconds.process_capacity());
        assert_eq!(history.front().unwrap().sequence, 36);
        assert_eq!(history.back().unwrap().cpu_percent, 64.0);

        list.replace(Vec::new(), Instant::now());
        assert!(list.history(identity).is_none());
        assert!(list.process(identity).is_none());
    }

    #[test]
    fn process_history_tracks_selected_time_range() {
        let mut list = ProcessList::new(999);
        list.set_history_range(HistoryRange::FiveMinutes);
        for sample in 0..160 {
            list.replace(
                vec![process(7, "worker", sample as f32, sample, "Running")],
                Instant::now(),
            );
        }
        let identity = ProcessIdentity {
            pid: 7,
            start_time: 7,
        };
        assert_eq!(list.history(identity).unwrap().len(), 150);

        list.set_history_range(HistoryRange::SixtySeconds);
        assert_eq!(list.history(identity).unwrap().len(), 30);
    }

    #[test]
    fn paused_process_history_still_refreshes_live_rows() {
        let mut list = ProcessList::new(999);
        list.replace(
            vec![process(7, "worker", 10.0, 100, "Running")],
            Instant::now(),
        );
        list.replace_with_history(
            vec![process(7, "worker", 90.0, 900, "Running")],
            Instant::now(),
            false,
        );
        let identity = ProcessIdentity {
            pid: 7,
            start_time: 7,
        };
        assert_eq!(list.process(identity).unwrap().cpu_percent, 90.0);
        assert_eq!(list.history(identity).unwrap().len(), 1);
        assert_eq!(list.history(identity).unwrap()[0].cpu_percent, 10.0);
    }

    #[test]
    fn every_column_sorts_in_both_directions_with_pid_tie_breaking() {
        let mut rows = vec![
            process(3, "beta", 200.0, 20, "Sleeping"),
            process(1, "alpha", 10.0, 30, "Running"),
            process(2, "alpha", 10.0, 10, "Running"),
        ];
        for row in &mut rows {
            row.user = match row.identity.pid {
                1 => "alpha",
                2 => "middle",
                _ => "zeta",
            }
            .to_owned();
            row.disk_read_bytes_per_second = f64::from(row.identity.pid);
            row.disk_write_bytes_per_second = f64::from(4 - row.identity.pid);
            row.run_time_seconds = u64::from(row.identity.pid) * 10;
        }
        let mut list = ProcessList::new(999);
        list.replace(rows, Instant::now());

        let expectations = [
            (SortColumn::Pid, vec![1, 2, 3], vec![3, 2, 1]),
            (SortColumn::Name, vec![1, 2, 3], vec![3, 1, 2]),
            (SortColumn::User, vec![1, 2, 3], vec![3, 2, 1]),
            (SortColumn::Cpu, vec![1, 2, 3], vec![3, 1, 2]),
            (SortColumn::Memory, vec![2, 3, 1], vec![1, 3, 2]),
            (SortColumn::DiskRead, vec![1, 2, 3], vec![3, 2, 1]),
            (SortColumn::DiskWrite, vec![3, 2, 1], vec![1, 2, 3]),
            (SortColumn::Uptime, vec![1, 2, 3], vec![3, 2, 1]),
            (SortColumn::Status, vec![1, 2, 3], vec![3, 1, 2]),
        ];
        for (column, ascending, descending) in expectations {
            list.set_sort(column, SortDirection::Ascending);
            assert_eq!(
                list.visible()
                    .iter()
                    .map(|process| process.identity.pid)
                    .collect::<Vec<_>>(),
                ascending
            );
            list.set_sort(column, SortDirection::Descending);
            assert_eq!(
                list.visible()
                    .iter()
                    .map(|process| process.identity.pid)
                    .collect::<Vec<_>>(),
                descending
            );
        }
        assert_eq!(list.source[0].cpu_percent, 200.0);
    }

    #[test]
    fn tree_view_preserves_hierarchy_and_sorts_siblings() {
        let root = process(1, "init", 1.0, 10, "Sleeping");
        let mut busy_child = process(2, "busy", 9.0, 20, "Running");
        busy_child.parent_pid = Some(1);
        let mut quiet_child = process(3, "quiet", 2.0, 30, "Sleeping");
        quiet_child.parent_pid = Some(1);
        let mut leaf = process(4, "leaf", 4.0, 40, "Running");
        leaf.parent_pid = Some(2);

        let mut list = ProcessList::new(999);
        list.replace(vec![quiet_child, leaf, root, busy_child], Instant::now());
        list.set_sort(SortColumn::Cpu, SortDirection::Descending);
        list.set_view_mode(ProcessViewMode::Tree);

        assert_eq!(
            list.visible()
                .iter()
                .map(|process| (process.identity.pid, process.tree_depth))
                .collect::<Vec<_>>(),
            vec![(1, 0), (2, 1), (4, 2), (3, 1)]
        );
    }

    #[test]
    fn tree_filter_keeps_matching_process_ancestors() {
        let root = process(1, "init", 1.0, 10, "Sleeping");
        let mut child = process(2, "shell", 2.0, 20, "Sleeping");
        child.parent_pid = Some(1);
        let mut leaf = process(3, "MyWorker", 3.0, 30, "Running");
        leaf.parent_pid = Some(2);
        let unrelated = process(9, "other", 9.0, 90, "Running");
        let mut list = ProcessList::new(999);
        list.replace(vec![root, child, leaf, unrelated], Instant::now());
        list.set_view_mode(ProcessViewMode::Tree);
        list.set_query("WORK");

        assert_eq!(
            list.visible()
                .iter()
                .map(|process| process.identity.pid)
                .collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
    }

    #[test]
    fn tree_view_handles_parent_cycles_without_duplicates() {
        let mut first = process(1, "first", 1.0, 10, "Running");
        first.parent_pid = Some(2);
        let mut second = process(2, "second", 2.0, 20, "Running");
        second.parent_pid = Some(1);
        let mut list = ProcessList::new(999);
        list.replace(vec![first, second], Instant::now());
        list.set_view_mode(ProcessViewMode::Tree);

        let pids = list
            .visible()
            .iter()
            .map(|process| process.identity.pid)
            .collect::<HashSet<_>>();
        assert_eq!(pids, HashSet::from([1, 2]));
        assert_eq!(list.visible().len(), 2);
    }

    #[test]
    fn force_kill_only_appears_after_grace_period() {
        let now = Instant::now();
        let identity = ProcessIdentity {
            pid: 7,
            start_time: 42,
        };
        let mut list = ProcessList::new(999);
        list.mark_termination_requested(identity, now);
        assert!(list.is_pending(identity));
        assert!(!list.force_available(identity, now + Duration::from_secs(2)));
        assert!(list.force_available(identity, now + FORCE_KILL_GRACE));

        list.replace(Vec::new(), now + FORCE_KILL_GRACE);
        assert!(!list.is_pending(identity));
    }

    #[test]
    fn formatting_uses_decimal_units() {
        assert_eq!(format_decimal_bytes(1_500.0), "1.5 kB");
        assert_eq!(format_rate(2_000_000.0), "2.0 MB/s");
        assert_eq!(memory_megabytes(25_000_000), 25.0);
    }

    #[test]
    fn disk_usage_saturates_and_handles_zero_capacity() {
        let disk = DiskSnapshot {
            name: "nvme0n1".to_owned(),
            mount_point: "/".to_owned(),
            file_system: "ext4".to_owned(),
            total_bytes: 1_000,
            available_bytes: 250,
            read_bytes_per_second: rate_per_second(2_000, 2.0),
            write_bytes_per_second: rate_per_second(1_000, 2.0),
        };
        assert_eq!(disk.used_bytes(), 750);
        assert_eq!(disk.used_percent(), 75.0);
        assert_eq!(disk.read_bytes_per_second, 1_000.0);

        let empty = DiskSnapshot {
            total_bytes: 0,
            available_bytes: 1,
            ..disk
        };
        assert_eq!(empty.used_bytes(), 0);
        assert_eq!(empty.used_percent(), 0.0);
    }

    #[test]
    fn process_statuses_have_readable_labels() {
        assert_eq!(format_process_status(ProcessStatus::Run), "Running");
        assert_eq!(format_process_status(ProcessStatus::Sleep), "Sleeping");
        assert_eq!(
            format_process_status(ProcessStatus::UninterruptibleDiskSleep),
            "Disk sleep"
        );
        assert_eq!(format_process_status(ProcessStatus::Unknown(99)), "Unknown");
    }

    #[test]
    fn signal_target_validation_catches_exit_and_pid_reuse() {
        let identity = ProcessIdentity {
            pid: 12,
            start_time: 500,
        };
        assert_eq!(
            validate_signal_target(identity, None),
            Err(ProcessSignalError::Missing(12))
        );
        assert_eq!(
            validate_signal_target(identity, Some(501)),
            Err(ProcessSignalError::ReusedPid(12))
        );
        assert_eq!(validate_signal_target(identity, Some(500)), Ok(()));
    }

    #[test]
    fn signal_results_distinguish_success_unsupported_and_failure() {
        assert_eq!(
            interpret_signal_result(12, Some(true)),
            Ok(SignalOutcome::Sent)
        );
        assert_eq!(
            interpret_signal_result(12, None),
            Err(ProcessSignalError::Unsupported)
        );
        assert_eq!(
            interpret_signal_result(12, Some(false)),
            Err(ProcessSignalError::PermissionOrExited(12))
        );
    }

    #[test]
    fn real_signals_only_target_the_selected_disposable_child() {
        let mut graceful = Command::new("sleep").arg("30").spawn().unwrap();
        let graceful_identity = child_identity(&graceful);
        assert_eq!(
            signal_process(graceful_identity, Signal::Term),
            Ok(SignalOutcome::Sent)
        );
        assert!(!graceful.wait().unwrap().success());

        let mut stubborn = Command::new("sh")
            .args(["-c", "trap '' TERM; exec sleep 30"])
            .spawn()
            .unwrap();
        thread::sleep(Duration::from_millis(100));
        let stubborn_identity = child_identity(&stubborn);
        assert_eq!(
            signal_process(stubborn_identity, Signal::Term),
            Ok(SignalOutcome::Sent)
        );
        thread::sleep(Duration::from_millis(100));
        assert!(stubborn.try_wait().unwrap().is_none());
        assert_eq!(
            signal_process(stubborn_identity, Signal::Kill),
            Ok(SignalOutcome::Sent)
        );
        assert!(!stubborn.wait().unwrap().success());
    }

    #[test]
    fn signal_errors_are_actionable() {
        assert!(
            ProcessSignalError::PermissionOrExited(12)
                .to_string()
                .contains("elevated permissions")
        );
        assert!(
            ProcessSignalError::ReusedPid(12)
                .to_string()
                .contains("different process")
        );
    }
}
