//! Explicit settings operations; idle is an async wait, not an OS thread.
use crate::{
    AppWindow, audio_devices,
    downloads::{Control, Error},
    media_process, microphone_test,
    voice_recorder::{self, Progress},
};
use slint::ComponentHandle;
use std::{future::Future, path::PathBuf, pin::Pin, time::Duration};
use tokio::sync::{mpsc, watch};
pub enum Command {
    Devices {
        demo: bool,
    },
    Folder {
        parent: String,
        current: PathBuf,
    },
    DefaultFolder,
    /// Save the startup logs as a ZIP file.
    Logs {
        parent: String,
        picker: crate::downloads_picker::NativePicker,
    },
}
enum Completed {
    Devices(Result<Vec<audio_devices::Device>, voice_recorder::Error>),
    Folder(Result<Option<PathBuf>, Error>),
    Logs(Result<String, Error>),
}
type Job = Pin<Box<dyn Future<Output = Completed> + Send>>;
/// The task also owns the microphone test, so closing Heya stops and reaps it.
pub fn attach(
    ui: &AppWindow,
    runtime: &tokio::runtime::Runtime,
) -> (
    mpsc::Sender<Command>,
    mpsc::Sender<microphone_test::Command>,
    tokio::task::JoinHandle<()>,
) {
    let (tx, rx) = mpsc::channel(4);
    let (test, tests) = mpsc::channel(2);
    let (updates, snapshots) = watch::channel(microphone_test::Snapshot::default());
    let weak = ui.as_weak();
    let stop = test.clone().downgrade();
    let task = runtime.spawn(async move {
        tokio::join!(
            run(weak.clone(), rx),
            microphone_test::run(tests, updates),
            crate::live_presentation::present_latest(weak, snapshots, move |ui, snapshot| {
                publish_test(ui, snapshot, &stop)
            }),
        );
    });
    (tx, test, task)
}

