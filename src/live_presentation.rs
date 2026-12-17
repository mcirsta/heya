//! Presentation of the live adapter's application-owned snapshots.
use crate::{
    AppWindow,
    connection::{Failure, Phase, Request, Snapshot},
    diagnostics,
    messaging::{self, Command},
    presentation, protocol,
};
use slint::{ComponentHandle, Model};
use std::{
    cell::Cell,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Instant,
};

thread_local! {
    // The pending send's request, its input and when the UI accepted it; used
    // only to report a slow save reply.
    static SEND_STARTED: Cell<Option<(i32, i32, Instant)>> = const { Cell::new(None) };
    // The newest unanswered navigation revision, when its first click arrived
    // and how many clicks it absorbed. Only the UI thread uses it.
    static NAVIGATION: Cell<Option<(i32, Instant, u32)>> = const { Cell::new(None) };
}

fn navigation_requested(revision: i32) {
    let (started, clicks) = NAVIGATION
        .get()
        .map_or((Instant::now(), 0), |(_, started, clicks)| {
            (started, clicks)
        });
    NAVIGATION.set(Some((revision, started, clicks + 1)));
}

fn navigation_shown(revision: i32) {
    if let Some((pending, started, clicks)) = NAVIGATION.get()
        && pending == revision
    {
        NAVIGATION.set(None);
        if started.elapsed() >= diagnostics::SLOW {
            diagnostics::report(format_args!(
                "chat navigation took {} ms across {clicks} requests",
                started.elapsed().as_millis()
            ));
        }
    }
}
use tokio::{
    runtime::Runtime,
    sync::{mpsc, watch},
    task::JoinHandle,
};

// A busy UI (for example during a resize) needs one pending callback per
// snapshot stream, not a callback for every history/receipt update. The callback
// reads the newest value; no account content is copied into the event queue.
pub(crate) async fn present_latest<T: Clone + Send + Sync + 'static>(
    weak: slint::Weak<AppWindow>,
    mut snapshots: watch::Receiver<T>,
    apply: impl Fn(&AppWindow, &T) + Send + Sync + 'static,
) {
    let pending = Arc::new(AtomicBool::new(false));
    let apply = Arc::new(apply);
    while snapshots.changed().await.is_ok() {
        if pending.swap(true, Ordering::AcqRel) {
            continue;
        }
        let latest = snapshots.clone();
        let pending = pending.clone();
        let apply = apply.clone();
        let scheduled = Instant::now();
        if weak
            .upgrade_in_event_loop(move |ui| {
                let started = Instant::now();
                // Clear before reading: updates arriving during/after this read
                // must be able to schedule the next callback.
                pending.store(false, Ordering::Release);
                // Views and QR buffers are shared immutable data. Release the
                // watch lock before updating Slint so producers never wait for
                // UI layout while publishing the next snapshot.
                let snapshot = latest.borrow().clone();
                let step = diagnostics::ui_step(std::any::type_name::<T>());
                apply(&ui, &snapshot);
                drop(step);
                // A long wait means other event-loop work froze the window.
                let (waited, applied) = (started - scheduled, started.elapsed());
                if waited >= 2 * diagnostics::SLOW_UI || applied >= diagnostics::SLOW_UI {
                    diagnostics::report(format_args!(
                        "UI update {} waited {} ms, applied in {} ms",
                        std::any::type_name::<T>(),
                        waited.as_millis(),
                        applied.as_millis()
                    ));
                }
            })
            .is_err()
        {
            break;
        }
    }
}

