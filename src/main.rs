#![cfg_attr(not(target_os = "linux"), allow(unused))]

mod desktop;
mod hardware;
mod network;
mod psi;
mod radar;
mod recording;
mod settings;
mod state;
mod ui;

#[cfg(not(target_os = "linux"))]
compile_error!("Rustat v1 supports Linux only.");

use gpui::{
    App, AppContext as _, Application, Hsla, KeyBinding, WindowBounds, WindowOptions, actions, px,
    rgb, size,
};
use gpui_component::{Root, Theme, ThemeMode, TitleBar};

use ui::dashboard::Dashboard;

actions!(
    rustat,
    [
        Quit,
        ToggleHistory,
        ToggleHud,
        ToggleRecording,
        FocusSearch,
        OpenAlerts,
        ConfigureProcessTable
    ]
);

fn main() {
    let app = Application::new().with_assets(gpui_component_assets::Assets);

    app.run(move |cx| {
        gpui_component::init(cx);
        Theme::change(ThemeMode::Dark, None, cx);
        let accent: Hsla = rgb(0xc96b35).into();
        let theme = Theme::global_mut(cx);
        theme.background = rgb(0x11100f).into();
        theme.secondary = rgb(0x191715).into();
        theme.muted = rgb(0x292521).into();
        theme.muted_foreground = rgb(0x938b84).into();
        theme.border = rgb(0x39332e).into();
        theme.input = rgb(0x201d1a).into();
        theme.table = rgb(0x191715).into();
        theme.table_even = rgb(0x1d1a18).into();
        theme.table_head = rgb(0x24201d).into();
        theme.title_bar = rgb(0x11100f).into();
        theme.accent = accent;
        theme.primary = accent;
        theme.progress_bar = accent;
        theme.ring = accent;
        theme.selection = accent.opacity(0.25);

        cx.bind_keys([
            KeyBinding::new("alt-f4", Quit, None),
            KeyBinding::new("ctrl-space", ToggleHistory, None),
            KeyBinding::new("ctrl-shift-h", ToggleHud, None),
            KeyBinding::new("ctrl-r", ToggleRecording, None),
            KeyBinding::new("ctrl-f", FocusSearch, None),
            KeyBinding::new("ctrl-shift-a", OpenAlerts, None),
            KeyBinding::new("ctrl-,", ConfigureProcessTable, None),
        ]);
        cx.on_action(|_: &Quit, cx: &mut App| cx.quit());

        let hud_metrics = desktop::HudMetrics::default();
        let tray = desktop::start_tray(hud_metrics.clone());

        let window_options = WindowOptions {
            window_bounds: Some(WindowBounds::centered(size(px(1280.), px(800.)), cx)),
            window_min_size: Some(size(px(900.), px(650.))),
            titlebar: Some(TitleBar::title_bar_options()),
            app_id: Some("rustat".to_owned()),
            ..Default::default()
        };

        cx.spawn(async move |cx| {
            cx.open_window(window_options, move |window, cx| {
                window.set_window_title("Rustat");
                let dashboard = cx
                    .new(|cx| Dashboard::new(window, hud_metrics, tray.sender, tray.receiver, cx));
                cx.new(|cx| Root::new(dashboard, window, cx))
            })?;
            Ok::<_, anyhow::Error>(())
        })
        .detach();
    });
}
