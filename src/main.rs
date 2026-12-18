// Release builds start without a console window; see
// windows_native::attach_console_for_output for terminal output.
#![cfg_attr(
    all(windows, not(debug_assertions), not(test)),
    windows_subsystem = "windows"
)]

mod appearance;
mod archive;
mod atomic_replace;
mod attachment_worker;
mod attachments;
mod audio;
mod audio_devices;
mod audio_player;
mod audio_process;
mod avatars;
mod call_audio;
mod call_tones;
mod call_video;
mod calling;
#[cfg(test)]
mod calling_tests;
mod chat_management;
mod clipboard;
mod connection;
mod contact_info;
mod contact_sending;
mod diagnostics;
mod document_previews;
mod document_thumbnails;
mod domain;
mod downloads;
mod downloads_file;
mod downloads_picker;
mod erase;
mod fixtures;
#[cfg(any(target_os = "linux", windows))]
mod font_emoji;
#[cfg(all(target_os = "linux", feature = "media-gstreamer"))]
mod gstreamer_call;
#[cfg(all(target_os = "linux", feature = "media-gstreamer"))]
mod gstreamer_call_video;
#[cfg(all(target_os = "linux", feature = "media-gstreamer"))]
mod gstreamer_memory;
#[cfg(all(target_os = "linux", feature = "media-gstreamer"))]
mod gstreamer_video;
#[cfg(target_os = "linux")]
mod linux_login;
#[cfg(target_os = "linux")]
mod linux_notifications;
#[cfg(target_os = "linux")]
mod linux_tray;
mod live_presentation;
mod local_worker;
mod location_maps;
mod locations;
mod log_export;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
mod macos_audio;
#[cfg(target_os = "macos")]
mod macos_call_audio;
#[cfg(target_os = "macos")]
mod macos_call_video;
#[cfg(target_os = "macos")]
mod macos_notifications;
#[cfg(target_os = "macos")]
mod macos_tray;
#[cfg(target_os = "macos")]
mod macos_video;
mod media_permission;
mod media_process;
mod message_actions;
mod message_content;
mod message_navigation;
mod message_thumbnails;
mod message_time;
mod messaging;
mod microphone_test;
mod notifications;
mod outgoing_video;
mod own_account;
mod pdf_preview;
mod pdf_viewer;
mod performance;
mod phone_history;
mod photo_albums;
mod photos;
mod polls;
mod preferences;
mod presence;
mod presentation;
mod presentation_actions;
#[cfg(test)]
mod presentation_album_action_tests;
mod presentation_attachments;
mod presentation_audio;
mod presentation_avatars;
mod presentation_call_window;
mod presentation_calling;
#[cfg(test)]
mod presentation_chat_focus_tests;
mod presentation_clipboard;
mod presentation_contact_info;
mod presentation_contact_sending;
mod presentation_content;
mod presentation_downloads;
mod presentation_emoji;
#[cfg(test)]
mod presentation_emoji_tests;
#[cfg(test)]
mod presentation_hover_tests;
#[cfg(test)]
mod presentation_menu_tests;
mod presentation_message_controls;
mod presentation_navigation;
mod presentation_own_account;
mod presentation_pdf;
mod presentation_photos;
mod presentation_polls;
mod presentation_preferences;
mod presentation_presence;
#[cfg(test)]
mod presentation_read_tests;
mod presentation_scroll;
mod presentation_settings_io;
mod presentation_shared_contacts;
mod presentation_storage;
mod presentation_text;
mod presentation_video;
mod presentation_voice;
mod presentation_window_state;
#[cfg(target_os = "windows")]
mod presentation_window_state_windows;
mod protocol;
mod protocol_actions;
mod protocol_audio;
mod protocol_avatars;
mod protocol_business;
mod protocol_call_video;
mod protocol_calling;
mod protocol_calls;
mod protocol_chat_management;
mod protocol_contacts;
mod protocol_content;
mod protocol_diagnostics;
mod protocol_document_previews;
mod protocol_downloads;
mod protocol_edits;
mod protocol_history;
mod protocol_locations;
mod protocol_media;
mod protocol_messages;
mod protocol_outbox;
mod protocol_own_account;
mod protocol_photos;
mod protocol_polls;
mod protocol_presence;
mod protocol_reads;
mod protocol_rebuild;
mod protocol_receipts;
mod protocol_sync;
mod protocol_system;
mod protocol_timing;
mod protocol_uploads;
mod protocol_video;
mod protocol_video_previews;
mod service;
mod shared_contacts;
#[cfg(test)]
mod skia_cpu_tests;
mod startup;
mod storage;
mod taskbar_badge;
#[cfg(unix)]
mod termination;
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
mod tray;
mod video;
mod video_process;
mod voice;
mod voice_recorder;
#[cfg(target_os = "linux")]
mod wayland_activation;
mod whatsapp_link;
mod window_state;
#[cfg(windows)]
mod windows_call_audio;
#[cfg(windows)]
mod windows_call_video;
#[cfg(windows)]
mod windows_dialogs;
#[cfg(windows)]
mod windows_files;
#[cfg(windows)]
mod windows_native;
#[cfg(windows)]
mod windows_notifications;
#[cfg(windows)]
mod windows_opus;
#[cfg(windows)]
mod windows_playback;
#[cfg(windows)]
mod windows_recording;
#[cfg(windows)]
mod windows_taskbar;
#[cfg(windows)]
mod windows_tempo;
#[cfg(windows)]
mod windows_tray;
#[cfg(windows)]
mod windows_video;
#[cfg(windows)]
mod windows_wasapi;
mod zip_store;

