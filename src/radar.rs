use crate::state::{MetricSnapshot, ProcessSnapshot, format_decimal_bytes, format_rate};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BottleneckKind {
    #[default]
    Healthy,
    Cpu,
    Memory,
    Io,
    Gpu,
}

impl BottleneckKind {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Healthy => "Clear",
            Self::Cpu => "CPU",
            Self::Memory => "Memory",
            Self::Io => "I/O",
            Self::Gpu => "GPU",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BottleneckSeverity {
    #[default]
    Healthy,
    Elevated,
    Severe,
}

impl BottleneckSeverity {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Healthy => "No sustained bottleneck",
            Self::Elevated => "Elevated contention",
            Self::Severe => "Severe contention",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ResourceScores {
    pub cpu: f64,
    pub memory: f64,
    pub io: f64,
    pub gpu: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct BottleneckReport {
    pub kind: BottleneckKind,
    pub severity: BottleneckSeverity,
    pub score: f64,
    pub confidence: &'static str,
    pub summary: String,
    pub evidence: Vec<String>,
    pub scores: ResourceScores,
}

pub fn evaluate_bottleneck(
    metrics: &MetricSnapshot,
    processes: &[ProcessSnapshot],
) -> BottleneckReport {
    let cpu_pressure = metrics.pressure.cpu.headline_avg10();
    let memory_pressure = metrics.pressure.memory.headline_avg10();
    let io_pressure = metrics.pressure.io.headline_avg10();
    let gpu_utilization = metrics
        .gpus
        .iter()
        .filter_map(|gpu| gpu.utilization_percent)
        .max_by(f32::total_cmp)
        .map(f64::from)
        .unwrap_or(0.0);

    let scores = ResourceScores {
        cpu: utilization_score(f64::from(metrics.cpu_percent), 70.0, 30.0)
            .max(pressure_score(cpu_pressure, 5.0)),
        memory: utilization_score(f64::from(metrics.memory_percent()), 75.0, 20.0)
            .max(utilization_score(
                f64::from(metrics.swap_percent()),
                10.0,
                40.0,
            ))
            .max(pressure_score(memory_pressure, 6.0)),
        io: pressure_score(io_pressure, 5.0),
        gpu: utilization_score(gpu_utilization, 75.0, 25.0),
    };

    let (kind, score) = [
        (BottleneckKind::Cpu, scores.cpu),
        (BottleneckKind::Memory, scores.memory),
        (BottleneckKind::Io, scores.io),
        (BottleneckKind::Gpu, scores.gpu),
    ]
    .into_iter()
    .max_by(|left, right| left.1.total_cmp(&right.1))
    .unwrap_or((BottleneckKind::Healthy, 0.0));
    let severity = if score >= 85.0 {
        BottleneckSeverity::Severe
    } else if score >= 50.0 {
        BottleneckSeverity::Elevated
    } else {
        BottleneckSeverity::Healthy
    };
    let kind = if severity == BottleneckSeverity::Healthy {
        BottleneckKind::Healthy
    } else {
        kind
    };

    let (summary, evidence, confidence) = match kind {
        BottleneckKind::Cpu => cpu_evidence(metrics, processes, cpu_pressure),
        BottleneckKind::Memory => memory_evidence(metrics, processes, memory_pressure),
        BottleneckKind::Io => io_evidence(metrics, processes, io_pressure),
        BottleneckKind::Gpu => gpu_evidence(metrics, gpu_utilization),
        BottleneckKind::Healthy => (
            "No resource is showing sustained contention right now.".to_owned(),
            vec![format!(
                "CPU {:.0}% · memory {:.0}% · highest PSI {:.2}%",
                metrics.cpu_percent,
                metrics.memory_percent(),
                [cpu_pressure, memory_pressure, io_pressure]
                    .into_iter()
                    .flatten()
                    .fold(0.0_f64, f64::max)
            )],
            if cpu_pressure.is_some() || memory_pressure.is_some() || io_pressure.is_some() {
                "High"
            } else {
                "Medium"
            },
        ),
    };

    BottleneckReport {
        kind,
        severity,
        score,
        confidence,
        summary,
        evidence,
        scores,
    }
}

fn utilization_score(value: f64, starts_at: f64, range: f64) -> f64 {
    ((value - starts_at) / range * 100.0).clamp(0.0, 100.0)
}

fn pressure_score(value: Option<f64>, multiplier: f64) -> f64 {
    value
        .unwrap_or(0.0)
        .mul_add(multiplier, 0.0)
        .clamp(0.0, 100.0)
}

fn cpu_evidence(
    metrics: &MetricSnapshot,
    processes: &[ProcessSnapshot],
    pressure: Option<f64>,
) -> (String, Vec<String>, &'static str) {
    let mut evidence = vec![format!("Overall CPU usage is {:.1}%.", metrics.cpu_percent)];
    if let Some(pressure) = pressure {
        evidence.push(format!(
            "CPU PSI shows tasks stalled for {pressure:.2}% of the last 10 seconds."
        ));
    }
    if let Some(process) = processes
        .iter()
        .max_by(|left, right| left.cpu_percent.total_cmp(&right.cpu_percent))
    {
        evidence.push(format!(
            "Top contributor: {} (PID {}) at {:.1}% of one core.",
            process.name, process.identity.pid, process.cpu_percent
        ));
    }
    (
        "Runnable work is competing for CPU time.".to_owned(),
        evidence,
        if pressure.is_some() { "High" } else { "Medium" },
    )
}

fn memory_evidence(
    metrics: &MetricSnapshot,
    processes: &[ProcessSnapshot],
    pressure: Option<f64>,
) -> (String, Vec<String>, &'static str) {
    let mut evidence = vec![format!(
        "Memory is {:.1}% used; swap is {:.1}% used.",
        metrics.memory_percent(),
        metrics.swap_percent()
    )];
    if let Some(pressure) = pressure {
        evidence.push(format!(
            "Memory PSI shows tasks stalled for {pressure:.2}% of the last 10 seconds."
        ));
    }
    if let Some(process) = processes.iter().max_by_key(|process| process.memory_bytes) {
        evidence.push(format!(
            "Top resident set: {} (PID {}) using {}.",
            process.name,
            process.identity.pid,
            format_decimal_bytes(process.memory_bytes as f64)
        ));
    }
    (
        "Memory pressure or swapping is delaying work.".to_owned(),
        evidence,
        if pressure.is_some() { "High" } else { "Medium" },
    )
}

fn io_evidence(
    metrics: &MetricSnapshot,
    processes: &[ProcessSnapshot],
    pressure: Option<f64>,
) -> (String, Vec<String>, &'static str) {
    let mut evidence = vec![format!(
        "Disk throughput is read {} and write {}.",
        format_rate(metrics.disk_read_bytes_per_second),
        format_rate(metrics.disk_write_bytes_per_second)
    )];
    if let Some(pressure) = pressure {
        evidence.push(format!(
            "I/O PSI shows tasks stalled for {pressure:.2}% of the last 10 seconds."
        ));
    }
    if let Some(process) = processes.iter().max_by(|left, right| {
        let left_rate = left.disk_read_bytes_per_second + left.disk_write_bytes_per_second;
        let right_rate = right.disk_read_bytes_per_second + right.disk_write_bytes_per_second;
        left_rate.total_cmp(&right_rate)
    }) {
        let rate = process.disk_read_bytes_per_second + process.disk_write_bytes_per_second;
        if rate > 0.0 {
            evidence.push(format!(
                "Top contributor: {} (PID {}) at {} combined.",
                process.name,
                process.identity.pid,
                format_rate(rate)
            ));
        }
    }
    (
        "Tasks are waiting on storage I/O.".to_owned(),
        evidence,
        if pressure.is_some() { "High" } else { "Low" },
    )
}

fn gpu_evidence(metrics: &MetricSnapshot, utilization: f64) -> (String, Vec<String>, &'static str) {
    let gpu = metrics.gpus.iter().max_by(|left, right| {
        left.utilization_percent
            .unwrap_or(0.0)
            .total_cmp(&right.utilization_percent.unwrap_or(0.0))
    });
    let name = gpu.map(|gpu| gpu.name.as_str()).unwrap_or("GPU");
    (
        "Graphics or compute work is saturating the GPU.".to_owned(),
        vec![format!("{name} is at {utilization:.0}% utilization.")],
        "Medium",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        hardware::GpuSnapshot,
        psi::{PressureRecord, ResourcePressure},
        state::ProcessIdentity,
    };

    fn pressure(avg10: f64) -> ResourcePressure {
        ResourcePressure {
            available: true,
            some: Some(PressureRecord {
                avg10,
                avg60: avg10,
                avg300: avg10,
                total_microseconds: 1,
            }),
            full: None,
        }
    }

    fn process(name: &str, cpu: f32, memory: u64, io: f64) -> ProcessSnapshot {
        ProcessSnapshot {
            identity: ProcessIdentity {
                pid: 42,
                start_time: 1,
            },
            parent_pid: None,
            tree_depth: 0,
            name: name.to_owned(),
            command: name.to_owned(),
            executable: String::new(),
            current_directory: String::new(),
            user: "tester".to_owned(),
            cpu_percent: cpu,
            memory_bytes: memory,
            virtual_memory_bytes: memory,
            run_time_seconds: 1,
            disk_read_bytes_per_second: io,
            disk_write_bytes_per_second: 0.0,
            total_disk_read_bytes: 0,
            total_disk_write_bytes: 0,
            status: "Running".to_owned(),
        }
    }

    #[test]
    fn cpu_pressure_wins_and_names_the_contributor() {
        let mut metrics = MetricSnapshot {
            cpu_percent: 80.0,
            memory_used: 80,
            memory_total: 100,
            ..MetricSnapshot::default()
        };
        metrics.pressure.cpu = pressure(18.0);
        let report = evaluate_bottleneck(&metrics, &[process("renderer", 211.0, 10, 0.0)]);
        assert_eq!(report.kind, BottleneckKind::Cpu);
        assert_eq!(report.severity, BottleneckSeverity::Severe);
        assert!(report.evidence.iter().any(|line| line.contains("renderer")));
    }

    #[test]
    fn memory_and_io_use_stall_evidence() {
        let mut metrics = MetricSnapshot {
            memory_used: 95,
            memory_total: 100,
            ..MetricSnapshot::default()
        };
        metrics.pressure.memory = pressure(15.0);
        let report = evaluate_bottleneck(&metrics, &[process("database", 1.0, 900, 0.0)]);
        assert_eq!(report.kind, BottleneckKind::Memory);

        metrics.memory_used = 0;
        metrics.pressure.memory = ResourcePressure::default();
        metrics.pressure.io = pressure(19.0);
        let report = evaluate_bottleneck(&metrics, &[process("writer", 1.0, 1, 5_000.0)]);
        assert_eq!(report.kind, BottleneckKind::Io);
        assert!(report.evidence.iter().any(|line| line.contains("writer")));
    }

    #[test]
    fn gpu_saturation_is_detected_and_idle_system_is_clear() {
        let mut metrics = MetricSnapshot::default();
        assert_eq!(
            evaluate_bottleneck(&metrics, &[]).kind,
            BottleneckKind::Healthy
        );
        metrics.gpus.push(GpuSnapshot {
            name: "Test GPU".to_owned(),
            utilization_percent: Some(99.0),
            memory_used_bytes: None,
            memory_total_bytes: None,
            temperature_celsius: None,
            source: "test",
        });
        assert_eq!(evaluate_bottleneck(&metrics, &[]).kind, BottleneckKind::Gpu);
    }
}
