use std::{fs, path::Path, process::Command};

#[derive(Clone, Debug, PartialEq)]
pub struct GpuSnapshot {
    pub name: String,
    pub utilization_percent: Option<f32>,
    pub memory_used_bytes: Option<u64>,
    pub memory_total_bytes: Option<u64>,
    pub temperature_celsius: Option<f32>,
    pub source: &'static str,
}

pub fn collect_gpus() -> Vec<GpuSnapshot> {
    let mut gpus = collect_nvidia_gpus();
    gpus.extend(collect_sysfs_gpus());
    gpus
}

fn collect_nvidia_gpus() -> Vec<GpuSnapshot> {
    let output = match Command::new("nvidia-smi")
        .args([
            "--query-gpu=name,utilization.gpu,memory.used,memory.total,temperature.gpu",
            "--format=csv,noheader,nounits",
        ])
        .output()
    {
        Ok(output) if output.status.success() => output,
        _ => return Vec::new(),
    };
    parse_nvidia_smi(&String::from_utf8_lossy(&output.stdout))
}

fn parse_nvidia_smi(output: &str) -> Vec<GpuSnapshot> {
    output.lines().filter_map(parse_nvidia_line).collect()
}

fn parse_nvidia_line(line: &str) -> Option<GpuSnapshot> {
    let fields = line.split(',').map(str::trim).collect::<Vec<_>>();
    if fields.len() != 5 || fields[0].is_empty() {
        return None;
    }
    Some(GpuSnapshot {
        name: fields[0].to_owned(),
        utilization_percent: parse_optional_f32(fields[1]),
        memory_used_bytes: parse_mebibytes(fields[2]),
        memory_total_bytes: parse_mebibytes(fields[3]),
        temperature_celsius: parse_optional_f32(fields[4]),
        source: "nvidia-smi",
    })
}

fn collect_sysfs_gpus() -> Vec<GpuSnapshot> {
    let entries = match fs::read_dir("/sys/class/drm") {
        Ok(entries) => entries,
        Err(_) => return Vec::new(),
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let card_name = entry.file_name().to_string_lossy().into_owned();
            if !is_primary_card_name(&card_name) {
                return None;
            }
            collect_sysfs_gpu(&entry.path(), &card_name)
        })
        .collect()
}

fn is_primary_card_name(name: &str) -> bool {
    name.strip_prefix("card")
        .is_some_and(|suffix| !suffix.is_empty() && suffix.chars().all(|c| c.is_ascii_digit()))
}

fn collect_sysfs_gpu(card_path: &Path, card_name: &str) -> Option<GpuSnapshot> {
    let device = card_path.join("device");
    let vendor = read_trimmed(device.join("vendor"))?;
    let vendor_name = match vendor.as_str() {
        "0x1002" => "AMD",
        "0x8086" => "Intel",
        // NVIDIA is richer and more reliable through nvidia-smi. Avoid duplicates.
        "0x10de" => return None,
        _ => "GPU",
    };
    Some(GpuSnapshot {
        name: format!("{vendor_name} {card_name}"),
        utilization_percent: read_trimmed(device.join("gpu_busy_percent"))
            .and_then(|value| parse_optional_f32(&value))
            .map(|value| value.clamp(0.0, 100.0)),
        memory_used_bytes: read_u64(device.join("mem_info_vram_used")),
        memory_total_bytes: read_u64(device.join("mem_info_vram_total")),
        temperature_celsius: read_hwmon_temperature(&device),
        source: "sysfs",
    })
}

fn read_hwmon_temperature(device: &Path) -> Option<f32> {
    fs::read_dir(device.join("hwmon"))
        .ok()?
        .flatten()
        .find_map(|entry| {
            read_trimmed(entry.path().join("temp1_input"))
                .and_then(|value| parse_millidegrees(&value))
        })
}

fn read_trimmed(path: impl AsRef<Path>) -> Option<String> {
    fs::read_to_string(path)
        .ok()
        .map(|value| value.trim().to_owned())
}

fn read_u64(path: impl AsRef<Path>) -> Option<u64> {
    read_trimmed(path)?.parse().ok()
}

fn parse_optional_f32(value: &str) -> Option<f32> {
    match value.trim() {
        "" | "N/A" | "[N/A]" => None,
        value => value.parse().ok(),
    }
}

fn parse_mebibytes(value: &str) -> Option<u64> {
    let mib = value.parse::<u64>().ok()?;
    Some(mib.saturating_mul(1_048_576))
}

fn parse_millidegrees(value: &str) -> Option<f32> {
    let raw = value.trim().parse::<f32>().ok()?;
    let temperature = raw / 1_000.0;
    temperature.is_finite().then_some(temperature)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_multiple_nvidia_gpus_and_missing_values() {
        let gpus = parse_nvidia_smi(
            "NVIDIA RTX 4070, 73, 1024, 12282, 61\nNVIDIA T4, N/A, 0, 15360, [N/A]\n",
        );
        assert_eq!(gpus.len(), 2);
        assert_eq!(gpus[0].name, "NVIDIA RTX 4070");
        assert_eq!(gpus[0].utilization_percent, Some(73.0));
        assert_eq!(gpus[0].memory_used_bytes, Some(1_073_741_824));
        assert_eq!(gpus[1].utilization_percent, None);
        assert_eq!(gpus[1].temperature_celsius, None);
    }

    #[test]
    fn ignores_malformed_nvidia_output() {
        assert!(parse_nvidia_smi("driver not loaded\n").is_empty());
        assert!(parse_nvidia_smi("\n").is_empty());
    }

    #[test]
    fn validates_drm_card_names_and_temperatures() {
        assert!(is_primary_card_name("card0"));
        assert!(is_primary_card_name("card12"));
        assert!(!is_primary_card_name("card0-DP-1"));
        assert!(!is_primary_card_name("renderD128"));
        assert_eq!(parse_millidegrees("62500\n"), Some(62.5));
        assert_eq!(parse_millidegrees("invalid"), None);
    }
}