use connection::Failure;
use slint::ComponentHandle;
use std::{path::PathBuf, time::Duration};

// Generated from ui/app.slint in its own crate, so Rust-only changes do not
// recompile the bindings.
use heya_ui as ui;
use ui::{AppWindow, ChatRow, MessageActionRow, MessageRow, Theme, TimelineRow};

#[derive(Default)]
struct Options {
    demo: bool,
    offline: bool,
    theme: Option<String>,
    screenshot: Option<PathBuf>,
    ui_benchmark: bool,
    demo_chat: Option<i32>,
    size: Option<(u32, u32)>,
    startup_trace: Option<PathBuf>,
    software_rendering: bool,
    startup_check: bool,
    change_storage: Option<storage::Mode>,
    /// Started at login: stay in the notification area when Heya keeps running.
    background: bool,
    link: Option<String>,
}

fn options_from(args: impl IntoIterator<Item = String>) -> Result<Option<Options>, String> {
    let mut options = Options::default();
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--" => {
                if let Some(link) = args.next() {
                    if options.link.is_some() || args.next().is_some() {
                        return Err("Heya opens one WhatsApp link at a time.".into());
                    }
                    options.link = Some(link);
                }
                break;
            }
            "--demo" => options.demo = true,
            "--offline" => options.offline = true,
            "--background" if preferences::TRAY => options.background = true,
            "--light" => options.theme = Some("Light".into()),
            "--dark" => options.theme = Some("Dark".into()),
            "--ui-benchmark" => options.ui_benchmark = true,
            "--software-rendering" => options.software_rendering = true,
            "--startup-check" => options.startup_check = true,
            "--change-storage" => {
                options.change_storage = Some(match args.next().as_deref() {
                    Some("encrypted") => storage::Mode::Encrypted,
                    Some("unencrypted") => storage::Mode::Unencrypted,
                    _ => return Err("--change-storage needs encrypted or unencrypted".into()),
                });
            }
            "--startup-trace" => {
                options.startup_trace = Some(
                    args.next()
                        .ok_or("--startup-trace needs a log path")?
                        .into(),
                );
            }
            "--demo-chat" => {
                options.demo_chat = Some(
                    args.next()
                        .ok_or("--demo-chat needs a synthetic chat ID")?
                        .parse()
                        .map_err(|_| "Invalid demo chat ID")?,
                );
            }
            "--screenshot" => {
                options.screenshot =
                    Some(args.next().ok_or("--screenshot needs a PNG path")?.into())
            }
            "--size" => {
                let value = args.next().ok_or("--size needs WIDTHxHEIGHT")?;
                let (width, height) = value.split_once('x').ok_or("--size needs WIDTHxHEIGHT")?;
                let width: u32 = width.parse().map_err(|_| "Invalid width")?;
                let height: u32 = height.parse().map_err(|_| "Invalid height")?;
                if !(520..=3840).contains(&width) || !(480..=2160).contains(&height) {
                    return Err("Size must be within 520x480 and 3840x2160".into());
                }
                options.size = Some((width, height));
            }
            "--help" | "-h" => {
                println!(
                    "Heya\n\nUsage: heya [--demo | --offline] [--light | --dark] [--size WIDTHxHEIGHT] [--demo-chat ID] [--screenshot FILE.png] [--ui-benchmark] [--software-rendering] [--startup-trace FILE.log] [--startup-check]\n\nSaved sessions resume automatically unless disabled in Settings → Account. On first use, click Connect to link WhatsApp.\n--offline opens saved chats without connecting, regardless of that setting; encrypted storage still requires the OS key store. Connect remains available.\n--demo uses synthetic chats without opening account files or the network.\n--demo-chat selects a synthetic chat (1–16); 7 demonstrates message cards; 8 dates and spacing; 9 received photos; 10 received audio; 11 received documents; 12 pin/unpin notices; 13 color emoji; 14 received videos; 15 call history; 16 an empty conversation.\n--screenshot requires --demo and exits after capturing the synthetic UI.\n--ui-benchmark requires --demo, measures synthetic updates/resizing and exits; it cannot be combined with --screenshot.\n--software-rendering uses Skia's CPU renderer for GUI troubleshooting.\n--startup-trace writes bounded GUI checkpoints, without account content. macOS logs startup automatically under ~/Library/Logs/Heya, Windows under %LOCALAPPDATA%\\heya\\Heya\\logs.\n--startup-check requires --demo and exits after the first native redraw returns; do not combine it with screenshots or benchmarks."
                );
                return Ok(None);
            }
            link if link.split_once(':').is_some_and(|(scheme, _)| {
                scheme.eq_ignore_ascii_case("whatsapp")
                    || scheme.eq_ignore_ascii_case("https")
                    || (cfg!(windows) && scheme.eq_ignore_ascii_case(notifications::SCHEME))
            }) && options.link.is_none() =>
            {
                options.link = Some(arg)
            }
            _ => return Err("Unknown option. Use --help.".into()),
        }
    }
    if options.demo && options.change_storage.is_some() {
        return Err("Storage conversion cannot be combined with --demo".into());
    }
    if options.demo_chat.is_some() && (!options.demo || !matches!(options.demo_chat, Some(1..=16)))
    {
        return Err("--demo-chat requires --demo and a chat ID from 1 to 16".into());
    }
    if options.screenshot.is_some() && !options.demo {
        return Err(
            "--screenshot requires --demo; live pairing and account data cannot be captured".into(),
        );
    }
    if options.ui_benchmark && (!options.demo || options.screenshot.is_some()) {
        return Err(
            "--ui-benchmark requires --demo and cannot be combined with --screenshot".into(),
        );
    }
    if options.startup_check
        && (!options.demo || options.screenshot.is_some() || options.ui_benchmark)
    {
        return Err("--startup-check requires --demo and cannot be combined with --screenshot or --ui-benchmark".into());
    }
    Ok(Some(options))
}

