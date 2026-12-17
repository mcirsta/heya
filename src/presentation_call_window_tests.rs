//! Synthetic calls in their own window, on the test and CPU backends.
use super::*;
use crate::{
    calling::{Command, Status},
    presentation_calling::{bind, publish, publish_video as show, workflow_tests::click_button},
};
use i_slint_backend_testing::ElementHandle;
use std::sync::Arc;
use tokio::sync::{mpsc, watch};

pub(crate) fn status(phase: i32) -> Status {
    Status {
        chat: 7,
        phase,
        available: true,
        can_mute: matches!(phase, 3..=5),
        title: "Synthetic caller · 你好".into(),
        seconds: 125,
        video: true,
        ..Default::default()
    }
}
pub(crate) fn frames(remote: crate::photos::Pixels) -> Frames {
    Frames {
        local: Some(Arc::new(crate::fixtures::video_pixels(0.))),
        remote: Some(Arc::new(remote)),
        camera_on: true,
        peer_on: true,
        local_number: 1,
        remote_number: 1,
    }
}
/// A phone held upright.
pub(crate) fn portrait() -> crate::photos::Pixels {
    crate::call_video::rotate(crate::fixtures::video_pixels(1.5), 1)
}
fn panels(ui: &AppWindow) -> usize {
    ElementHandle::find_by_element_type_name(ui, "CallPanel").count()
}
fn element(window: &CallWindow, id: &str) -> ElementHandle {
    ElementHandle::find_by_element_id(window, &format!("CallWindow::{id}"))
        .next()
        .unwrap()
}

