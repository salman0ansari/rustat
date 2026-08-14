//! Linux pressure stall information (PSI) collection.
//!
//! PSI reports the percentage of wall-clock time tasks were delayed by CPU,
//! memory, or I/O contention. Kernels expose it in `/proc/pressure`; this
//! module deliberately treats the interface as optional because older kernels,
//! restricted containers, and some compatibility layers do not provide it.

use std::{fs, path::PathBuf};

/// One `some` or `full` PSI record.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PressureRecord {
    /// Percentage of stalled wall-clock time over the last 10 seconds.
    pub avg10: f64,
    /// Percentage of stalled wall-clock time over the last 60 seconds.
    pub avg60: f64,
    /// Percentage of stalled wall-clock time over the last 300 seconds.
    pub avg300: f64,
    /// Cumulative stall time since boot, in microseconds.
    pub total_microseconds: u64,
}

/// The pressure records exposed for one kernel resource.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ResourcePressure {
    /// `true` when the resource file was readable, even if it contained no
    /// valid records.
    pub available: bool,
    /// Time when at least one task was stalled.
    pub some: Option<PressureRecord>,
    /// Time when every non-idle task was stalled.
    pub full: Option<PressureRecord>,
}

impl ResourcePressure {
    /// Returns the most useful short-window value for a compact dashboard.
    /// `some` is preferred because CPU pressure may not expose `full` on older
    /// kernels.
    pub fn headline_avg10(&self) -> Option<f64> {
        self.some.or(self.full).map(|record| record.avg10)
    }
}

/// A best-effort snapshot of Linux pressure stall information.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PsiSnapshot {
    pub cpu: ResourcePressure,
    pub memory: ResourcePressure,
    pub io: ResourcePressure,
}

/// Reads PSI files from a procfs pressure directory.
#[derive(Clone, Debug)]
pub struct PsiCollector {
    pressure_root: PathBuf,
}

impl Default for PsiCollector {
    fn default() -> Self {
        Self::new()
    }
}

impl PsiCollector {
    /// Creates a collector for the host's standard procfs mount.
    pub fn new() -> Self {
        Self::from_pressure_root("/proc/pressure")
    }

    /// Creates a collector rooted at another pressure directory.
    ///
    /// This is useful for alternate procfs mounts and deterministic tests.
    pub fn from_pressure_root(root: impl Into<PathBuf>) -> Self {
        Self {
            pressure_root: root.into(),
        }
    }

    /// Collects all resources independently. A failure reading one file does
    /// not prevent the other resources from being reported.
    pub fn collect(&self) -> PsiSnapshot {
        PsiSnapshot {
            cpu: self.collect_resource("cpu"),
            memory: self.collect_resource("memory"),
            io: self.collect_resource("io"),
        }
    }

    fn collect_resource(&self, name: &str) -> ResourcePressure {
        fs::read_to_string(self.pressure_root.join(name)).map_or_else(
            |_| ResourcePressure::default(),
            |contents| parse_pressure(&contents),
        )
    }
}

/// Parses the contents of one `/proc/pressure/*` file.
///
/// Unknown lines and fields are ignored for forward compatibility. A `some`
/// or `full` record is accepted only when all four currently specified values
/// are present and valid; malformed records therefore cannot produce
/// misleading zeroes.
pub fn parse_pressure(contents: &str) -> ResourcePressure {
    let mut pressure = ResourcePressure {
        available: true,
        ..ResourcePressure::default()
    };

    for line in contents.lines() {
        let mut fields = line.split_ascii_whitespace();
        let Some(kind) = fields.next() else {
            continue;
        };
        if kind != "some" && kind != "full" {
            continue;
        }

        let mut avg10 = None;
        let mut avg60 = None;
        let mut avg300 = None;
        let mut total_microseconds = None;

        for field in fields {
            let Some((key, value)) = field.split_once('=') else {
                continue;
            };
            match key {
                "avg10" => avg10 = parse_average(value),
                "avg60" => avg60 = parse_average(value),
                "avg300" => avg300 = parse_average(value),
                "total" => total_microseconds = value.parse().ok(),
                _ => {}
            }
        }

        let (Some(avg10), Some(avg60), Some(avg300), Some(total_microseconds)) =
            (avg10, avg60, avg300, total_microseconds)
        else {
            continue;
        };
        let record = PressureRecord {
            avg10,
            avg60,
            avg300,
            total_microseconds,
        };

        match kind {
            "some" => pressure.some = Some(record),
            "full" => pressure.full = Some(record),
            _ => unreachable!("kind was validated above"),
        }
    }

    pressure
}