/// Whether this build runs as a Windows GUI-subsystem program (no console).
#[cfg(windows)]
const GUI_SUBSYSTEM: bool = cfg!(all(not(debug_assertions), not(test)));

fn main() -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(windows)]
    if std::env::args()
        .nth(1)
        .is_some_and(|arg| arg.starts_with("--heya-") && arg.ends_with("-worker"))
    {
        windows_native::end_startup_feedback();
    }
    if std::env::args().nth(1).as_deref() == Some("--heya-video-worker") {
        std::process::exit(if video_process::child().is_ok() { 0 } else { 1 });
    }
    #[cfg(any(target_os = "macos", windows))]
    if std::env::args().nth(1).as_deref() == Some("--heya-pdf-worker") {
        let args = std::env::args().skip(2).collect::<Vec<_>>();
        let args = args.iter().map(String::as_str).collect::<Vec<_>>();
        #[cfg(target_os = "macos")]
        macos::pdf_worker(&args);
        #[cfg(windows)]
        windows_native::pdf_worker(&args);
    }
    #[cfg(windows)]
    if std::env::args().nth(1).as_deref() == Some("--heya-uninstall") {
        windows_native::remove_pdf_container();
        windows_tray::remove_login_item();
        std::process::exit(0);
    }
    if std::env::args().nth(1).as_deref() == Some("--heya-call-audio-worker") {
        call_audio::child_main();
    }
    if std::env::args().nth(1).as_deref() == Some("--heya-call-video-worker") {
        call_video::child_main();
    }
    if std::env::args().nth(1).as_deref() == Some("--heya-audio-worker") {
        audio_process::child_main();
    }
    // A short-lived media helper must never initialize the UI or account services.
    if std::env::args().nth(1).as_deref() == Some("--heya-media-worker") {
        media_process::child_main(&std::env::args().nth(2).unwrap_or_default());
    }
    #[cfg(windows)]
    windows_native::mark_running();
    // Help and the demo automation modes print to the terminal that started them.
    #[cfg(windows)]
    if std::env::args().skip(1).any(|arg| {
        matches!(
            arg.as_str(),
            "--help" | "-h" | "--screenshot" | "--ui-benchmark" | "--startup-check"
        )
    }) {
        windows_native::attach_console_for_output();
    }
    let options = options_from(std::env::args().skip(1)).map_err(std::io::Error::other);
    #[cfg(windows)]
    if options.is_err() {
        windows_native::attach_console_for_output();
    }
    let Some(options) = options? else {
        return Ok(());
    };
    // Before the log, settings, databases and other instances.
    let erased = (!options.demo).then(erase::run_if_requested).flatten();
    let trace = startup::Trace::start(options.startup_trace.clone());
    trace.install_panic_hook();
    trace.share();
    trace.record(
        "process_start",
        &format!(
            "version={} build={} os={} arch={} pid={} mode={} renderer_request={}",
            env!("CARGO_PKG_VERSION"),
            option_env!("HEYA_BUILD_NUMBER").unwrap_or("development"),
            std::env::consts::OS,
            std::env::consts::ARCH,
            std::process::id(),
            if options.demo {
                "demo"
            } else if options.offline {
                "offline"
            } else {
                "normal"
            },
            startup::renderer_request(options.software_rendering)
        ),
    );
    #[cfg(target_os = "macos")]
    trace.record("system", &macos::startup_system_info());
    if let Some(erased) = &erased {
        trace.record(
            "delete_all_data",
            match erased {
                Ok(erase::Erased { key_removed: true }) => "ok",
                Ok(_) => "ok; the key store kept its unused key",
                Err(Failure::AlreadyRunning) => "failed; another Heya holds the data",
                Err(_) => "failed; will retry at the next start",
            },
        );
    }
    let erase_failed = matches!(erased, Some(Err(_)));
    let result = run(options, &trace, erase_failed);
    #[cfg(windows)]
    if result.is_err() {
        windows_native::attach_console_for_output();
    }
    trace.record(
        "process_exit",
        if result.is_ok() {
            "ok"
        } else {
            "failed; see last checkpoint"
        },
    );
    result
}