#[test]
fn a_video_call_has_its_own_window() {
    i_slint_backend_testing::init_no_event_loop();
    let ui = AppWindow::new().unwrap();
    ui.window().set_size(slint::LogicalSize::new(1200., 800.));
    ui.set_show_conversation(true);
    ui.set_connection_state(5);
    ui.set_selected_id(77);
    ui.show().unwrap();
    let (commands, mut requests) = mpsc::channel(8);
    let (stop, stopped) = watch::channel(false);
    bind(&ui, commands, stop);
    let call = ui.global::<AudioCall>();
    call.set_separate(true);

    // Preparing stays in the header, and an incoming call rings in the main window.
    publish(&ui, &status(2));
    assert!(current().is_none());
    assert_eq!(panels(&ui), 0);
    publish(&ui, &status(1));
    assert!(current().is_none());
    assert_eq!(panels(&ui), 1);

    publish(&ui, &status(3));
    let window = current().expect("a call opens its own window");
    assert_eq!(panels(&ui), 0, "the chats stay usable");
    assert!(!call.get_shown());
    assert!(window.window().is_visible());
    assert_eq!(window.global::<AudioCall>().get_phase(), 3);
    show(&ui, &frames(portrait()));
    publish(&ui, &status(5));
    let video = window.global::<CallVideo>();
    assert_eq!(video.get_remote().size().height, 640);
    assert_eq!(ui.global::<CallVideo>().get_remote().size().width, 0);

    for (width, height) in [(300., 260.), (420., 700.), (760., 520.), (2560., 1440.)] {
        window
            .window()
            .set_size(slint::LogicalSize::new(width, height));
        let picture = element(&window, "remote-video").size();
        assert_eq!((picture.width, picture.height), (width, height));
        let top = element(&window, "top");
        assert_eq!(top.absolute_position().y, 0.);
        assert_eq!(top.size().height, 44.);
        let bar = element(&window, "buttons");
        let (b, s) = (bar.absolute_position(), bar.size());
        assert!(b.x >= 0. && b.x + s.width <= width && b.y + s.height <= height);
        for (right, bottom) in [(true, true), (false, true), (false, false), (true, false)] {
            window.set_self_right(right);
            window.set_self_bottom(bottom);
            let me = element(&window, "self-view");
            let (p, m) = (me.absolute_position(), me.size());
            assert!(p.x >= 0. && p.x + m.width <= width, "{width}x{height}");
            assert!(p.y >= 44. && p.y + m.height <= height, "{width}x{height}");
            assert!(
                p.x + m.width <= b.x
                    || p.x >= b.x + s.width
                    || p.y + m.height <= b.y
                    || p.y >= b.y + s.height,
                "the self-view covers the buttons at {width}x{height}"
            );
        }
        window.set_self_right(true);
        window.set_self_bottom(true);
    }

    // Dragged near the opposite corner, the self-view settles there.
    window
        .window()
        .set_size(slint::LogicalSize::new(760., 520.));
    let me = element(&window, "self-view");
    let from = me.absolute_position();
    use slint::platform::{PointerEventButton::Left, WindowEvent};
    let at = |x, y| slint::LogicalPosition::new(x, y);
    let start = at(from.x + 20., from.y + 20.);
    window
        .window()
        .dispatch_event(WindowEvent::PointerMoved { position: start });
    window.window().dispatch_event(WindowEvent::PointerPressed {
        position: start,
        button: Left,
    });
    for position in [at(400., 300.), at(100., 120.)] {
        window
            .window()
            .dispatch_event(WindowEvent::PointerMoved { position });
    }
    window
        .window()
        .dispatch_event(WindowEvent::PointerReleased {
            position: at(100., 120.),
            button: Left,
        });
    assert!(!window.get_self_right() && !window.get_self_bottom());
    assert_eq!(me.absolute_position().x, 12.);

    // Idle controls go once the picture runs, and any movement brings them back.
    assert!(window.get_controls());
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_secs(4));
    assert!(!window.get_controls());
    window.window().dispatch_event(WindowEvent::PointerMoved {
        position: at(380., 200.),
    });
    assert!(window.get_controls());
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_secs(4));
    let mut camera_off = frames(portrait());
    camera_off.peer_on = false;
    camera_off.remote = None;
    show(&ui, &camera_off);
    assert!(
        window.get_controls(),
        "without a picture the controls stay visible"
    );

    let press = |label: &str| {
        ElementHandle::find_by_accessible_label(&window, label)
            .next()
            .unwrap_or_else(|| panic!("no {label}"))
            .invoke_accessible_default_action()
    };
    press("Mute");
    assert!(matches!(requests.try_recv().unwrap(), Command::Mute));
    press("Camera off");
    assert!(matches!(requests.try_recv().unwrap(), Command::Camera));
    press("Keep on top");
    press("Fill the window");
    assert!(window.get_on_top() && window.get_fill());
    click_button(&ui, "Show the video call");
    assert!(requests.try_recv().is_err(), "showing it is not a command");
    press("End call");
    assert!(*stopped.borrow());

    // A finished conversation closes it and asks the controller to dismiss it.
    publish(&ui, &status(6));
    assert!(current().is_none());
    assert!(!window.window().is_visible());
    assert_eq!(panels(&ui), 0);
    assert!(matches!(requests.try_recv().unwrap(), Command::Dismiss(_)));
    publish(&ui, &status(0));
    show(&ui, &Frames::default());

    // A failure, or a call nobody answered, still says so in the main window.
    for (connected, error) in [(true, Some(crate::calling::Error::Network)), (false, None)] {
        publish(&ui, &status(3));
        if connected {
            publish(&ui, &status(5));
        }
        assert!(current().is_some());
        publish(&ui, &Status { error, ..status(6) });
        assert!(current().is_none());
        assert_eq!(panels(&ui), 1);
        assert!(requests.try_recv().is_err());
        publish(&ui, &status(0));
        ui.invoke_close_microphone_dialog();
    }

    // Closing the window ends the call.
    publish(&ui, &status(5));
    let window = current().unwrap();
    call.invoke_action(8);
    window.window().dispatch_event(WindowEvent::CloseRequested);
    assert!(*stopped.borrow());
    assert!(!window.window().is_visible());
    publish(&ui, &status(5));
    assert!(
        !window.window().is_visible(),
        "a late update reopens nothing"
    );
    quit();
    assert!(current().is_none());

    // Voice calls, and calls where it is not enabled, stay in the main window.
    publish(
        &ui,
        &Status {
            video: false,
            ..status(5)
        },
    );
    assert!(current().is_none());
    assert_eq!(panels(&ui), 1);
    call.set_separate(false);
    publish(&ui, &status(5));
    assert!(current().is_none());
    assert_eq!(panels(&ui), 1);
}
