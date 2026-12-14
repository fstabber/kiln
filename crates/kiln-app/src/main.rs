// Release builds on Windows open no console window beside the app.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(feature = "preview")]
mod preview;
mod assets;
mod browser;
mod commands;
mod file_reference;
mod frame;
mod keep_awake;
mod connection;
mod logs;
mod media;
mod persist;
mod notifications;
mod open_in;
mod terminal;
mod remote_server;
mod settings;
mod spelling;
mod text_input;
mod theme;
mod tooltip;
mod transcript;
mod update;
mod visualization;
mod workspace;

use gpui::{
    point, px, App, AppContext, TitlebarOptions, WindowBackgroundAppearance, WindowBounds,
    WindowOptions,
};

fn main() {
    #[cfg(feature = "preview")]
    if std::env::args().nth(1).as_deref() == Some("preview") {
        preview::run();
        return;
    }
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new(kiln_agent::browser::SERVER_ARG)) {
        if let Some(path) = std::env::args_os().nth(2) {
            if let Err(error) = kiln_agent::browser::serve(std::path::Path::new(&path), std::io::stdin().lock(), std::io::stdout().lock()) {
                eprintln!("kiln: browser tool: {error}");
            }
        }
        return;
    }
    if std::env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new(kiln_agent::visualization::SERVER_ARG))
    {
        if let Err(error) = kiln_agent::visualization::serve(
            std::io::stdin().lock(),
            std::io::stdout().lock(),
        ) {
            eprintln!("kiln: visualization tool: {error}");
        }
        return;
    }
    let startup = workspace::Startup::load();
    let data_dir = persist::state_path().parent().map(std::path::PathBuf::from).unwrap_or_default();
    // Settings load with the window; until then the build's default applies.
    logs::init(logs::dir(&data_dir), cfg!(debug_assertions));
    log::debug!("data in {}", data_dir.display());
    gpui_platform::application().with_assets(assets::Assets).run(|cx: &mut App| {
        assets::load_icon_font(cx).expect("failed to load the icon font");
        text_input::bind_keys(cx);
        transcript::selection::bind_keys(cx);
        settings::bind_keys(cx);
        commands::bind_keys(cx);
        commands::set_menus(cx);
        let (bounds, display_id) = frame::restore(startup.window_frame(), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                display_id,
                window_min_size: Some(frame::min_size()),
                // On macOS the content runs under a transparent title bar.
                titlebar: Some(TitlebarOptions {
                    title: Some("Kiln".into()),
                    appears_transparent: true,
                    traffic_light_position: Some(point(px(19.), px(19.))),
                }),
                window_background: if cfg!(target_os = "macos") {
                    WindowBackgroundAppearance::Blurred
                } else {
                    WindowBackgroundAppearance::Opaque
                },
                // Lets Linux desktops match the window to an installed icon.
                app_id: Some("kiln".into()),
                ..Default::default()
            },
            |window, cx| cx.new(|cx| workspace::Workspace::new(startup, window, cx)),
        )
        .expect("failed to open window");
        cx.activate(true);
    });
}
