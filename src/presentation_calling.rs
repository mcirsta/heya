//! Constant-size call presentation. PCM never enters a UI callback.
use crate::{
    AppWindow,
    archive::Archive,
    calling::{self, Command, Status},
    preferences::Preferences,
    ui::{AudioCall, CallVideo},
};
use slint::ComponentHandle;
use tokio::sync::{mpsc, watch};
pub fn attach(
    ui: &AppWindow,
    archives: watch::Receiver<Option<Archive>>,
    sources: watch::Receiver<calling::Sources>,
    preferences: watch::Receiver<Preferences>,
) -> impl std::future::Future<Output = ()> + Send + use<> {
    let (commands, requests) = mpsc::channel(8);
    let (stop, stopped) = watch::channel(false);
    bind(ui, commands, stop);
    ui.global::<AudioCall>()
        .set_separate(cfg!(target_os = "macos"));
    let (updates, snapshots) = watch::channel(Status::default());
    let (frames, images) = watch::channel(crate::call_video::Frames::default());
    let weak = ui.as_weak();
    async move {
        tokio::join!(
            calling::run(
                archives,
                sources,
                requests,
                calling::Updates {
                    status: updates,
                    video: frames
                },
                preferences,
                crate::voice_recorder::Input::Microphone,
                stopped
            ),
            crate::live_presentation::present_latest(weak.clone(), snapshots, publish),
            crate::live_presentation::present_latest(weak, images, publish_video)
        );
    }
}
fn show_error(ui: &AppWindow, message: &str) {
    ui.set_audio_error(message.into());
    ui.set_microphone_dialog(true);
}
pub(crate) fn bind(ui: &AppWindow, commands: mpsc::Sender<Command>, stop: watch::Sender<bool>) {
    let weak = ui.as_weak();
    ui.global::<AudioCall>().on_action(move |action| {
        let Some(ui) = weak.upgrade() else { return };
        let command = match action {
            0 | 7 => {
                if ui.global::<AudioCall>().get_phase() != 0 {
                    return;
                }
                if ui.get_connection_state() != 5 {
                    show_error(&ui, calling::Error::Offline.label());
                    return;
                }
                if ui.get_voice_phase() != 0 {
                    show_error(
                        &ui,
                        "Finish or discard your voice message before making a call.",
                    );
                    return;
                }
                if action == 7 {
                    Command::StartVideo(ui.get_selected_id())
                } else {
                    Command::Start(ui.get_selected_id())
                }
            }
            1 => {
                if !matches!(ui.get_voice_phase(), 0 | 4)
                    || ui.global::<AudioCall>().get_phase() != 1
                {
                    return;
                }
                Command::Answer(ui.global::<AudioCall>().get_offer().into())
            }
            2 => Command::Decline(ui.global::<AudioCall>().get_offer().into()),
            // Hangup bypasses queued controls, including a burst of mute clicks.
            3 => {
                stop.send_replace(true);
                return;
            }
            4 => {
                if !ui.global::<AudioCall>().get_can_mute() {
                    return;
                }
                Command::Mute
            }
            5 => {
                if ui.global::<AudioCall>().get_phase() != 6 {
                    return;
                }
                Command::Dismiss(ui.global::<AudioCall>().get_offer().into())
            }
            6 => {
                if !ui.global::<AudioCall>().get_video()
                    || ui.global::<AudioCall>().get_camera_busy()
                {
                    return;
                }
                Command::Camera
            }
            8 => {
                crate::presentation_call_window::raise();
                return;
            }
            _ => return,
        };
        match commands.try_reserve() {
            Ok(permit) => {
                if action == 0 || action == 1 || action == 7 {
                    if action == 1 && ui.get_voice_playing() {
                        ui.invoke_voice_control(4);
                    }
                    ui.invoke_audio_control(0, 3, 0.);
                    ui.invoke_video_control(0, 3, 0.);
                    stop.send_replace(false);
                    let global = ui.global::<AudioCall>();
                    if action != 1 {
                        global.set_video(action == 7);
                    }
                    global.set_error("".into());
                    global.set_phase(2);
                }
                permit.send(command);
            }
            Err(_) => {
                ui.global::<AudioCall>()
                    .set_error("Call controls are busy. Please try again.".into());
                if !ui.global::<AudioCall>().get_shown() {
                    show_error(&ui, "Call controls are busy. Please try again.");
                }
            }
        }
    });
}
pub fn publish(ui: &AppWindow, status: &Status) {
    let global = ui.global::<AudioCall>();
    let before = global.get_phase();
    let before_chat = global.get_chat();
    let error = status.error.map_or("", |e| e.label());
    let report_error =
        status.error.is_some() && (before != status.phase || global.get_error() != error);
    // A call that rings while Heya runs hidden in the notification area
    // brings the window back, so it can be answered.
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    if !status.offer.is_empty() && global.get_offer().is_empty() && !ui.window().is_visible() {
        crate::whatsapp_link::receive(ui, None, true);
    }
    global.set_chat(status.chat);
    global.set_offer(status.offer.as_str().into());
    global.set_available(status.available);
    global.set_phase(status.phase);
    global.set_title(status.title.as_str().into());
    let initials: String = status
        .title
        .split_whitespace()
        .filter_map(|s| s.chars().next())
        .take(2)
        .flat_map(char::to_uppercase)
        .collect();
    global.set_initials(initials.into());
    let seconds = status.seconds;
    let time = if seconds >= 3600 {
        format!(
            "{}:{:02}:{:02}",
            seconds / 3600,
            seconds / 60 % 60,
            seconds % 60
        )
    } else {
        format!("{}:{:02}", seconds / 60, seconds % 60)
    };
    global.set_time(time.into());
    global.set_muted(status.muted);
    global.set_can_mute(status.can_mute);
    global.set_video(status.video);
    global.set_camera_busy(status.camera_busy);
    global.set_error(error.into());
    crate::presentation_call_window::update(ui);
    if before == 2 && matches!(status.phase, 3..=5) {
        ui.invoke_audio_control(0, 3, 0.);
        ui.invoke_video_control(0, 3, 0.);
    }
    if report_error {
        if status.error == Some(calling::Error::Audio(crate::voice_recorder::Error::NoInput)) {
            show_error(ui, "");
        } else if status.phase == 0 || matches!(status.error, Some(calling::Error::Video(_))) {
            show_error(ui, error);
        }
    }
    if before > 0 && status.phase == 0 {
        ui.invoke_focus_composer();
    }
    if before_chat != status.chat {
        ui.invoke_request_avatars();
    } else {
        crate::presentation_avatars::refresh(ui);
    }
}
pub fn publish_video(ui: &AppWindow, frames: &crate::call_video::Frames) {
    if !crate::presentation_call_window::publish_video(frames) {
        show_frames(&ui.global::<CallVideo>(), frames);
    }
}
pub(crate) fn show_frames(global: &CallVideo, frames: &crate::call_video::Frames) {
    let image = |pixels: &Option<std::sync::Arc<crate::photos::Pixels>>| {
        pixels
            .as_ref()
            .map(|p| {
                slint::Image::from_rgba8(slint::SharedPixelBuffer::clone_from_slice(
                    &p.rgba, p.width, p.height,
                ))
            })
            .unwrap_or_default()
    };
    if global.get_local_number() != frames.local_number
        || (frames.local.is_none() && global.get_local().size().width > 0)
    {
        global.set_local(image(&frames.local));
        global.set_local_number(frames.local_number);
    }
    if global.get_remote_number() != frames.remote_number
        || (frames.remote.is_none() && global.get_remote().size().width > 0)
    {
        global.set_remote(image(&frames.remote));
        global.set_remote_number(frames.remote_number);
    }
    global.set_camera_on(frames.camera_on);
    global.set_peer_on(frames.peer_on);
}
#[cfg(test)]
pub(crate) fn check_ui() {
    use i_slint_backend_testing::ElementHandle;
    let ui = AppWindow::new().unwrap();
    let sent = std::rc::Rc::new(std::cell::Cell::new(0));
    let count = sent.clone();
    ui.on_send_message(move |_, _, _| count.set(count.get() + 1));
    ui.set_show_conversation(true);
    ui.show().unwrap();
    ui.set_draft("Synthetic draft must stay here".into());
    ui.set_connection_state(5);
    ui.set_selected_id(77);
    let (commands, mut requests) = mpsc::channel(8);
    let (stop, stopped) = watch::channel(false);
    bind(&ui, commands, stop);
    for width in [520., 800., 1200.] {
        ui.window().set_size(slint::LogicalSize::new(width, 480.));
        for phase in [1, 2, 3, 4, 5, 6] {
            publish(
                &ui,
                &Status {
                    available: true,
                    phase,
                    can_mute: matches!(phase, 3..=5),
                    offer: if phase == 2 {
                        "synthetic-offer".into()
                    } else {
                        String::new()
                    },
                    title: "Synthetic caller with a long Unicode name · 你好".into(),
                    seconds: 125,
                    ..Default::default()
                },
            );
            let panel = ElementHandle::find_by_element_id(&ui, "CallPanel::panel")
                .next()
                .unwrap();
            let p = panel.absolute_position();
            let s = panel.size();
            assert!(
                p.x >= 0. && p.y >= 0. && p.x + s.width <= width + 0.5 && p.y + s.height <= 480.5
            );
            for text in panel.query_descendants().match_type_name("Text").find_all() {
                let t = text.absolute_position();
                let size = text.size();
                assert!(
                    t.x >= p.x - 0.5
                        && t.y >= p.y - 0.5
                        && t.x + size.width <= p.x + s.width + 0.5
                        && t.y + size.height <= p.y + s.height + 0.5
                );
            }
            let circles: Vec<_> =
                ElementHandle::find_by_element_id(&ui, "CallAction::circle").collect();
            let captions: Vec<_> =
                ElementHandle::find_by_element_id(&ui, "CallAction::caption").collect();
            assert_eq!(circles.len(), if phase == 6 { 0 } else { 2 });
            assert_eq!(circles.len(), captions.len());
            for (circle, caption) in circles.into_iter().zip(captions) {
                assert!(
                    circle.absolute_position().y + circle.size().height + 4.
                        <= caption.absolute_position().y,
                    "call labels must sit below the round buttons"
                );
            }
        }
    }
    ui.global::<AudioCall>().set_phase(0);
    ui.set_connection_state(2);
    let button = ElementHandle::find_by_accessible_label(&ui, "Start a voice call")
        .next()
        .unwrap();
    assert_eq!(button.accessible_enabled(), Some(true));
    workflow_tests::click_button(&ui, "Start a voice call");
    assert!(
        ui.get_microphone_dialog(),
        "a click while the connection changes must report the error instead of silently returning"
    );
    assert!(requests.try_recv().is_err());
    ui.invoke_close_microphone_dialog();
    ui.set_connection_state(5);
    ui.set_voice_phase(1);
    workflow_tests::click_button(&ui, "Start a voice call");
    assert!(ui.get_microphone_dialog());
    assert!(ui.get_audio_error().contains("voice message"));
    assert!(requests.try_recv().is_err());
    ui.invoke_close_microphone_dialog();
    ui.set_voice_phase(0);
    ui.global::<AudioCall>().invoke_action(0);
    assert!(matches!(requests.try_recv().unwrap(), Command::Start(77)));
    ui.global::<AudioCall>().invoke_action(0);
    assert!(
        requests.try_recv().is_err(),
        "a second click cannot enqueue or cancel another call"
    );
    assert!(!ui.global::<AudioCall>().get_shown());
    assert_eq!(
        ElementHandle::find_by_accessible_label(&ui, "Message draft")
            .next()
            .unwrap()
            .accessible_enabled(),
        Some(true),
        "preparation does not block typing"
    );
    assert_eq!(
        ElementHandle::find_by_element_type_name(&ui, "CallPanel").count(),
        0
    );
    let button = ElementHandle::find_by_accessible_label(&ui, "Start a voice call")
        .next()
        .unwrap();
    assert_eq!(
        button.accessible_enabled(),
        Some(false),
        "a double click must not cancel the check or start another call"
    );
    workflow_tests::click_button(&ui, "Cancel audio check");
    assert!(
        *stopped.borrow(),
        "audio readiness can be cancelled without a call dialog"
    );
    assert!(requests.try_recv().is_err());
    publish(
        &ui,
        &Status {
            error: Some(calling::Error::Audio(crate::voice_recorder::Error::NoInput)),
            ..Default::default()
        },
    );
    assert!(ui.get_microphone_dialog());
    assert_eq!(
        ElementHandle::find_by_element_type_name(&ui, "CallPanel").count(),
        0
    );
    ui.invoke_close_microphone_dialog();
    publish(
        &ui,
        &Status {
            available: true,
            error: Some(calling::Error::Audio(crate::voice_recorder::Error::NoInput)),
            ..Default::default()
        },
    );
    assert!(
        !ui.get_microphone_dialog(),
        "availability refresh cannot reopen a dismissed warning"
    );
    assert_eq!(
        ElementHandle::find_by_element_type_name(&ui, "CallPanel").count(),
        0
    );
    for error in [
        calling::Error::Audio(crate::voice_recorder::Error::Permission),
        calling::Error::Audio(crate::voice_recorder::Error::Device),
        calling::Error::Audio(crate::voice_recorder::Error::Disabled),
        calling::Error::Audio(crate::voice_recorder::Error::Unresponsive),
        calling::Error::Video(crate::call_video::Error::NoCamera),
        calling::Error::Video(crate::call_video::Error::Permission),
        calling::Error::Video(crate::call_video::Error::Codec),
        calling::Error::Video(crate::call_video::Error::Unresponsive),
        calling::Error::Unavailable,
        calling::Error::Offline,
        calling::Error::Network,
    ] {
        publish(
            &ui,
            &Status {
                phase: 2,
                ..Default::default()
            },
        );
        publish(
            &ui,
            &Status {
                error: Some(error),
                ..Default::default()
            },
        );
        assert_eq!(ui.get_audio_error(), error.label());
        assert!(ui.get_microphone_dialog());
        assert_eq!(
            ElementHandle::find_by_element_type_name(&ui, "CallPanel").count(),
            0
        );
        ui.invoke_close_microphone_dialog();
    }
    ui.global::<AudioCall>().set_offer("synthetic-offer".into());
    for (action, expected) in [(1, 1), (2, 2), (4, 4), (5, 5)] {
        if action == 1 {
            ui.global::<AudioCall>().set_phase(1);
        }
        if action == 2 {
            ui.global::<AudioCall>().set_phase(1);
        }
        if action == 4 {
            ui.global::<AudioCall>().set_phase(5);
            ui.global::<AudioCall>().set_can_mute(true);
        }
        if action == 5 {
            ui.global::<AudioCall>().set_phase(6);
        }
        ui.global::<AudioCall>().invoke_action(action);
        let got = match requests.try_recv().unwrap() {
            Command::Answer(id) => {
                assert_eq!(id, "synthetic-offer");
                1
            }
            Command::Decline(id) => {
                assert_eq!(id, "synthetic-offer");
                2
            }
            Command::Mute => 4,
            Command::Dismiss(_) => 5,
            _ => 0,
        };
        assert_eq!(got, expected);
    }
    ui.global::<AudioCall>().set_phase(5);
    let mute = ElementHandle::find_by_accessible_label(&ui, "Mute")
        .next()
        .unwrap();
    for _ in 0..8 {
        mute.invoke_accessible_default_action();
    }
    ElementHandle::find_by_accessible_label(&ui, "End call")
        .next()
        .unwrap()
        .invoke_accessible_default_action();
    assert!(
        *stopped.borrow(),
        "hangup is independent of queued commands"
    );
    for _ in 0..8 {
        assert!(matches!(requests.try_recv().unwrap(), Command::Mute));
    }
    assert!(requests.try_recv().is_err());
    ui.invoke_focus_composer();
    for pressed in [true, false] {
        ui.window().dispatch_event(if pressed {
            slint::platform::WindowEvent::KeyPressed {
                text: slint::platform::Key::Return.into(),
            }
        } else {
            slint::platform::WindowEvent::KeyReleased {
                text: slint::platform::Key::Return.into(),
            }
        });
    }
    assert_eq!(
        sent.get(),
        0,
        "Enter in the active call cannot send the hidden draft"
    );
    for _ in 0..12 {
        for key in [slint::platform::Key::Tab, slint::platform::Key::Return] {
            let text: slint::SharedString = key.into();
            ui.window()
                .dispatch_event(slint::platform::WindowEvent::KeyPressed { text: text.clone() });
            ui.window()
                .dispatch_event(slint::platform::WindowEvent::KeyReleased { text });
        }
    }
    assert_eq!(
        sent.get(),
        0,
        "tabbing through a call must not reach a hidden send control"
    );
    publish(
        &ui,
        &Status {
            phase: 6,
            error: Some(calling::Error::Audio(crate::voice_recorder::Error::NoInput)),
            ..Default::default()
        },
    );
    assert!(ui.get_microphone_dialog());
    ui.invoke_close_microphone_dialog();
    slint::platform::update_timers_and_animations();
    for pressed in [true, false] {
        ui.window().dispatch_event(if pressed {
            slint::platform::WindowEvent::KeyPressed {
                text: slint::platform::Key::Return.into(),
            }
        } else {
            slint::platform::WindowEvent::KeyReleased {
                text: slint::platform::Key::Return.into(),
            }
        });
    }
    assert_eq!(
        sent.get(),
        0,
        "closing a microphone warning must return focus to the call"
    );
    assert_eq!(ui.get_draft().as_str(), "Synthetic draft must stay here");
    // The keyboard traversal above can activate call controls as well as focus them.
    while requests.try_recv().is_ok() {}
    publish(&ui, &Status::default());
    assert_eq!(ui.get_error_message().as_str(), "");
    assert!(!ui.get_own_editor_open());
    assert!(!ui.get_microphone_dialog());
    assert!(!ui.get_settings_open(), "call traversal opened settings");
    assert!(
        !ui.get_contact_info_open(),
        "call traversal opened contact info"
    );
    assert!(!ui.get_new_chat_open(), "call traversal opened new chat");
    workflow_tests::click_button(&ui, "Start a video call");
    assert!(matches!(
        requests.try_recv().unwrap(),
        Command::StartVideo(77)
    ));
    assert!(ui.global::<AudioCall>().get_video());
    assert!(!ui.global::<AudioCall>().get_shown());
    for width in [520., 800., 1200.] {
        ui.window().set_size(slint::LogicalSize::new(width, 480.));
        publish(
            &ui,
            &Status {
                phase: 5,
                video: true,
                can_mute: true,
                title: "Synthetic video caller · 你好".into(),
                ..Default::default()
            },
        );
        publish_video(
            &ui,
            &crate::call_video::Frames {
                local: Some(std::sync::Arc::new(crate::fixtures::video_pixels(0.))),
                remote: Some(std::sync::Arc::new(crate::fixtures::video_pixels(1.5))),
                camera_on: true,
                peer_on: true,
                local_number: 1,
                remote_number: 1,
            },
        );
        let stage = ElementHandle::find_by_element_id(&ui, "VideoCallStage::stage")
            .next()
            .unwrap();
        let p = stage.absolute_position();
        let s = stage.size();
        assert!(p.x >= 0. && p.y >= 0. && p.x + s.width <= width + 0.5 && p.y + s.height <= 480.5);
        let remote = stage
            .query_descendants()
            .match_id("VideoCallStage::remote-area")
            .find_first()
            .unwrap();
        let preview = remote
            .query_descendants()
            .match_id("VideoCallStage::self-preview")
            .find_first()
            .unwrap();
        let r = remote.absolute_position();
        let rs = remote.size();
        let image = remote
            .query_descendants()
            .match_id("VideoCallStage::remote-video")
            .find_first()
            .unwrap();
        assert_eq!(image.size(), rs, "remote video uses the whole stage");
        let l = preview.absolute_position();
        let ls = preview.size();
        assert!(
            l.x >= r.x
                && l.y >= r.y
                && l.x + ls.width <= r.x + rs.width
                && l.y + ls.height <= r.y + rs.height
        );
        for text in stage.query_descendants().match_type_name("Text").find_all() {
            let t = text.absolute_position();
            let ts = text.size();
            assert!(
                t.x >= p.x - 0.5
                    && t.y >= p.y - 0.5
                    && t.x + ts.width <= p.x + s.width + 0.5
                    && t.y + ts.height <= p.y + s.height + 0.5
            );
        }
    }
    workflow_tests::click_button(&ui, "Camera off");
    assert!(matches!(requests.try_recv().unwrap(), Command::Camera));
    workflow_tests::click_button(&ui, "End call");
    assert!(*stopped.borrow());
    assert_eq!(sent.get(), 0);
    publish(&ui, &Status::default());
    publish_video(&ui, &crate::call_video::Frames::default());
    ui.hide().unwrap();
}

#[cfg(test)]
#[path = "presentation_calling_tests.rs"]
pub(crate) mod workflow_tests;