pub(crate) fn publish(ui: &AppWindow, snapshot: &Snapshot) {
    let state = match snapshot.phase {
        Phase::Idle => 0,
        Phase::Opening | Phase::WaitingForKeyStore => 1,
        Phase::Connecting => 2,
        Phase::Qr => 3,
        Phase::Pairing => 4,
        Phase::Connected => 5,
        Phase::Reconnecting => 6,
        Phase::Stopping => 7,
        Phase::Stopped => 8,
        Phase::Failed(_) => 9,
    };
    if ui.get_connection_state() != state {
        // Only fixed lifecycle names: never credentials, JIDs, message text or QR data.
        eprintln!("Heya connection: {:?}", snapshot.phase);
    }
    ui.set_connection_can_relink(matches!(
        snapshot.phase,
        Phase::Failed(Failure::LoggedOut | Failure::ArchiveIdentity)
    ));
    if matches!(snapshot.phase, Phase::Opening | Phase::WaitingForKeyStore)
        && ui.get_connection_waiting_key_store() != (snapshot.phase == Phase::WaitingForKeyStore)
    {
        eprintln!("Heya storage: {:?}", snapshot.phase);
    }
    ui.set_connection_waiting_key_store(snapshot.phase == Phase::WaitingForKeyStore);
    if state != 5 {
        crate::presentation_presence::clear(ui);
    }
    ui.set_connection_error(match snapshot.phase {
        Phase::Failed(failure) => failure.message().into(),
        _ => "".into(),
    });
    ui.set_connection_blocked(matches!(
        snapshot.phase,
        Phase::Failed(
            Failure::Shutdown | Failure::LoggedOut | Failure::Outdated | Failure::ArchiveIdentity
        )
    ));
    ui.set_connection_state(state);
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    crate::tray::set_connection(crate::tray::Connection::from_state(
        state,
        ui.get_connection_can_relink(),
    ));
    // Once a code is shown, the pairing screen stays between codes, while the
    // backend fetches new ones and after errors, until linking succeeds or
    // the user works offline.
    if matches!(snapshot.phase, Phase::Qr | Phase::Pairing) {
        ui.set_linking(true);
    } else if snapshot.phase == Phase::Connected {
        ui.set_linking(false);
        ui.set_unlinked_offline(false);
    }
    if ui.get_archive_ready()
        && !ui.get_linking()
        && (snapshot.phase == Phase::Connected || ui.get_chats().row_count() > 0)
    {
        ui.set_live_chat_view(true);
    }
    if matches!(
        snapshot.phase,
        Phase::Qr | Phase::Pairing | Phase::Failed(Failure::ArchiveIdentity)
    ) {
        ui.set_live_chat_view(false);
    }
    ui.set_qr_seconds(snapshot.seconds_left as i32);
    ui.set_pairing_qr(
        snapshot
            .qr
            .as_ref()
            .map_or_else(slint::Image::default, |qr| {
                let pixels = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
                    &qr.pixels, qr.width, qr.width,
                );
                slint::Image::from_rgba8(pixels)
            }),
    );
    crate::notifications::open_pending_chat(ui);
}

pub(crate) fn bind(ui: &AppWindow, requests: watch::Sender<Request>) {
    ui.on_connect_account({
        let requests = requests.clone();
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade()
                && !ui.get_connection_blocked()
                && !ui.get_storage_first_run()
                && !ui.get_storage_busy()
                && !matches!(ui.get_connection_state(), 1..=7)
            {
                requests.send_replace(Request::Connect);
                publish(&ui, &Snapshot::new(Phase::Opening));
            }
        }
    });
    ui.on_relink_account({
        let requests = requests.clone();
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade()
                && ui.get_connection_can_relink()
            {
                requests.send_replace(Request::Relink);
                ui.set_linking(true);
                ui.set_live_chat_view(false);
                publish(&ui, &Snapshot::new(Phase::Opening));
            }
        }
    });
    ui.on_logout_account({
        let requests = requests.clone();
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade()
                && ui.get_connection_state() == 5
            {
                requests.send_replace(Request::Logout);
                publish(&ui, &Snapshot::new(Phase::Stopping));
            }
        }
    });
    // The status menu's "Link with QR code…": a revoked session relinks;
    // credentials replaced earlier only need pairing, which Connect starts.
    ui.on_link_with_qr({
        let weak = ui.as_weak();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            if ui.get_connection_can_relink() {
                ui.invoke_relink_account();
            } else {
                ui.invoke_connect_account();
                if ui.get_connection_state() == 1 {
                    ui.set_linking(true);
                    ui.set_live_chat_view(false);
                }
            }
        }
    });
    // Leaves the pairing screen for the saved chats. Only this choice, or
    // Disconnect while linking, ends `linking` before linking does.
    ui.on_work_offline({
        let weak = ui.as_weak();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            if matches!(ui.get_connection_state(), 1..=6) {
                ui.invoke_disconnect_account();
            } else {
                ui.set_linking(false);
                ui.set_unlinked_offline(true);
                if ui.get_archive_ready() && ui.get_chats().row_count() > 0 {
                    ui.set_live_chat_view(true);
                }
            }
        }
    });
    let weak = ui.as_weak();
    ui.on_disconnect_account(move || {
        requests.send_replace(Request::Disconnect);
        if let Some(ui) = weak.upgrade() {
            if ui.get_linking() {
                ui.set_linking(false);
                ui.set_unlinked_offline(true);
            }
            publish(&ui, &Snapshot::new(Phase::Stopping));
        }
    });
}

