use std::sync::{Arc, Mutex, mpsc};

use ksni::blocking::TrayMethods as _;

use crate::state::MetricSnapshot;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct HudSnapshot {
    pub cpu_percent: f32,
    pub memory_percent: f32,
    pub download_bytes_per_second: f64,
    pub upload_bytes_per_second: f64,
}

#[derive(Clone, Debug, Default)]
pub struct HudMetrics(Arc<Mutex<HudSnapshot>>);

impl HudMetrics {
    pub fn update(&self, metrics: &MetricSnapshot) {
        *self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = HudSnapshot {
            cpu_percent: metrics.cpu_percent,
            memory_percent: metrics.memory_percent(),
            download_bytes_per_second: metrics.download_bytes_per_second,
            upload_bytes_per_second: metrics.upload_bytes_per_second,
        };
    }

    pub fn snapshot(&self) -> HudSnapshot {
        *self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayCommand {
    ShowDashboard,
    ToggleHud,
    Quit,
}

pub struct TrayChannels {
    pub sender: mpsc::Sender<TrayCommand>,
    pub receiver: mpsc::Receiver<TrayCommand>,
}

pub fn start_tray(metrics: HudMetrics) -> TrayChannels {
    let (sender, receiver) = mpsc::channel();
    let tray = RustatTray {
        sender: sender.clone(),
        metrics,
    };
    let _ = std::thread::Builder::new()
        .name("rustat-tray".to_owned())
        .spawn(move || {
            let Ok(handle) = tray.assume_sni_available(true).spawn() else {
                return;
            };
            while !handle.is_closed() {
                std::thread::park_timeout(std::time::Duration::from_secs(60));
            }
        });
    TrayChannels { sender, receiver }
}

struct RustatTray {
    sender: mpsc::Sender<TrayCommand>,
    metrics: HudMetrics,
}

impl ksni::Tray for RustatTray {
    fn id(&self) -> String {
        "rustat".to_owned()
    }

    fn title(&self) -> String {
        "Rustat system monitor".to_owned()
    }

    fn icon_name(&self) -> String {
        "utilities-system-monitor".to_owned()
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        [22, 44].into_iter().map(tray_icon).collect()
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        let metrics = self.metrics.snapshot();
        ksni::ToolTip {
            icon_name: "utilities-system-monitor".to_owned(),
            icon_pixmap: Vec::new(),
            title: "Rustat".to_owned(),
            description: format!(
                "CPU {:.0}% · memory {:.0}%",
                metrics.cpu_percent, metrics.memory_percent
            ),
        }
    }

    fn activate(&mut self, _: i32, _: i32) {
        let _ = self.sender.send(TrayCommand::ShowDashboard);
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::{MenuItem, StandardItem};
        vec![
            StandardItem {
                label: "Open Rustat".to_owned(),
                icon_name: "utilities-system-monitor".to_owned(),
                activate: Box::new(|tray: &mut Self| {
                    let _ = tray.sender.send(TrayCommand::ShowDashboard);
                }),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Toggle compact HUD".to_owned(),
                icon_name: "view-dashboard".to_owned(),
                activate: Box::new(|tray: &mut Self| {
                    let _ = tray.sender.send(TrayCommand::ToggleHud);
                }),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: "Quit".to_owned(),
                icon_name: "application-exit".to_owned(),
                activate: Box::new(|tray: &mut Self| {
                    let _ = tray.sender.send(TrayCommand::Quit);
                }),
                ..Default::default()
            }
            .into(),
        ]
    }
}

fn tray_icon(size: i32) -> ksni::Icon {
    let radius = size as f32 * 0.38;
    let inner = size as f32 * 0.21;
    let center = (size as f32 - 1.0) / 2.0;
    let mut data = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            let dx = x as f32 - center;
            let dy = y as f32 - center;
            let distance = dx.hypot(dy);
            let filled = (inner..=radius).contains(&distance)
                || (dy.abs() <= size as f32 * 0.07 && dx >= 0.0 && dx <= size as f32 * 0.31);
            if filled {
                data.extend_from_slice(&[0xff, 0xc9, 0x6b, 0x35]);
            } else {
                data.extend_from_slice(&[0x00, 0x00, 0x00, 0x00]);
            }
        }
    }
    ksni::Icon {
        width: size,
        height: size,
        data,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hud_metrics_are_shared_without_losing_units() {
        let shared = HudMetrics::default();
        shared.update(&MetricSnapshot {
            cpu_percent: 25.0,
            memory_used: 3,
            memory_total: 4,
            download_bytes_per_second: 1_000.0,
            upload_bytes_per_second: 2_000.0,
            ..MetricSnapshot::default()
        });
        assert_eq!(
            shared.snapshot(),
            HudSnapshot {
                cpu_percent: 25.0,
                memory_percent: 75.0,
                download_bytes_per_second: 1_000.0,
                upload_bytes_per_second: 2_000.0,
            }
        );
    }

    #[test]
    fn tray_icons_have_valid_argb_dimensions() {
        let icon = tray_icon(22);
        assert_eq!(icon.data.len(), 22 * 22 * 4);
        assert!(icon.data.chunks_exact(4).any(|pixel| pixel[0] == 0xff));
        assert!(icon.data.chunks_exact(4).any(|pixel| pixel[0] == 0x00));
    }
}