/// A call or closing Settings takes the microphone back from a running test.
fn publish_test(
    ui: &AppWindow,
    snapshot: &microphone_test::Snapshot,
    stop: &mpsc::WeakSender<microphone_test::Command>,
) {
    use microphone_test::{End, Phase};
    let running = snapshot.phase != Phase::Idle;
    if running
        && (!ui.get_settings_open() || ui.global::<crate::ui::AudioCall>().get_phase() != 0)
        && let Some(stop) = stop.upgrade()
    {
        let _ = stop.try_send(microphone_test::Command::Stop);
    }
    let status = match (snapshot.phase, snapshot.ended) {
        (Phase::Asking, _) => "Waiting for permission to use the microphone…",
        (Phase::Opening, _) => "Opening the microphone…",
        _ if snapshot.silent() => {
            "Heya receives only silence from this microphone, so a call would send silence. Check the microphone, its input level and Recording volume."
        }
        (Phase::Listening, _) if snapshot.heard => {
            "Speak and watch the bar: a call sends what reaches it."
        }
        (Phase::Listening, _) => "Listening…",
        (Phase::Idle, Some(End::TimedOut)) => "The test stopped after a minute.",
        (Phase::Idle, Some(End::Refused)) => {
            "Heya may not use the microphone. Allow it in System Settings → Privacy & Security → Microphone."
        }
        (Phase::Idle, Some(End::Failed(voice_recorder::Error::NoInput))) => {
            "No microphone was found. Connect one and refresh devices."
        }
        (Phase::Idle, Some(End::Failed(voice_recorder::Error::Unresponsive))) => {
            "The microphone stopped responding."
        }
        (Phase::Idle, Some(End::Failed(error))) => error.label(),
        (Phase::Idle, Some(End::Stopped) | None) => "",
    };
    let test = ui.global::<crate::ui::MicrophoneTest>();
    test.set_phase(match snapshot.phase {
        Phase::Idle => 0,
        Phase::Asking => 1,
        Phase::Opening => 2,
        Phase::Listening => 3,
    });
    test.set_level(i32::from(snapshot.level));
    test.set_silent(snapshot.silent());
    test.set_status(status.into());
}
async fn run(weak: slint::Weak<AppWindow>, mut commands: mpsc::Receiver<Command>) {
    let mut job: Option<Job> = None;
    let mut control = Control::default();
    loop {
        tokio::select! {
            result = async {
                match &mut job {Some(j)=>j.await,None=>std::future::pending().await}
            } => {
                job=None;
                let _=weak.upgrade_in_event_loop(move|ui|publish(&ui,result));
            }
            command = commands.recv() => {
                let Some(command)=command else {
                    control.cancel();
                    if let Some(job)=job {let _=tokio::time::timeout(Duration::from_secs(3),job).await;}
                    return;
                };
                if job.is_some(){continue;}
                control=Control::default();
                job=Some(Box::pin(execute(command,control.clone())));
            }
        }
    }
}
async fn execute(command: Command, cancel: Control) -> Completed {
    match command {
        Command::Devices { demo } => {
            if demo || cfg!(test) {
                return Completed::Devices(Ok(vec![
                    audio_devices::Device {
                        id: "synthetic-input".into(),
                        name: "Synthetic microphone".into(),
                        input: true,
                    },
                    audio_devices::Device {
                        id: "synthetic-output".into(),
                        name: "Synthetic speakers".into(),
                        input: false,
                    },
                ]));
            }
            Completed::Devices(discover(cancel).await)
        }
        Command::Folder { parent, current } => {
            Completed::Folder(crate::downloads_picker::folder(&parent, &current, &cancel).await)
        }
        Command::DefaultFolder => Completed::Folder(
            crate::local_worker::run(crate::preferences::default_download_directory)
                .await
                .map(Some)
                .map_err(|_| Error::Destination),
        ),
        Command::Logs { parent, picker } => {
            let directory = crate::startup::log_directory();
            Completed::Logs(crate::log_export::export(directory, &picker, &parent, &cancel).await)
        }
    }
}
async fn discover(cancel: Control) -> Result<Vec<audio_devices::Device>, voice_recorder::Error> {
    let mut worker = media_process::Worker::start(
        media_process::Mode::Devices,
        watch::channel(Progress::default()).0,
    )?;
    let result = tokio::select! {
        result=worker.finished()=>result,
        _=cancel.cancelled()=>{worker.stop();worker.finished().await},
    }?;
    match result {
        media_process::Outcome::Devices(devices) => Ok(devices),
        _ => Err(voice_recorder::Error::Device),
    }
}
fn publish(ui: &AppWindow, result: Completed) {
    ui.set_settings_io_busy(false);
    match result {
        Completed::Devices(Ok(devices)) => {
            ui.set_audio_devices(slint::ModelRc::new(slint::VecModel::from(
                devices
                    .into_iter()
                    .map(|d| crate::ui::AudioDeviceRow {
                        id: d.id.into(),
                        name: d.name.into(),
                        input: d.input,
                    })
                    .collect::<Vec<_>>(),
            )));
            ui.set_audio_devices_loaded(true);
        }
        Completed::Devices(Err(_)) => ui.set_settings_status(
            if cfg!(any(target_os = "macos", target_os = "windows")) {
                "Could not list audio devices. Check your connected devices and try Refresh devices."
            } else {
                "Could not list audio devices. Check GStreamer and try Refresh devices."
            }.into(),
        ),
        Completed::Folder(Ok(Some(path))) => {
            ui.invoke_download_folder_ready(path.to_string_lossy().as_ref().into())
        }
        Completed::Folder(Ok(None) | Err(Error::Cancelled)) => {}
        Completed::Folder(Err(_)) => ui.set_settings_status(
            "Could not choose the download folder. Your previous folder is unchanged.".into(),
        ),
        Completed::Logs(Ok(name)) => {
            ui.set_settings_status(format!("Saved the logs as {name}.").into())
        }
        Completed::Logs(Err(Error::Cancelled)) => {}
        Completed::Logs(Err(Error::Unavailable)) => {
            ui.set_settings_status("There are no logs to export.".into())
        }
        Completed::Logs(Err(error)) => {
            eprintln!("Heya: the logs could not be exported.");
            ui.set_settings_status(match error {
                Error::Picker => error.label(),
                _ => "The logs could not be saved. Choose another folder and try again.",
            }.into())
        }
    }
    ui.invoke_audio_devices_ready();
}