pub fn attach(
    ui: &AppWindow,
    runtime: &Runtime,
    offline: bool,
    preferences: watch::Receiver<crate::preferences::Preferences>,
    change_storage: Option<crate::storage::Mode>,
    // Data that should have been deleted is left: open nothing.
    blocked: bool,
) -> JoinHandle<()> {
    let (requests, mut receiver) = watch::channel(Request::Idle);
    if !blocked {
        requests.send_replace(Request::startup(
            offline,
            preferences.borrow().connect_automatically,
        ));
    }
    let desired = receiver.clone();
    let (updates, snapshots) = watch::channel(Snapshot::new(Phase::Idle));
    publish(ui, &snapshots.borrow());
    bind(ui, requests);
    ui.set_selected_id(0);
    ui.set_chat_title("Select a conversation".into());
    crate::presentation_presence::clear(ui);
    let (own_account_sources, own_account_rx) = watch::channel(None);
    let own_account =
        crate::presentation_own_account::attach(ui, own_account_rx, preferences.clone());
    let (archives, archive_rx) = watch::channel(None);
    let contact_info = crate::presentation_contact_info::attach(ui, archive_rx.clone());
    let (upload_sources, upload_rx) = watch::channel(None);
    let (upload_commands, uploads) =
        crate::presentation_attachments::attach(ui, archive_rx.clone(), upload_rx.clone(), false);
    let voice = crate::presentation_voice::attach(
        ui,
        archive_rx.clone(),
        upload_rx,
        upload_commands,
        false,
        preferences.clone(),
    );
    let (download_sources, download_rx) = watch::channel(None);
    let pdf_viewer = crate::presentation_pdf::attach(ui, archive_rx.clone(), download_rx.clone());
    let downloads = crate::presentation_downloads::attach(
        ui,
        archive_rx.clone(),
        download_rx,
        preferences.clone(),
    );
    let (history_sources, history_source_rx) = watch::channel(None);
    let (chat_sources, chat_source_rx) = watch::channel(None);
    let (video_sources, video_source_rx) = watch::channel(None);
    let (call_sources, call_source_rx) = watch::channel(None);
    let calling = crate::presentation_calling::attach(
        ui,
        archive_rx.clone(),
        call_source_rx,
        preferences.clone(),
    );
    let video_task = crate::presentation_video::attach(
        ui,
        archive_rx.clone(),
        video_source_rx,
        false,
        preferences.clone(),
    );
    let (audio_sources, audio_source_rx) = watch::channel(None);
    let audio_task = crate::presentation_audio::attach(
        ui,
        archive_rx.clone(),
        audio_source_rx,
        false,
        preferences.clone(),
    );
    let (presence_updates, presence_snapshots) =
        watch::channel(crate::presence::Snapshot::default());
    let presence_selected = crate::presentation_presence::bind(ui, presence_snapshots.clone());
    let presence_weak = ui.as_weak();
    let avatar_demand = crate::presentation_avatars::bind(ui);
    let avatar_archive = archive_rx.clone();
    let message_image_archive = archive_rx.clone();
    let photo_archive = archive_rx.clone();
    let photo_demand = crate::presentation_photos::bind(ui);
    let photo_fetch_demand = photo_demand.clone();
    let (photo_updates, photo_snapshots) =
        watch::channel(Arc::new(crate::photos::Snapshot::default()));
    let photo_weak = ui.as_weak();
    let message_image_demand = crate::presentation_content::bind_images(ui);
    let (message_image_updates, message_image_snapshots) =
        watch::channel(crate::message_thumbnails::Snapshot::default());
    let image_weak = ui.as_weak();
    let (avatar_updates, avatar_snapshots) = watch::channel(crate::avatars::Snapshot::default());
    let (commands, command_rx) = mpsc::channel(256);
    let (views, view_rx) = watch::channel(messaging::Snapshot::empty());
    let badge = crate::taskbar_badge::run(ui.as_weak(), view_rx.clone());
    let notify = crate::notifications::run(ui.as_weak(), view_rx.clone(), preferences.clone());
    bind_messages(ui, commands);
    let weak = ui.as_weak();
    let message_weak = weak.clone();
    let avatar_weak = weak.clone();
    runtime.spawn(async move {
        if let Some(mode) = change_storage {
            let result = crate::local_worker::run(move || crate::storage::change_mode(mode))
                .await
                .unwrap_or(Err(crate::connection::Failure::StorageConversion));
            let state = crate::local_worker::run(crate::storage::status)
                .await
                .unwrap_or(Err(crate::connection::Failure::DataDirectory));
            let succeeded = result.is_ok();
            let update = weak.clone();
            let _ = update.upgrade_in_event_loop(move |ui| {
                if let Ok(state) = state {
                    ui.set_storage_encrypted(state.mode == crate::storage::Mode::Encrypted);
                }
                crate::presentation_storage::complete(&ui, result.map(|s| s.mode));
            });
            if !succeeded {
                // Do not automatically open or send anything after a failed conversion.
                receiver.borrow_and_update();
            }
        }
        let presentation = present_latest(weak, snapshots, move |ui, snapshot| {
            if matches!(*desired.borrow(), Request::Disconnect | Request::Logout)
                && matches!(
                    snapshot.phase,
                    Phase::Opening
                        | Phase::WaitingForKeyStore
                        | Phase::Connecting
                        | Phase::Qr
                        | Phase::Pairing
                        | Phase::Connected
                        | Phase::Reconnecting
                )
            {
                publish(ui, &Snapshot::new(Phase::Stopping));
            } else {
                publish(ui, snapshot);
            }
        });
        let message_presentation = present_latest(message_weak, view_rx, publish_messages);
        let avatar_presentation = present_latest(
            avatar_weak,
            avatar_snapshots,
            crate::presentation_avatars::publish,
        );
        tokio::join!(
            protocol::run(
                receiver,
                updates,
                archives,
                protocol::LiveServices {
                    own_account_sources,
                    chat_sources,
                    preferences: preferences.clone(),
                    avatar_demand: avatar_demand.clone(),
                    photo_demand: photo_fetch_demand,
                    thumbnail_demand: message_image_demand.clone(),
                    audio_sources,
                    video_sources,
                    call_sources,
                    history_sources,
                    download_sources,
                    upload_sources,
                    presence: crate::presence::Channels {
                        selected: presence_selected,
                        snapshots: presence_updates
                    },
                }
            ),
            present_latest(
                presence_weak,
                presence_snapshots,
                crate::presentation_presence::publish
            ),
            crate::photos::present(photo_archive, photo_demand, photo_updates),
            present_latest(
                photo_weak,
                photo_snapshots,
                crate::presentation_photos::publish
            ),
            messaging::run_with_chat_sources(
                archive_rx,
                command_rx,
                views,
                history_source_rx,
                preferences.clone(),
                chat_source_rx
            ),
            audio_task,
            video_task,
            calling,
            downloads,
            pdf_viewer,
            uploads,
            voice,
            crate::avatars::present(avatar_archive, avatar_demand, avatar_updates),
            crate::message_thumbnails::present(
                message_image_archive,
                message_image_demand,
                message_image_updates
            ),
            present_latest(
                image_weak,
                message_image_snapshots,
                crate::presentation_content::publish_images
            ),
            avatar_presentation,
            presentation,
            message_presentation,
            contact_info,
            badge,
            notify,
            own_account
        );
    })
}

