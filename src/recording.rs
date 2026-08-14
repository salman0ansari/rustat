//! Alert evaluation and bounded metric-session recording.
//!
//! This module deliberately has no GPUI or filesystem dependencies. The UI owns
//! scheduling, notifications, file pickers, and the final destination passed to
//! [`SessionRecorder::write_csv`].

use std::{
    collections::VecDeque,
    error::Error,
    fmt,
    io::{self, Write},
};

const ALERT_METRICS: [AlertMetric; 8] = [
    AlertMetric::CpuPercent,
    AlertMetric::MemoryPercent,
    AlertMetric::SwapPercent,
    AlertMetric::DiskUsedPercent,
    AlertMetric::HottestTemperature,
    AlertMetric::PsiCpuAvg10,
    AlertMetric::PsiMemoryAvg10,
    AlertMetric::PsiIoAvg10,
];

/// One dashboard-wide sample suitable for alerting and session recording.
///
/// Byte totals are retained for useful exports while percentages are calculated
/// here so callers do not need to duplicate zero-total handling. Optional fields
/// represent metrics that are unavailable on the current machine.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RecordedSample {
    pub timestamp_millis: u64,
    pub sequence: u64,
    pub cpu_percent: f64,
    pub memory_used_bytes: u64,
    pub memory_total_bytes: u64,
    pub swap_used_bytes: u64,
    pub swap_total_bytes: u64,
    pub disk_used_percent: Option<f64>,
    pub download_bytes_per_second: f64,
    pub upload_bytes_per_second: f64,
    pub disk_read_bytes_per_second: f64,
    pub disk_write_bytes_per_second: f64,
    pub hottest_temperature_celsius: Option<f64>,
    pub psi_cpu_avg10: Option<f64>,
    pub psi_memory_avg10: Option<f64>,
    pub psi_io_avg10: Option<f64>,
}

impl RecordedSample {
    #[must_use]
    pub fn memory_percent(&self) -> Option<f64> {
        percentage(self.memory_used_bytes, self.memory_total_bytes)
    }

    #[must_use]
    pub fn swap_percent(&self) -> Option<f64> {
        percentage(self.swap_used_bytes, self.swap_total_bytes)
    }

    #[must_use]
    pub fn alert_value(&self, metric: AlertMetric) -> Option<f64> {
        let value = match metric {
            AlertMetric::CpuPercent => Some(self.cpu_percent),
            AlertMetric::MemoryPercent => self.memory_percent(),
            AlertMetric::SwapPercent => self.swap_percent(),
            AlertMetric::DiskUsedPercent => self.disk_used_percent,
            AlertMetric::HottestTemperature => self.hottest_temperature_celsius,
            AlertMetric::PsiCpuAvg10 => self.psi_cpu_avg10,
            AlertMetric::PsiMemoryAvg10 => self.psi_memory_avg10,
            AlertMetric::PsiIoAvg10 => self.psi_io_avg10,
        };
        value.filter(|value| value.is_finite())
    }
}