fn parse_average(value: &str) -> Option<f64> {
    value
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite() && *value >= 0.0)
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::PathBuf,
        time::{SystemTime, UNIX_EPOCH},
    };

    use super::*;

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new() -> Self {
            let nonce = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("clock must be after Unix epoch")
                .as_nanos();
            let path = std::env::temp_dir()
                .join(format!("rustat-psi-test-{}-{nonce}", std::process::id()));
            fs::create_dir(&path).expect("temporary test directory should be created");
            Self(path)
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn parses_some_and_full_records() {
        let pressure = parse_pressure(
            "some avg10=0.12 avg60=1.25 avg300=2.50 total=123456\n\
             full avg10=0.01 avg60=0.02 avg300=0.03 total=4567\n",
        );

        assert!(pressure.available);
        assert_eq!(
            pressure.some,
            Some(PressureRecord {
                avg10: 0.12,
                avg60: 1.25,
                avg300: 2.5,
                total_microseconds: 123_456,
            })
        );
        assert_eq!(
            pressure.full.expect("full record").total_microseconds,
            4_567
        );
    }

    #[test]
    fn accepts_cpu_full_record_when_the_kernel_provides_it() {
        let pressure = parse_pressure(
            "some avg10=12.00 avg60=9.00 avg300=4.00 total=10\n\
             full avg10=2.00 avg60=1.00 avg300=0.50 total=5\n",
        );

        assert_eq!(pressure.full.expect("CPU full record").avg10, 2.0);
    }

    #[test]
    fn permits_cpu_with_only_some_record() {
        let pressure = parse_pressure("some avg10=1.0 avg60=2.0 avg300=3.0 total=4\n");

        assert!(pressure.some.is_some());
        assert!(pressure.full.is_none());
        assert_eq!(pressure.headline_avg10(), Some(1.0));
    }

    #[test]
    fn ignores_unknown_fields_and_lines() {
        let pressure = parse_pressure(
            "future avg10=99 avg60=99 avg300=99 total=99\n\
             some avg10=1 avg60=2 avg300=3 total=4 experimental=hello\n",
        );

        assert_eq!(pressure.some.expect("some record").avg300, 3.0);
        assert!(pressure.full.is_none());
    }

    #[test]
    fn rejects_incomplete_and_malformed_records_without_panicking() {
        let pressure = parse_pressure(
            "some avg10=nope avg60=2 avg300=3 total=4\n\
             full avg10=1 avg60=2 total=4\n\
             some avg10=NaN avg60=2 avg300=3 total=4\n\
             full avg10=-1 avg60=2 avg300=3 total=4\n\
             some avg10=1 avg60=2 avg300=3 total=not-a-number\n\
             garbage\n",
        );

        assert!(pressure.available);
        assert!(pressure.some.is_none());
        assert!(pressure.full.is_none());
    }

    #[test]
    fn later_valid_duplicate_replaces_an_earlier_record() {
        let pressure = parse_pressure(
            "some avg10=1 avg60=1 avg300=1 total=1\n\
             some avg10=2 avg60=2 avg300=2 total=2\n",
        );

        assert_eq!(pressure.some.expect("some record").avg10, 2.0);
    }

    #[test]
    fn collector_reads_resources_independently() {
        let directory = TestDirectory::new();
        fs::write(
            directory.0.join("cpu"),
            "some avg10=1 avg60=2 avg300=3 total=4\n",
        )
        .expect("CPU fixture should be written");
        fs::write(
            directory.0.join("io"),
            "full avg10=5 avg60=6 avg300=7 total=8\n",
        )
        .expect("I/O fixture should be written");

        let snapshot = PsiCollector::from_pressure_root(&directory.0).collect();

        assert!(snapshot.cpu.available);
        assert_eq!(snapshot.cpu.some.expect("CPU some record").avg60, 2.0);
        assert!(!snapshot.memory.available);
        assert!(snapshot.memory.some.is_none());
        assert!(snapshot.io.available);
        assert_eq!(
            snapshot
                .io
                .full
                .expect("I/O full record")
                .total_microseconds,
            8
        );
    }

    #[test]
    fn unavailable_files_return_an_unavailable_snapshot() {
        let directory = TestDirectory::new();
        let snapshot = PsiCollector::from_pressure_root(directory.0.join("missing")).collect();

        assert_eq!(snapshot, PsiSnapshot::default());
    }

    #[test]
    fn readable_but_empty_file_is_distinct_from_unavailable() {
        let directory = TestDirectory::new();
        fs::write(directory.0.join("cpu"), "").expect("empty fixture should be written");

        let snapshot = PsiCollector::from_pressure_root(&directory.0).collect();

        assert!(snapshot.cpu.available);
        assert!(snapshot.cpu.some.is_none());
        assert!(snapshot.cpu.full.is_none());
    }
}