pub(crate) fn enqueue(ui: &AppWindow, commands: &mpsc::Sender<Command>, command: Command) -> bool {
    if commands.try_send(command).is_err() {
        ui.invoke_show_error("Heya is busy. Your text is still here; please try again.".into());
        false
    } else {
        true
    }
}

pub(crate) fn bind_messages(ui: &AppWindow, commands: mpsc::Sender<Command>) {
    ui.on_manage_chat({
        let weak = ui.as_weak();
        let tx = commands.clone();
        move |chat, action| {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let Some(action) = crate::chat_management::Action::from_menu(action) else {
                return;
            };
            if ui.get_connection_state() != 5 || ui.get_chat_management_busy() {
                return;
            }
            if enqueue(&ui, &tx, Command::ManageChat { chat, action }) {
                ui.set_chat_management_busy(true);
                if ui.get_contact_info_open() {
                    ui.set_contact_info_management_status("Updating chat…".into());
                }
            } else if ui.get_contact_info_open() {
                ui.set_contact_info_management_status("Heya is busy. Please try again.".into());
            }
        }
    });
    ui.on_change_chat_folder({
        let weak = ui.as_weak();
        let tx = commands.clone();
        move |archived| {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let revision = ui.get_live_revision() + 1;
            if enqueue(
                &ui,
                &tx,
                Command::Folder {
                    archived,
                    previous: ui.get_selected_id(),
                    draft: ui.get_draft().into(),
                    draft_version: ui.get_draft_revision(),
                    revision,
                },
            ) {
                ui.set_live_revision(revision);
                navigation_requested(revision);
                ui.set_query("".into());
                if ui.get_message_search_open() {
                    ui.invoke_close_message_search();
                }
                ui.set_message_search_all(false);
                ui.set_unread_only(false);
            }
        }
    });
    let timer = std::rc::Rc::new(slint::Timer::default());
    ui.on_read_visible({
        let weak = ui.as_weak();
        let tx = commands.clone();
        move || {
            timer.stop();
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let message = ui.get_read_visible_message();
            if message <= 0 {
                return;
            }
            let (chat, revision) = (ui.get_selected_id(), ui.get_live_revision());
            let weak = weak.clone();
            let tx = tx.clone();
            timer.start(
                slint::TimerMode::SingleShot,
                std::time::Duration::from_millis(200),
                move || {
                    if let Some(ui) = weak.upgrade()
                        && ui.get_selected_id() == chat
                        && ui.get_live_revision() == revision
                        && ui.get_read_visible_message() == message
                    {
                        enqueue(
                            &ui,
                            &tx,
                            Command::ReadVisible {
                                chat,
                                message,
                                revision,
                            },
                        );
                    }
                },
            );
        }
    });
    crate::presentation_actions::bind(ui, {
        let tx = commands.clone();
        move |command| tx.try_send(Command::Action(command)).is_ok()
    });
    ui.on_select_chat({
        let weak = ui.as_weak();
        let tx = commands.clone();
        move |id| {
            if let Some(ui) = weak.upgrade() {
                let revision = ui.get_live_revision() + 1;
                if enqueue(
                    &ui,
                    &tx,
                    Command::Select {
                        id,
                        previous: ui.get_selected_id(),
                        draft: ui.get_draft().into(),
                        draft_version: ui.get_draft_revision(),
                        revision,
                    },
                ) {
                    ui.set_live_revision(revision);
                    navigation_requested(revision);
                    if ui.get_message_search_open() {
                        ui.invoke_close_message_search();
                    }
                    ui.set_message_search_all(false);
                    ui.invoke_reveal_chat();
                }
            }
        }
    });
    ui.on_draft_edited({
        let weak = ui.as_weak();
        let tx = commands.clone();
        move |text| {
            if let Some(ui) = weak.upgrade() {
                ui.set_draft_revision(ui.get_draft_revision() + 1);
                enqueue(
                    &ui,
                    &tx,
                    Command::Draft(ui.get_selected_id(), text.into(), ui.get_draft_revision()),
                );
                // Typing in the open chat means the user is looking at it: check
                // again in case an arrival's own read check was missed.
                ui.invoke_read_visible();
            }
        }
    });
    crate::presentation_navigation::bind_live(ui, commands.clone());
    ui.on_search_chats({
        let weak = ui.as_weak();
        let tx = commands.clone();
        move |query| {
            if let Some(ui) = weak.upgrade() {
                enqueue(&ui, &tx, Command::Search(query.into()));
            }
        }
    });
    ui.on_filter_unread({
        let weak = ui.as_weak();
        let tx = commands.clone();
        move |unread| {
            if let Some(ui) = weak.upgrade() {
                enqueue(&ui, &tx, Command::Unread(unread));
            }
        }
    });
    ui.on_fetch_phone_history({
        let weak = ui.as_weak();
        let tx = commands.clone();
        move || {
            if let Some(ui) = weak.upgrade() {
                enqueue(
                    &ui,
                    &tx,
                    Command::FetchPhone {
                        chat: ui.get_selected_id(),
                        revision: ui.get_live_revision(),
                    },
                );
            }
        }
    });
    ui.on_load_older({
        let weak = ui.as_weak();
        let tx = commands.clone();
        move |chat, request| {
            weak.upgrade().is_some_and(|ui| {
                let revision = ui.get_live_revision();
                enqueue(
                    &ui,
                    &tx,
                    Command::Older {
                        chat,
                        request,
                        revision,
                    },
                )
            })
        }
    });
    ui.on_new_chat({
        let weak = ui.as_weak();
        let tx = commands.clone();
        move |phone| {
            if let Some(ui) = weak.upgrade() {
                if crate::domain::phone_number(&phone).is_none() {
                    ui.set_new_chat_error(
                        "Enter a valid phone number with its country code.".into(),
                    );
                    return;
                }
                if submit_new_chat(&ui, &tx, phone.into(), String::new()) {
                    ui.set_new_chat_open(false);
                } else {
                    ui.set_new_chat_error("Heya is busy. Please try again.".into());
                }
            }
        }
    });
    ui.on_open_linked_chat({
        let weak = ui.as_weak();
        let tx = commands.clone();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let phone = ui.get_linked_chat_phone();
            if phone.is_empty() {
                return;
            }
            if ui.get_connection_state() != 5 || !ui.get_archive_ready() {
                ui.set_linked_chat_error("Connect to WhatsApp to open this chat.".into());
            } else if submit_new_chat(&ui, &tx, phone.into(), ui.get_linked_chat_text().into()) {
                ui.invoke_close_linked_chat();
            } else {
                ui.set_linked_chat_error("Heya is busy. Please try again.".into());
            }
        }
    });
    ui.on_send_message({
        let weak = ui.as_weak();
        let tx = commands.clone();
        // The chat, a hash of the text, its input and when the previous accepted
        // send left the composer; used only to report an unexpected repeat.
        let previous: Cell<Option<(i32, u64, i32, Instant)>> = Cell::new(None);
        move |chat, text, source| {
            let via = send_source(source);
            let Some(ui) = weak.upgrade() else { return };
            messaging::trace_send("attempt", ui.get_send_request_id().wrapping_add(1));
            if text.trim().is_empty() {
                return;
            }
            let pending = ui.get_send_pending();
            let disconnected = ui.get_connection_state() != 5;
            let busy = ui.get_action_pending();
            let read_only = !ui.get_live_can_send();
            let navigating = ui.get_live_revision() != ui.get_live_shown_revision();
            if pending || disconnected || busy || read_only || navigating {
                // The composer disables Send in all but the navigating state, so
                // other flags mean a control or key path bypassed it. The text
                // stays in the composer. Fixed flags only.
                eprintln!(
                    "Heya send: rejected a send via={via} (saving={pending} disconnected={disconnected} busy={busy} read_only={read_only} navigating={navigating})"
                );
                return;
            }
            // The text leaves the composer together with the submission below,
            // so the shown composer must hold exactly what is being sent.
            if ui.get_draft() != text {
                eprintln!("Heya send: rejected a send via={via} whose text differs from the composer");
                return;
            }
            // The WhatsApp ID is fixed here, once per accepted submission. If the
            // same command were ever processed twice, the archive keeps one message.
            let Ok(id) = messaging::fresh_id() else {
                eprintln!("Heya send: could not create a message ID");
                ui.invoke_show_error(
                    "Heya could not prepare the message. Your text is still here.".into(),
                );
                return;
            };
            let fingerprint = {
                use std::hash::{Hash, Hasher};
                let mut hasher = std::collections::hash_map::DefaultHasher::new();
                text.as_str().hash(&mut hasher);
                hasher.finish()
            };
            if let Some((last_chat, last_text, last_source, at)) = previous.get()
                && last_chat == chat
                && last_text == fingerprint
                && at.elapsed() < std::time::Duration::from_secs(30)
            {
                // Legitimate when typed twice, but it is how a duplicate submission
                // would show up. Fixed labels and timing only.
                eprintln!(
                    "Heya send: the same text was sent again in the same chat {} ms after the previous send (via={via}, previous via={})",
                    at.elapsed().as_millis(),
                    send_source(last_source)
                );
            }
            let request = ui.get_send_request_id() + 1;
            if enqueue(
                &ui,
                &tx,
                Command::Send {
                    chat,
                    text: text.to_string(),
                    id,
                    request,
                    draft_version: ui.get_draft_revision(),
                },
            ) {
                ui.set_send_request_id(request);
                ui.set_send_draft_version(ui.get_draft_revision());
                ui.set_send_pending(true);
                // The backend now owns the text: it saves the message and clears
                // the saved draft in one transaction, or returns the text on failure.
                ui.set_draft("".into());
                previous.set(Some((chat, fingerprint, source, Instant::now())));
                SEND_STARTED.set(Some((request, source, Instant::now())));
                messaging::trace_send("queued", request);
            }
        }
    });
    ui.on_restore_unsent_draft({
        let weak = ui.as_weak();
        move |chat, text| {
            let Some(ui) = weak.upgrade() else { return };
            // Ordered after any draft saved when leaving that chat, so the
            // restored text is not overwritten by the emptied composer.
            if commands
                .try_send(Command::RestoreDraft(chat, text.into()))
                .is_ok()
            {
                ui.invoke_show_error(
                    "The message could not be saved. Its text was kept as that chat's draft."
                        .into(),
                );
            } else {
                eprintln!("Heya send: could not queue restoring unsent text: command queue full");
                ui.invoke_show_error(
                    "The message could not be saved, and Heya was too busy to keep its text."
                        .into(),
                );
            }
        }
    });
}