fn percentage(used: u64, total: u64) -> Option<f64> {
    (total != 0).then(|| used as f64 / total as f64 * 100.0)
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum AlertMetric {
    CpuPercent,
    MemoryPercent,
    SwapPercent,
    DiskUsedPercent,
    HottestTemperature,
    PsiCpuAvg10,
    PsiMemoryAvg10,
    PsiIoAvg10,
}

impl AlertMetric {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::CpuPercent => "CPU",
            Self::MemoryPercent => "Memory",
            Self::SwapPercent => "Swap",
            Self::DiskUsedPercent => "Disk used",
            Self::HottestTemperature => "Temperature",
            Self::PsiCpuAvg10 => "CPU pressure",
            Self::PsiMemoryAvg10 => "Memory pressure",
            Self::PsiIoAvg10 => "I/O pressure",
        }
    }

    #[must_use]
    pub const fn unit(self) -> &'static str {
        match self {
            Self::HottestTemperature => "°C",
            _ => "%",
        }
    }

    const fn index(self) -> usize {
        match self {
            Self::CpuPercent => 0,
            Self::MemoryPercent => 1,
            Self::SwapPercent => 2,
            Self::DiskUsedPercent => 3,
            Self::HottestTemperature => 4,
            Self::PsiCpuAvg10 => 5,
            Self::PsiMemoryAvg10 => 6,
            Self::PsiIoAvg10 => 7,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AlertSeverity {
    Warning,
    Critical,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AlertEventKind {
    Triggered,
    Escalated,
    Deescalated,
    Recovered,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AlertEvent {
    pub timestamp_millis: u64,
    pub metric: AlertMetric,
    /// The entered severity, or the severity being left for `Recovered`.
    pub severity: AlertSeverity,
    pub kind: AlertEventKind,
    pub value: f64,
    pub threshold: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MetricThreshold {
    warning: Option<f64>,
    critical: Option<f64>,
    hysteresis: f64,
}

impl MetricThreshold {
    pub const DISABLED: Self = Self {
        warning: None,
        critical: None,
        hysteresis: 0.0,
    };

    pub fn new(
        warning: Option<f64>,
        critical: Option<f64>,
        hysteresis: f64,
    ) -> Result<Self, ThresholdError> {
        for value in [warning, critical].into_iter().flatten() {
            if !value.is_finite() || value < 0.0 {
                return Err(ThresholdError::InvalidValue);
            }
        }
        if !hysteresis.is_finite() || hysteresis < 0.0 {
            return Err(ThresholdError::InvalidHysteresis);
        }
        if warning
            .zip(critical)
            .is_some_and(|(warning, critical)| warning > critical)
        {
            return Err(ThresholdError::ReversedLevels);
        }
        let lowest = warning.or(critical);
        if lowest.is_some_and(|threshold| hysteresis > threshold) {
            return Err(ThresholdError::HysteresisExceedsThreshold);
        }
        Ok(Self {
            warning,
            critical,
            hysteresis,
        })
    }

    pub fn warning_and_critical(
        warning: f64,
        critical: f64,
        hysteresis: f64,
    ) -> Result<Self, ThresholdError> {
        Self::new(Some(warning), Some(critical), hysteresis)
    }

    #[must_use]
    pub const fn warning_value(self) -> Option<f64> {
        self.warning
    }

    #[must_use]
    pub const fn critical_value(self) -> Option<f64> {
        self.critical
    }

    #[must_use]
    pub const fn hysteresis(self) -> f64 {
        self.hysteresis
    }

    #[must_use]
    pub const fn is_enabled(self) -> bool {
        self.warning.is_some() || self.critical.is_some()
    }
}

impl Default for MetricThreshold {
    fn default() -> Self {
        Self::DISABLED
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ThresholdError {
    InvalidValue,
    InvalidHysteresis,
    ReversedLevels,
    HysteresisExceedsThreshold,
}

impl fmt::Display for ThresholdError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::InvalidValue => "thresholds must be finite and non-negative",
            Self::InvalidHysteresis => "hysteresis must be finite and non-negative",
            Self::ReversedLevels => "the warning threshold cannot exceed the critical threshold",
            Self::HysteresisExceedsThreshold => {
                "hysteresis cannot exceed the lowest enabled threshold"
            }
        };
        formatter.write_str(message)
    }
}

impl Error for ThresholdError {}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct AlertThresholds {
    pub cpu_percent: MetricThreshold,
    pub memory_percent: MetricThreshold,
    pub swap_percent: MetricThreshold,
    pub disk_used_percent: MetricThreshold,
    pub hottest_temperature: MetricThreshold,
    pub psi_cpu_avg10: MetricThreshold,
    pub psi_memory_avg10: MetricThreshold,
    pub psi_io_avg10: MetricThreshold,
}

impl AlertThresholds {
    #[must_use]
    pub const fn get(&self, metric: AlertMetric) -> MetricThreshold {
        match metric {
            AlertMetric::CpuPercent => self.cpu_percent,
            AlertMetric::MemoryPercent => self.memory_percent,
            AlertMetric::SwapPercent => self.swap_percent,
            AlertMetric::DiskUsedPercent => self.disk_used_percent,
            AlertMetric::HottestTemperature => self.hottest_temperature,
            AlertMetric::PsiCpuAvg10 => self.psi_cpu_avg10,
            AlertMetric::PsiMemoryAvg10 => self.psi_memory_avg10,
            AlertMetric::PsiIoAvg10 => self.psi_io_avg10,
        }
    }

    /// Balanced defaults intended for a workstation dashboard.
    #[must_use]
    pub fn recommended() -> Self {
        Self {
            cpu_percent: configured(85.0, 95.0, 3.0),
            memory_percent: configured(80.0, 92.0, 3.0),
            swap_percent: configured(70.0, 90.0, 5.0),
            disk_used_percent: configured(85.0, 95.0, 2.0),
            hottest_temperature: configured(80.0, 95.0, 3.0),
            psi_cpu_avg10: configured(20.0, 40.0, 5.0),
            psi_memory_avg10: configured(5.0, 15.0, 2.0),
            psi_io_avg10: configured(10.0, 25.0, 3.0),
        }
    }

    /// Earlier-warning preset for diagnosing intermittent slowdowns.
    #[must_use]
    pub fn sensitive() -> Self {
        Self {
            cpu_percent: configured(70.0, 90.0, 3.0),
            memory_percent: configured(70.0, 88.0, 3.0),
            swap_percent: configured(50.0, 80.0, 5.0),
            disk_used_percent: configured(75.0, 90.0, 2.0),
            hottest_temperature: configured(70.0, 90.0, 3.0),
            psi_cpu_avg10: configured(10.0, 25.0, 3.0),
            psi_memory_avg10: configured(2.0, 8.0, 1.0),
            psi_io_avg10: configured(5.0, 15.0, 2.0),
        }
    }
}

fn configured(warning: f64, critical: f64, hysteresis: f64) -> MetricThreshold {
    MetricThreshold::warning_and_critical(warning, critical, hysteresis)
        .unwrap_or(MetricThreshold::DISABLED)
}

/// Stateful threshold evaluator which emits only transitions, not one event per tick.
#[derive(Clone, Debug, Default)]
pub struct AlertEvaluator {
    active: [Option<AlertSeverity>; ALERT_METRICS.len()],
}

impl AlertEvaluator {
    #[must_use]
    pub fn evaluate(
        &mut self,
        thresholds: &AlertThresholds,
        sample: &RecordedSample,
    ) -> Vec<AlertEvent> {
        let mut events = Vec::new();
        for metric in ALERT_METRICS {
            let threshold = thresholds.get(metric);
            if !threshold.is_enabled() {
                self.active[metric.index()] = None;
                continue;
            }
            let Some(value) = sample.alert_value(metric) else {
                continue;
            };
            let current = self.active[metric.index()];
            let transition = transition(current, threshold, value);
            if let Some((next, kind, severity, crossed_threshold)) = transition {
                self.active[metric.index()] = next;
                events.push(AlertEvent {
                    timestamp_millis: sample.timestamp_millis,
                    metric,
                    severity,
                    kind,
                    value,
                    threshold: crossed_threshold,
                });
            }
        }
        events
    }

    #[must_use]
    #[cfg(test)]
    fn active_severity(&self, metric: AlertMetric) -> Option<AlertSeverity> {
        self.active[metric.index()]
    }

    pub fn reset(&mut self) {
        self.active = [None; ALERT_METRICS.len()];
    }
}

type Transition = (Option<AlertSeverity>, AlertEventKind, AlertSeverity, f64);

fn transition(
    active: Option<AlertSeverity>,
    threshold: MetricThreshold,
    value: f64,
) -> Option<Transition> {
    match active {
        None => {
            if let Some(critical) = threshold.critical
                && value >= critical
            {
                Some((
                    Some(AlertSeverity::Critical),
                    AlertEventKind::Triggered,
                    AlertSeverity::Critical,
                    critical,
                ))
            } else if let Some(warning) = threshold.warning
                && value >= warning
            {
                Some((
                    Some(AlertSeverity::Warning),
                    AlertEventKind::Triggered,
                    AlertSeverity::Warning,
                    warning,
                ))
            } else {
                None
            }
        }
        Some(AlertSeverity::Warning) => {
            if let Some(critical) = threshold.critical
                && value >= critical
            {
                Some((
                    Some(AlertSeverity::Critical),
                    AlertEventKind::Escalated,
                    AlertSeverity::Critical,
                    critical,
                ))
            } else {
                let warning = threshold.warning?;
                (value < warning - threshold.hysteresis).then_some((
                    None,
                    AlertEventKind::Recovered,
                    AlertSeverity::Warning,
                    warning,
                ))
            }
        }
        Some(AlertSeverity::Critical) => {
            let critical = threshold.critical?;
            if value >= critical - threshold.hysteresis {
                return None;
            }
            if let Some(warning) = threshold.warning
                && value >= warning - threshold.hysteresis
            {
                return Some((
                    Some(AlertSeverity::Warning),
                    AlertEventKind::Deescalated,
                    AlertSeverity::Warning,
                    warning,
                ));
            }
            Some((
                None,
                AlertEventKind::Recovered,
                AlertSeverity::Critical,
                critical,
            ))
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum RecorderState {
    #[default]
    Stopped,
    Recording,
    Paused,
}

/// A bounded recorder. Starting a session clears samples from the prior session.
#[derive(Clone, Debug)]
pub struct SessionRecorder {
    capacity: usize,
    state: RecorderState,
    samples: VecDeque<RecordedSample>,
    dropped_samples: u64,
}

impl SessionRecorder {
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity,
            state: RecorderState::Stopped,
            samples: VecDeque::with_capacity(capacity),
            dropped_samples: 0,
        }
    }

    pub fn start(&mut self) {
        self.samples.clear();
        self.dropped_samples = 0;
        self.state = RecorderState::Recording;
    }

    #[must_use]
    pub fn pause(&mut self) -> bool {
        if self.state != RecorderState::Recording {
            return false;
        }
        self.state = RecorderState::Paused;
        true
    }

    #[must_use]
    pub fn resume(&mut self) -> bool {
        if self.state != RecorderState::Paused {
            return false;
        }
        self.state = RecorderState::Recording;
        true
    }

    #[must_use]
    pub fn stop(&mut self) -> bool {
        if self.state == RecorderState::Stopped {
            return false;
        }
        self.state = RecorderState::Stopped;
        true
    }

    /// Records a sample only while actively recording.
    #[must_use]
    pub fn record(&mut self, sample: RecordedSample) -> bool {
        if self.state != RecorderState::Recording {
            return false;
        }
        if self.capacity == 0 {
            self.dropped_samples = self.dropped_samples.saturating_add(1);
            return true;
        }
        if self.samples.len() == self.capacity {
            self.samples.pop_front();
            self.dropped_samples = self.dropped_samples.saturating_add(1);
        }
        self.samples.push_back(sample);
        true
    }

    #[must_use]
    pub const fn state(&self) -> RecorderState {
        self.state
    }

    #[must_use]
    pub fn samples(&self) -> &VecDeque<RecordedSample> {
        &self.samples
    }

    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.capacity
    }

    #[must_use]
    pub const fn dropped_samples(&self) -> u64 {
        self.dropped_samples
    }

    /// Writes the retained session in stable, spreadsheet-friendly CSV form.
    pub fn write_csv(&self, mut destination: impl Write) -> io::Result<()> {
        writeln!(
            destination,
            "timestamp_ms,sequence,cpu_percent,memory_used_bytes,memory_total_bytes,memory_percent,swap_used_bytes,swap_total_bytes,swap_percent,disk_used_percent,download_bytes_per_second,upload_bytes_per_second,disk_read_bytes_per_second,disk_write_bytes_per_second,hottest_temperature_celsius,psi_cpu_avg10,psi_memory_avg10,psi_io_avg10"
        )?;
        for sample in &self.samples {
            writeln!(
                destination,
                "{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
                sample.timestamp_millis,
                sample.sequence,
                sample.cpu_percent,
                sample.memory_used_bytes,
                sample.memory_total_bytes,
                csv_option(sample.memory_percent()),
                sample.swap_used_bytes,
                sample.swap_total_bytes,
                csv_option(sample.swap_percent()),
                csv_option(sample.disk_used_percent),
                sample.download_bytes_per_second,
                sample.upload_bytes_per_second,
                sample.disk_read_bytes_per_second,
                sample.disk_write_bytes_per_second,
                csv_option(sample.hottest_temperature_celsius),
                csv_option(sample.psi_cpu_avg10),
                csv_option(sample.psi_memory_avg10),
                csv_option(sample.psi_io_avg10),
            )?;
        }
        Ok(())
    }
}

fn csv_option(value: Option<f64>) -> String {
    value.map_or_else(String::new, |value| value.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(cpu_percent: f64) -> RecordedSample {
        RecordedSample {
            timestamp_millis: 42,
            sequence: 7,
            cpu_percent,
            memory_used_bytes: 50,
            memory_total_bytes: 100,
            ..RecordedSample::default()
        }
    }

    fn cpu_thresholds() -> AlertThresholds {
        AlertThresholds {
            cpu_percent: MetricThreshold::warning_and_critical(70.0, 90.0, 5.0).unwrap(),
            ..AlertThresholds::default()
        }
    }

    #[test]
    fn percentages_handle_zero_totals() {
        let mut value = sample(0.0);
        assert_eq!(value.memory_percent(), Some(50.0));
        assert_eq!(value.swap_percent(), None);
        value.memory_total_bytes = 0;
        assert_eq!(value.memory_percent(), None);
    }

    #[test]
    fn threshold_validation_rejects_invalid_ranges() {
        assert_eq!(
            MetricThreshold::new(Some(f64::NAN), None, 0.0),
            Err(ThresholdError::InvalidValue)
        );
        assert_eq!(
            MetricThreshold::warning_and_critical(90.0, 80.0, 5.0),
            Err(ThresholdError::ReversedLevels)
        );
        assert_eq!(
            MetricThreshold::new(Some(5.0), None, 6.0),
            Err(ThresholdError::HysteresisExceedsThreshold)
        );
        assert_eq!(
            MetricThreshold::new(Some(80.0), None, -1.0),
            Err(ThresholdError::InvalidHysteresis)
        );
    }

    #[test]
    fn built_in_profiles_enable_all_metrics_and_sensitive_warns_earlier() {
        let balanced = AlertThresholds::recommended();
        let sensitive = AlertThresholds::sensitive();
        for metric in ALERT_METRICS {
            assert!(balanced.get(metric).is_enabled());
            assert!(sensitive.get(metric).is_enabled());
            assert!(sensitive.get(metric).warning_value() <= balanced.get(metric).warning_value());
        }
    }

    #[test]
    fn evaluator_is_edge_triggered_and_uses_hysteresis() {
        let thresholds = cpu_thresholds();
        let mut evaluator = AlertEvaluator::default();

        assert!(evaluator.evaluate(&thresholds, &sample(69.0)).is_empty());
        let events = evaluator.evaluate(&thresholds, &sample(75.0));
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, AlertEventKind::Triggered);
        assert_eq!(events[0].severity, AlertSeverity::Warning);
        assert!(evaluator.evaluate(&thresholds, &sample(80.0)).is_empty());
        assert!(evaluator.evaluate(&thresholds, &sample(66.0)).is_empty());

        let events = evaluator.evaluate(&thresholds, &sample(64.9));
        assert_eq!(events[0].kind, AlertEventKind::Recovered);
        assert_eq!(evaluator.active_severity(AlertMetric::CpuPercent), None);
    }

    #[test]
    fn evaluator_escalates_and_deescalates() {
        let thresholds = cpu_thresholds();
        let mut evaluator = AlertEvaluator::default();

        assert_eq!(evaluator.evaluate(&thresholds, &sample(75.0)).len(), 1);
        let events = evaluator.evaluate(&thresholds, &sample(95.0));
        assert_eq!(events[0].kind, AlertEventKind::Escalated);
        assert_eq!(events[0].severity, AlertSeverity::Critical);
        assert!(evaluator.evaluate(&thresholds, &sample(86.0)).is_empty());

        let events = evaluator.evaluate(&thresholds, &sample(84.9));
        assert_eq!(events[0].kind, AlertEventKind::Deescalated);
        assert_eq!(events[0].severity, AlertSeverity::Warning);
        let events = evaluator.evaluate(&thresholds, &sample(64.0));
        assert_eq!(events[0].kind, AlertEventKind::Recovered);
    }

    #[test]
    fn unavailable_and_non_finite_metrics_do_not_change_state() {
        let thresholds = AlertThresholds {
            swap_percent: MetricThreshold::new(Some(50.0), None, 5.0).unwrap(),
            cpu_percent: MetricThreshold::new(Some(50.0), None, 5.0).unwrap(),
            ..AlertThresholds::default()
        };
        let mut evaluator = AlertEvaluator::default();
        let mut value = sample(f64::NAN);
        assert!(evaluator.evaluate(&thresholds, &value).is_empty());
        value.cpu_percent = 60.0;
        assert_eq!(evaluator.evaluate(&thresholds, &value).len(), 1);
    }

    #[test]
    fn disabling_a_threshold_silently_rearms_it() {
        let mut evaluator = AlertEvaluator::default();
        let thresholds = cpu_thresholds();
        assert_eq!(evaluator.evaluate(&thresholds, &sample(80.0)).len(), 1);
        assert!(
            evaluator
                .evaluate(&AlertThresholds::default(), &sample(80.0))
                .is_empty()
        );
        assert_eq!(evaluator.active_severity(AlertMetric::CpuPercent), None);
        assert_eq!(evaluator.evaluate(&thresholds, &sample(80.0)).len(), 1);
    }

    #[test]
    fn recorder_respects_pause_resume_and_stop() {
        let mut recorder = SessionRecorder::new(4);
        assert!(!recorder.record(sample(1.0)));
        recorder.start();
        assert!(recorder.record(sample(2.0)));
        assert!(recorder.pause());
        assert!(!recorder.pause());
        assert!(!recorder.record(sample(3.0)));
        assert!(recorder.resume());
        assert!(recorder.record(sample(4.0)));
        assert!(recorder.stop());
        assert!(!recorder.record(sample(5.0)));
        assert_eq!(recorder.samples().len(), 2);
        assert_eq!(recorder.samples()[0].cpu_percent, 2.0);
        assert_eq!(recorder.samples()[1].cpu_percent, 4.0);
    }

    #[test]
    fn recorder_evicts_oldest_samples_and_counts_drops() {
        let mut recorder = SessionRecorder::new(2);
        recorder.start();
        assert!(recorder.record(sample(1.0)));
        assert!(recorder.record(sample(2.0)));
        assert!(recorder.record(sample(3.0)));
        assert_eq!(recorder.samples().len(), 2);
        assert_eq!(recorder.samples()[0].cpu_percent, 2.0);
        assert_eq!(recorder.dropped_samples(), 1);
    }

    #[test]
    fn zero_capacity_recorder_is_well_defined() {
        let mut recorder = SessionRecorder::new(0);
        recorder.start();
        assert!(recorder.record(sample(1.0)));
        assert!(recorder.samples().is_empty());
        assert_eq!(recorder.dropped_samples(), 1);
    }

    #[test]
    fn starting_a_new_session_clears_the_old_one() {
        let mut recorder = SessionRecorder::new(2);
        recorder.start();
        assert!(recorder.record(sample(1.0)));
        assert!(recorder.stop());
        recorder.start();
        assert!(recorder.samples().is_empty());
        assert_eq!(recorder.dropped_samples(), 0);
    }

    #[test]
    fn csv_export_has_stable_columns_and_blanks_for_missing_values() {
        let mut recorder = SessionRecorder::new(2);
        recorder.start();
        assert!(recorder.record(sample(12.5)));
        let mut output = Vec::new();
        recorder.write_csv(&mut output).unwrap();
        let output = String::from_utf8(output).unwrap();
        let mut lines = output.lines();
        let header = lines.next().unwrap();
        let row = lines.next().unwrap();
        assert_eq!(header.split(',').count(), 18);
        assert_eq!(row.split(',').count(), 18);
        assert!(row.starts_with("42,7,12.5,50,100,50,0,0,"));
        assert!(lines.next().is_none());
    }

    #[test]
    fn csv_export_propagates_writer_errors() {
        struct BrokenWriter;

        impl Write for BrokenWriter {
            fn write(&mut self, _buffer: &[u8]) -> io::Result<usize> {
                Err(io::Error::other("broken"))
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let recorder = SessionRecorder::new(1);
        assert!(recorder.write_csv(BrokenWriter).is_err());
    }
}