fn run(
    options: Options,
    trace: &startup::Trace,
    erase_failed: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    trace.record("runtime_create", "begin");
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    trace.record("runtime_create", "ok");
    // SIGTERM/SIGINT/SIGHUP close Heya like its window does. The flag covers a
    // request that arrives before the event loop exists to receive the quit.
    let termination = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    #[cfg(unix)]
    {
        let requested = termination.clone();
        termination::watch(
            runtime.handle(),
            &termination::REQUESTS,
            move |signal| {
                eprintln!(
                    "Heya: received {}; shutting down.",
                    termination::name(signal)
                );
                requested.store(true, std::sync::atomic::Ordering::SeqCst);
                let _ = slint::quit_event_loop();
            },
            |signal| {
                eprintln!(
                    "Heya: received {} again; stopping without finishing shutdown.",
                    termination::name(signal)
                );
                termination::default_action(signal);
            },
        )?;
    }
    #[cfg(any(target_os = "linux", windows))]
    let (link_service, link_receiver) = if options.demo {
        (None, None)
    } else {
        #[cfg(target_os = "linux")]
        use whatsapp_link::linux::{Start, start};
        #[cfg(windows)]
        use whatsapp_link::win32::{Start, start};
        let (incoming, receiver) = tokio::sync::mpsc::channel(8);
        let deliver = move |link| incoming.try_send(link).is_ok();
        #[cfg(target_os = "linux")]
        let started = runtime.block_on(start(options.link.as_deref(), options.background, deliver));
        #[cfg(windows)]
        let started = start(options.link.as_deref(), deliver);
        match started {
            Start::Primary(service) => (service, Some(receiver)),
            Start::Forwarded => return Ok(()),
            Start::Rejected => {
                return Err(std::io::Error::other(
                    "The open Heya window could not accept this launch. Try again.",
                )
                .into());
            }
        }
    };
    let window_state = presentation_window_state::State::new(options.demo);
    #[cfg(target_os = "macos")]
    macos_tray::watch_login_launch();
    #[cfg(target_os = "macos")]
    macos_notifications::watch_clicks(trace);
    startup::select_backend(
        trace,
        options.software_rendering,
        options.startup_check,
        window_state.clone(),
    )?;
    let demo = options.demo;
    let worker_trace = trace.clone();
    let window_path = window_state.path();
    let (preferences, wallpaper, storage_status, window_saved) =
        runtime.block_on(runtime.spawn_blocking(move || {
            #[cfg(any(target_os = "macos", target_os = "linux", windows))]
            {
                worker_trace.record("emoji_probe", "begin");
                #[cfg(target_os = "macos")]
                macos::prepare_emoji_support();
                #[cfg(any(target_os = "linux", windows))]
                font_emoji::prepare_emoji_support();
                worker_trace.record("emoji_probe", "ok");
            }
            worker_trace.record("preferences_load", "begin");
            let preferences = presentation_preferences::prepare(demo);
            worker_trace.record("preferences_load", "ok");
            worker_trace.record("wallpaper_decode", "begin");
            let wallpaper = presentation::wallpaper_pixels();
            worker_trace.record(
                "wallpaper_decode",
                if wallpaper.is_ok() { "ok" } else { "failed" },
            );
            let window_saved = window_path
                .and_then(|p| match window_state::load(&p) {
                    Ok(s) => Some(s),
                    Err(_) => {
                        eprintln!("Heya: invalid or unavailable window state; using defaults.");
                        None
                    }
                })
                .unwrap_or_default();
            (
                preferences,
                wallpaper,
                (!demo).then(storage::status),
                window_saved,
            )
        }))?;
    let storage_status = if erase_failed {
        Some(Err(Failure::Erase))
    } else {
        storage_status
    };
    let (mut preferences, preferences_path, preferences_status) = preferences;
    let wallpaper = wallpaper?;
    if let Some(theme) = options.theme {
        preferences.theme = theme;
    }
    let ui = startup::gui_step(
        trace,
        "window_create",
        options.software_rendering,
        AppWindow::new,
    )?;
    #[cfg(target_os = "macos")]
    {
        let weak = ui.as_weak();
        let trace = trace.clone();
        whatsapp_link::macos::install(move |link| {
            let trace = trace.clone();
            let _ = weak.upgrade_in_event_loop(move |ui| {
                if whatsapp_link::receive(&ui, Some(link), true) {
                    // Only the demo distinguishes the two synthetic CI cases.
                    // Never record a phone number, draft or URL.
                    let result = if ui.get_demo_mode() && !ui.get_linked_chat_text().is_empty() {
                        "preview_with_draft"
                    } else {
                        "preview"
                    };
                    trace.record("whatsapp_link", result);
                }
            });
        });
    }
    // Set this after backend initialization, before creating the native window.
    // Match the desktop entry so Wayland/X11 taskbars resolve Heya's icon.
    #[cfg(target_os = "linux")]
    slint::set_xdg_app_id("org.heya.Heya")?;
    // Before any text is laid out; the platform exists once the window does.
    #[cfg(windows)]
    font_emoji::register_with_slint();
    presentation_scroll::bind(&ui);
    let _wheel_trace = (options.demo && std::env::var_os("HEYA_TEST_WHEEL_TRACE").is_some())
        .then(|| presentation_scroll::trace(&ui));
    ui.global::<Theme>()
        .set_wallpaper_image(slint::Image::from_rgba8(
            slint::SharedPixelBuffer::clone_from_slice(
                wallpaper.as_raw(),
                wallpaper.width(),
                wallpaper.height(),
            ),
        ));
    drop(wallpaper);
    window_state.attach(&ui, window_saved, options.size.is_some());
    if let Some((width, height)) = options.size {
        ui.window()
            .set_size(slint::LogicalSize::new(width as f32, height as f32));
    }
    ui.set_demo_mode(options.demo);
    // On macOS, retryable GUI setup precedes account services and their lock.
    // Other platforms retain their existing show/attachment ordering.
    #[cfg(target_os = "macos")]
    startup::gui_step(trace, "window_show", options.software_rendering, || {
        ui.show()
    })?;
    trace.record("presentation_attach", "begin");
    let (preference_saver, settings_operations, current_preferences) =
        presentation_preferences::attach(
            &ui,
            &runtime,
            preferences,
            preferences_path,
            preferences_status,
        );
    presentation_content::bind_actions(&ui, &runtime);
    let (storage_restart, storage_task) = presentation_storage::attach(
        &ui,
        &runtime,
        storage_status,
        options.change_storage.is_some(),
    );
    if let Some(mode) = options.change_storage {
        ui.set_storage_target(mode == storage::Mode::Encrypted);
    }
    let service = if options.demo
        && options.ui_benchmark
        && (std::env::var_os("HEYA_BENCHMARK_ALBUM").is_some()
            || std::env::var_os("HEYA_BENCHMARK_CONTACT_INFO").is_some())
    {
        // The archive-backed viewer benchmark supplies its own model and photo
        // publisher. A second demo publisher would race its startup snapshot.
        runtime.spawn(async {})
    } else if options.demo {
        presentation::attach(&ui, &runtime, current_preferences.clone())
    } else {
        live_presentation::attach(
            &ui,
            &runtime,
            options.offline,
            current_preferences.clone(),
            options.change_storage,
            erase_failed,
        )
    };
    trace.record("presentation_attach", "ok");
    if let Some(id) = options.demo_chat {
        ui.invoke_select_chat(id);
        ui.set_show_conversation(true);
    }
    let benchmark = options
        .ui_benchmark
        .then(|| presentation::benchmark::start(&ui, &runtime))
        .transpose()?;
    // Started at login while Heya keeps running: only its notification-area
    // icon appears until the user opens the window.
    #[cfg(windows)]
    let start_hidden = options.background && !options.demo && tray::is_shown();
    // The tray may still be starting; without one, the window appears later.
    #[cfg(target_os = "linux")]
    let start_hidden =
        options.background && !options.demo && current_preferences.borrow().keep_running;
    #[cfg(target_os = "macos")]
    let start_hidden =
        options.background && !options.demo && current_preferences.borrow().keep_running;
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    let start_hidden = options.background;
    // Automated runs never put an icon on a desktop.
    #[cfg(target_os = "linux")]
    let tray_task = (options.screenshot.is_none()
        && !options.ui_benchmark
        && !options.startup_check)
        .then(|| {
            if options.demo {
                tray::set_connection(tray::Connection::Connected);
            }
            linux_tray::attach_window(window_state.clone());
            runtime.spawn(linux_tray::run(ui.as_weak()))
        });
    #[cfg(target_os = "macos")]
    if options.screenshot.is_none() && !options.ui_benchmark && !options.startup_check {
        if options.demo {
            tray::set_connection(tray::Connection::Connected);
        }
        macos_tray::attach(&ui, window_state.clone());
    }
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    {
        if !options.demo {
            runtime.spawn(tray::keep_login_item(
                current_preferences.clone(),
                ui.as_weak(),
            ));
        }
        // Closing the window hides it while Heya keeps running; otherwise
        // the event loop, which runs until told to quit, ends.
        let weak = ui.as_weak();
        ui.window().on_close_requested(move || {
            #[cfg(target_os = "macos")]
            if weak
                .upgrade()
                .is_some_and(|ui| macos_tray::leaves_full_screen(&ui))
            {
                return slint::CloseRequestResponse::KeepWindowShown;
            }
            if !weak.upgrade().is_some_and(|ui| tray::window_closed(&ui)) {
                let _ = slint::quit_event_loop();
            }
            slint::CloseRequestResponse::HideWindow
        });
    }
    if start_hidden {
        #[cfg(windows)]
        {
            let window_state = window_state.clone();
            windows_tray::start_hidden(move |ui| window_state.shown(ui));
        }
        #[cfg(target_os = "linux")]
        linux_tray::start_hidden();
        // Shown above, but not created before the event loop runs.
        #[cfg(target_os = "macos")]
        macos_tray::hide(&ui);
    } else {
        #[cfg(not(target_os = "macos"))]
        startup::gui_step(trace, "window_show", options.software_rendering, || {
            ui.show()
        })?;
        window_state.shown(&ui);
        startup::observe_window(&ui, trace, options.startup_check);
    }
    whatsapp_link::receive(&ui, options.link, false);
    #[cfg(any(target_os = "linux", windows))]
    let link_task = link_receiver.map(|mut receiver| {
        let weak = ui.as_weak();
        runtime.spawn(async move {
            while let Some(link) = receiver.recv().await {
                let (delivered, wait) = tokio::sync::oneshot::channel();
                if weak
                    .upgrade_in_event_loop(move |ui| {
                        whatsapp_link::receive(&ui, link, true);
                        let _ = delivered.send(());
                    })
                    .is_err()
                    || wait.await.is_err()
                {
                    break;
                }
            }
        })
    });

    let capture_error = std::rc::Rc::new(std::cell::RefCell::new(None));
    if let Some(path) = options.screenshot {
        let ui = ui.as_weak();
        let error = capture_error.clone();
        slint::Timer::single_shot(Duration::from_millis(700), move || {
            let result = (|| -> Result<(), Box<dyn std::error::Error>> {
                let ui = ui.upgrade().ok_or("Window closed before capture")?;
                let buffer = ui.window().take_snapshot()?;
                let file = std::io::BufWriter::new(std::fs::File::create(&path)?);
                let mut encoder = png::Encoder::new(file, buffer.width(), buffer.height());
                encoder.set_color(png::ColorType::Rgba);
                encoder.set_depth(png::BitDepth::Eight);
                encoder
                    .write_header()?
                    .write_image_data(buffer.as_bytes())?;
                println!(
                    "Saved {} ({}×{} pixels)",
                    path.display(),
                    buffer.width(),
                    buffer.height()
                );
                println!(
                    "Timeline: offset={}, content={}, visible={}",
                    ui.get_timeline_y(),
                    ui.get_timeline_height(),
                    ui.get_timeline_visible()
                );
                Ok(())
            })();
            if let Err(cause) = result {
                *error.borrow_mut() = Some(cause.to_string());
            }
            let _ = slint::quit_event_loop();
        });
    }

    let ui_watchdog = runtime.spawn(diagnostics::watch_ui());
    trace.record("event_loop", "enter");
    let result = if termination.load(std::sync::atomic::Ordering::SeqCst) {
        Ok(())
    } else if cfg!(any(target_os = "linux", target_os = "macos", windows)) {
        // A hidden window does not end the loop: the close handler or the
        // tray icon's Quit does.
        slint::run_event_loop_until_quit()
    } else {
        slint::run_event_loop()
    };
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    tray::remove();
    #[cfg(any(target_os = "linux", windows))]
    if let Some(task) = link_task {
        task.abort();
    }
    // Window close and shutdown waits are not UI freezes.
    ui_watchdog.abort();
    match &result {
        Ok(()) => trace.record("event_loop", "returned"),
        Err(error) => trace.record("event_loop", &format!("failed error={error}")),
    }
    let shutdown_started = std::time::Instant::now();
    let benchmark_failed = benchmark
        .as_ref()
        .is_some_and(|benchmark| benchmark.failed());
    drop(benchmark);
    let window_save = window_state
        .finish()
        .map(|(path, saved)| runtime.spawn_blocking(move || window_state::save(&path, &saved)));
    presentation_call_window::quit();
    let hidden = ui.hide();
    drop(ui); // Releases all command senders before joining the service.
    runtime.block_on(async {
        // Closes its connection, which takes the icon away at once.
        #[cfg(target_os = "linux")]
        if let Some(task) = tray_task {
            let _ = tokio::time::timeout(Duration::from_secs(1), task).await;
        }
        if let Some(save) = window_save
            && !matches!(tokio::time::timeout(Duration::from_secs(5), save).await, Ok(Ok(Ok(()))))
        {
            eprintln!("Heya: window state could not be saved.");
        }
        let _ = storage_task.await;
        let mut settings_operations=settings_operations;
        if tokio::time::timeout(Duration::from_secs(5), &mut settings_operations).await.is_err(){settings_operations.abort();let _=settings_operations.await;}
        if let Some(mut saver) = preference_saver
            && tokio::time::timeout(Duration::from_secs(5), &mut saver).await.is_err()
        {
            saver.abort();
            eprintln!("Heya's settings save did not finish before shutdown.");
        }
        let mut service = service;
        if tokio::time::timeout(Duration::from_secs(20), &mut service)
            .await
            .is_err()
        {
            service.abort();
            let _ = service.await;
            eprintln!("Heya's background service did not stop within 20 seconds; shutdown was interrupted.");
        }
    });
    #[cfg(any(target_os = "linux", windows))]
    drop(link_service);
    runtime.shutdown_timeout(Duration::from_secs(2));
    trace.record(
        "shutdown_finished",
        &format!("elapsed_ms={}", shutdown_started.elapsed().as_millis()),
    );
    eprintln!(
        "Heya shutdown: finished in {} ms.",
        shutdown_started.elapsed().as_millis()
    );
    result?;
    hidden?;
    if options.startup_check && !trace.first_redraw_returned() {
        return Err(
            std::io::Error::other("Startup check did not reach a completed native redraw").into(),
        );
    }
    if benchmark_failed {
        return Err(std::io::Error::other(
            "The synthetic archive benchmark failed; see its diagnostics.",
        )
        .into());
    }
    if let Some(error) = capture_error.borrow_mut().take() {
        return Err(std::io::Error::other(error).into());
    }
    let erase = storage_restart
        .erase
        .load(std::sync::atomic::Ordering::SeqCst);
    if erase || storage_restart.mode.get().is_some() {
        let mut restart = std::process::Command::new(std::env::current_exe()?);
        if let Some(mode) = storage_restart.mode.get() {
            restart.arg("--change-storage").arg(match mode {
                storage::Mode::Encrypted => "encrypted",
                storage::Mode::Unencrypted => "unencrypted",
            });
        }
        if options.offline {
            restart.arg("--offline");
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            return Err(restart.exec().into());
        }
        #[cfg(not(unix))]
        restart.spawn()?;
    }
    Ok(())
}