fn submit_new_chat(
    ui: &AppWindow,
    tx: &mpsc::Sender<Command>,
    phone: String,
    prefill: String,
) -> bool {
    let revision = ui.get_live_revision() + 1;
    if tx
        .try_send(Command::NewChat {
            phone,
            prefill,
            previous: ui.get_selected_id(),
            draft: ui.get_draft().into(),
            draft_version: ui.get_draft_revision(),
            revision,
        })
        .is_err()
    {
        return false;
    }
    ui.set_live_revision(revision);
    navigation_requested(revision);
    ui.invoke_reveal_chat();
    if ui.get_message_search_open() {
        ui.invoke_close_message_search();
    }
    ui.set_message_search_all(false);
    true
}

/// Fixed label for the input that started a send (see Composer.send).
fn send_source(source: i32) -> &'static str {
    match source {
        1 => "enter",
        2 => "ctrl-enter",
        3 => "send-button",
        _ => "other",
    }
}

/// Applies the backend's answer to the pending send. The composer was emptied
/// when the send was accepted, so success needs no composer change and failure
/// puts the text back. Later snapshots repeat the same reply; only the first
/// application while pending counts.
fn apply_send_reply(ui: &AppWindow, reply: &messaging::SendReply) {
    let current = ui.get_send_request_id();
    if reply.request > current {
        eprintln!("Heya send: ignored a reply for a send this window never submitted");
        return;
    }
    if reply.request != current || !ui.get_send_pending() {
        return;
    }
    messaging::trace_send("ui_reply", reply.request);
    ui.set_send_pending(false);
    if let Some((request, source, started)) = SEND_STARTED.take()
        && request == reply.request
        && started.elapsed() >= diagnostics::SLOW
    {
        // Send stays disabled until this reply; a slow one is what made the
        // composer appear stuck. Archive slow lines name the work it waited for.
        eprintln!(
            "Heya send: save reply took {} ms (via={}, saved={})",
            started.elapsed().as_millis(),
            send_source(source),
            reply.saved
        );
    }
    // A PN/LID merge published before this reply already shows the target.
    let shown = [reply.chat, reply.target].contains(&ui.get_selected_id());
    let draft = ui.get_draft();
    if reply.saved {
        // Only a view that restored the archived draft before the save
        // committed (such as a merge) can bring the sent text back.
        if shown && draft == reply.text.as_str() {
            if ui.get_draft_revision() == ui.get_send_draft_version() {
                eprintln!("Heya send: cleared a stale copy of a saved message from the composer");
                ui.set_draft("".into());
            } else {
                eprintln!(
                    "Heya send: the composer holds a saved message's text again after edits; kept it"
                );
            }
        }
        return;
    }
    if !shown {
        ui.invoke_restore_unsent_draft(reply.target, reply.text.as_str().into());
        return;
    }
    if draft != reply.text.as_str() {
        let restored = if draft.is_empty() {
            reply.text.clone()
        } else {
            format!("{}\n{}", reply.text, draft)
        };
        ui.set_draft(restored.as_str().into());
        // Save it like a user edit, so it stays this chat's draft even when
        // a chat switch is already on its way.
        ui.invoke_draft_edited(restored.into());
    }
    ui.invoke_show_error(if ui.get_live_revision() == ui.get_live_shown_revision() {
        "The message could not be saved. Its text is back in the composer.".into()
    } else {
        "The message could not be saved. Its text was kept as that chat's draft.".into()
    });
}