/// Clicks the real Settings button in demo mode. The synthetic helper sends
/// exact zeros, so the test must report silence; leaving Settings and calls
/// must take the microphone back.
#[cfg(test)]
pub(crate) fn check_microphone_test_ui(runtime: &tokio::runtime::Runtime) {
    // Builds without call audio have no microphone row.
    if !crate::audio::RECORDING {
        return;
    }
    use crate::presentation_calling::workflow_tests::click_button;
    use i_slint_backend_testing::ElementHandle;
    use std::{cell::Cell, rc::Rc, time::Instant};
    let ui = AppWindow::new().unwrap();
    ui.set_demo_mode(true);
    let _tasks = crate::presentation_preferences::attach(
        &ui,
        runtime,
        crate::preferences::Preferences::default(),
        None,
        "",
    );
    ui.show().unwrap();
    ui.window().set_size(slint::LogicalSize::new(1200., 800.));
    ui.set_settings_open(true);
    ui.set_settings_tab(2);
    let test = ui.global::<crate::ui::MicrophoneTest>();
    // A call owns the microphone: the test is refused before any helper starts.
    // The call panel covers Settings, so use the button's accessible action.
    ui.global::<crate::ui::AudioCall>().set_phase(3);
    ElementHandle::find_by_accessible_label(&ui, "Test microphone")
        .next()
        .unwrap()
        .invoke_accessible_default_action();
    assert_eq!(test.get_phase(), 0);
    assert_eq!(test.get_status(), "End the call to test the microphone.");
    ui.global::<crate::ui::AudioCall>().set_phase(0);
    click_button(&ui, "Test microphone");
    let step = Rc::new(Cell::new(0));
    let tick = step.clone();
    let weak = ui.as_weak();
    let began = Instant::now();
    let timer = slint::Timer::default();
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(10),
        move || {
            let ui = weak.upgrade().unwrap();
            let test = ui.global::<crate::ui::MicrophoneTest>();
            if began.elapsed() > Duration::from_secs(20) {
                slint::quit_event_loop().unwrap();
                return;
            }
            match tick.get() {
                0 if test.get_silent() => {
                    assert_eq!(test.get_phase(), 3);
                    assert!(test.get_status().contains("only silence"));
                    let row = ElementHandle::find_by_element_type_name(&ui, "SettingsRow")
                        .find(|r| {
                            ElementHandle::find_by_accessible_label(&ui, "Microphone level").any(
                                |m| {
                                    let (m, r) =
                                        (m.absolute_position(), (r.absolute_position(), r.size()));
                                    m.y >= r.0.y && m.y <= r.0.y + r.1.height
                                },
                            )
                        })
                        .unwrap();
                    let meter = ElementHandle::find_by_accessible_label(&ui, "Microphone level")
                        .next()
                        .unwrap();
                    let (m, ms, r, rs) = (
                        meter.absolute_position(),
                        meter.size(),
                        row.absolute_position(),
                        row.size(),
                    );
                    assert!(m.x >= r.x - 0.5 && m.x + ms.width <= r.x + rs.width + 0.5);
                    assert!(
                        m.y + ms.height <= r.y + rs.height + 0.5,
                        "meter inside its row"
                    );
                    click_button(&ui, "Stop test");
                    tick.set(1);
                }
                1 if test.get_phase() == 0 => {
                    assert!(test.get_silent(), "the finding stays after stopping");
                    click_button(&ui, "Test microphone");
                    tick.set(2);
                }
                2 if test.get_phase() == 3 => {
                    ui.set_settings_open(false);
                    tick.set(3);
                }
                3 if test.get_phase() == 0 => {
                    tick.set(4);
                    slint::quit_event_loop().unwrap();
                }
                _ => {}
            }
        },
    );
    slint::run_event_loop().unwrap();
    assert_eq!(step.get(), 4, "the microphone test reached every state");
    ui.hide().unwrap();
}