#[cfg(test)]
mod option_tests {
    use super::*;

    #[test]
    fn live_is_default_and_only_synthetic_screenshots_are_allowed() {
        assert!(!options_from(Vec::new()).unwrap().unwrap().demo);
        assert!(
            options_from(["--demo", "--change-storage", "unencrypted"].map(String::from)).is_err()
        );
        assert!(options_from(["--change-storage", "invalid"].map(String::from)).is_err());
        assert!(options_from(["--screenshot", "/tmp/heya-live.png"].map(String::from)).is_err());
        let options =
            options_from(["--demo", "--screenshot", "/tmp/heya-synthetic.png"].map(String::from))
                .unwrap()
                .unwrap();
        assert!(options.demo);
        assert!(options.screenshot.is_some());
        assert!(options_from(["--ui-benchmark"].map(String::from)).is_err());
        assert!(options_from(["--demo-chat", "7"].map(String::from)).is_err());
        assert!(options_from(["--demo", "--demo-chat", "17"].map(String::from)).is_err());
        assert_eq!(
            options_from(["--demo", "--demo-chat", "7"].map(String::from))
                .unwrap()
                .unwrap()
                .demo_chat,
            Some(7)
        );
        assert!(
            options_from(
                ["--demo", "--ui-benchmark", "--screenshot", "/tmp/test.png"].map(String::from)
            )
            .is_err()
        );
        assert!(
            options_from(["--demo", "--ui-benchmark"].map(String::from))
                .unwrap()
                .unwrap()
                .ui_benchmark
        );
        assert!(options_from(["--startup-check"].map(String::from)).is_err());
        assert!(
            options_from(["--demo", "--startup-check", "--ui-benchmark"].map(String::from))
                .is_err()
        );
        assert!(options_from(["--startup-trace"].map(String::from)).is_err());
        let startup = options_from(
            [
                "--demo",
                "--startup-check",
                "--software-rendering",
                "--startup-trace",
                "/tmp/startup.log",
            ]
            .map(String::from),
        )
        .unwrap()
        .unwrap();
        assert!(startup.startup_check && startup.software_rendering);
        assert_eq!(
            startup.startup_trace,
            Some(PathBuf::from("/tmp/startup.log"))
        );
    }

    #[test]
    fn toast_links_are_accepted_bare_only_on_windows() {
        let link = "org.heya.heya:chat/42";
        let after = options_from(["--", link].map(String::from))
            .unwrap()
            .unwrap();
        assert_eq!(after.link.as_deref(), Some(link));
        let bare = options_from([link.to_owned()]);
        if cfg!(windows) {
            assert_eq!(bare.unwrap().unwrap().link.as_deref(), Some(link));
        } else {
            assert!(bare.is_err());
        }
    }
}