pub(crate) fn publish_messages(ui: &AppWindow, snapshot: &messaging::Snapshot) {
    if ui.get_contact_info_open() && ui.get_chat_management_busy() && !snapshot.chat_busy {
        ui.set_contact_info_management_status(snapshot.error.as_str().into());
    }
    ui.set_chat_management_busy(snapshot.chat_busy);
    if let Some(reply) = &snapshot.reply {
        apply_send_reply(ui, reply);
    }
    // A save reply must not refresh models, reset navigation or trigger layout.
    crate::presentation_navigation::publish_search(ui, &snapshot.search);
    if snapshot.view.is_none() && snapshot.error.is_empty() {
        return;
    }
    crate::presentation_actions::publish(ui, snapshot.operation.as_ref(), &snapshot.destinations);
    if !snapshot.error.is_empty() {
        ui.invoke_show_error(snapshot.error.clone().into());
    }
    if snapshot.revision != ui.get_live_revision() {
        return;
    }
    ui.set_phone_history_available(snapshot.phone.available);
    ui.set_phone_history_loading(snapshot.phone.loading);
    let Some(view) = &snapshot.view else {
        // A failed navigation retains the visible chat and its in-memory draft.
        // Release the navigation gate so editing/retry remains possible. Keep
        // the last chat's capability; the archive rechecks it on every send.
        ui.set_live_shown_revision(snapshot.revision);
        navigation_shown(snapshot.revision);
        ui.set_navigation_shown(ui.get_navigation_request());
        ui.set_message_search_busy(false);
        if let Some(reply) = snapshot.history {
            presentation::timeline::history_finished(ui, reply);
        }
        return;
    };
    ui.set_archive_ready(true);
    if ui.get_connection_state() == 5
        || (!view.chats.is_empty()
            && !matches!(ui.get_connection_state(), 3 | 4)
            && !ui.get_connection_can_relink())
    {
        ui.set_live_chat_view(true);
    }
    ui.set_live_can_send(view.can_send);
    ui.set_archived_only(view.archived_view);
    ui.set_archived_count(view.archived_count.min(i32::MAX as usize) as i32);
    presentation::sidebar(ui, view.chats.clone());
    ui.set_history_recovery_needed(view.history_failed);
    crate::presentation_navigation::prepare(ui, snapshot);
    if let Some(conversation) = &view.conversation {
        let restore = ui.get_live_shown_revision() != snapshot.revision
            || ui.get_selected_id() != conversation.chat.id;
        presentation::conversation(ui, conversation, restore);
    } else {
        // Do not depend on deferred selected-id change handlers to hide private
        // content when an arriving lock removes the open conversation.
        ui.set_photo_viewer_id(0);
        ui.set_message_dialog(0);
        ui.set_attachment_menu(false);
        ui.set_reply_id(0);
        ui.set_reply_sender("".into());
        ui.set_reply_text("".into());
        ui.set_read_tail(0);
        ui.set_selected_id(0);
        ui.set_chat_title("Select a conversation".into());
        crate::presentation_presence::clear(ui);
        ui.set_messages(slint::ModelRc::default());
        ui.set_timeline_rows(slint::ModelRc::default());
        ui.set_timeline_height(0.);
        ui.set_timeline_y(0.);
        ui.set_draft("".into());
        ui.set_transcript("".into());
        ui.set_older_count(0);
    }
    ui.set_live_shown_revision(snapshot.revision);
    navigation_shown(snapshot.revision);
    crate::presentation_navigation::publish(ui, snapshot);
    if let Some(reply) = snapshot.history {
        presentation::timeline::history_finished(ui, reply);
    }
    ui.invoke_request_avatars();
    if let Some(reply) = &snapshot.reply {
        messaging::trace_send("ui_view", reply.request);
    }
    crate::notifications::open_pending_chat(ui);
}
