//! Synthetic encrypted originals, explicit chooser replies and controllable I/O.
use super::*;
use crate::{
    archive::{
        Batch,
        tests::{fixture, record},
    },
    protocol_downloads::tests::attachment,
};
use std::{
    io::{Seek, Write},
    sync::atomic::AtomicUsize,
    time::Duration,
};
use tokio::sync::Notify;

struct Choose {
    path: Option<PathBuf>,
    calls: AtomicUsize,
    hold: bool,
    opened: Notify,
}
#[async_trait::async_trait]
impl Picker for Choose {
    async fn save(&self, _: &str, _: &str, control: &Control) -> Result<Option<PathBuf>, Error> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.opened.notify_one();
        if self.hold {
            control.cancelled().await;
            return Err(Error::Cancelled);
        }
        Ok(self.path.clone())
    }
}
struct Network {
    bytes: Vec<u8>,
    calls: AtomicUsize,
    hold: AtomicBool,
    failed: AtomicBool,
    started: Notify,
    release: Notify,
}
impl Network {
    fn new(bytes: &[u8]) -> Self {
        Self {
            bytes: bytes.to_vec(),
            calls: AtomicUsize::new(0),
            hold: AtomicBool::new(false),
            failed: AtomicBool::new(false),
            started: Notify::new(),
            release: Notify::new(),
        }
    }
}
#[async_trait::async_trait]
impl Source for Network {
    async fn fetch(&self, _: &[u8], mut sink: Sink) -> Result<Sink, Error> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        sink.write_all(&self.bytes[..1])
            .map_err(|_| Error::Storage)?;
        self.started.notify_one();
        if self.hold.load(Ordering::SeqCst) {
            self.release.notified().await;
        }
        sink.write_all(&self.bytes[1..])
            .map_err(|_| Error::Storage)?;
        if self.failed.load(Ordering::SeqCst) {
            Err(Error::Integrity)
        } else {
            // Match the real SDK's successful authenticated-writer contract.
            sink.rewind().map_err(|_| Error::Storage)?;
            Ok(sink)
        }
    }
}
async fn seed(kind: Kind, bytes: &[u8]) -> (tempfile::TempDir, Archive, Request) {
    let (dir, archive) = fixture();
    let (raw, content) = attachment(kind, bytes);
    let mut row = record("synthetic-download");
    row.raw = raw;
    row.content = content;
    archive
        .ingest(Batch {
            messages: vec![row],
            ..Default::default()
        })
        .await
        .unwrap();
    let chat = archive
        .view(0, 100, String::new(), false, false)
        .await
        .unwrap()
        .chats[0]
        .id;
    let id = archive
        .view(chat, 100, String::new(), false, false)
        .await
        .unwrap()
        .conversation
        .unwrap()
        .messages[0]
        .id;
    let request = archive.download_request(chat, id).await.unwrap().unwrap();
    (dir, archive, request)
}

#[tokio::test]
async fn received_contact_saves_as_a_vcard_without_a_connection_or_network_worker() {
    let bytes=b"BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Sample Contact\r\nTEL;waid=15550000001:+1 555 000 0001\r\nEND:VCARD\r\n";
    let (dir, archive, request) = seed(Kind::Contact, bytes).await;
    let destination = dir.path().join("Sample contact.vcf");
    let picker = Arc::new(Choose {
        path: Some(destination.clone()),
        calls: AtomicUsize::new(0),
        hold: false,
        opened: Notify::new(),
    });
    let (_source, sources) = watch::channel(None);
    let (updates, status) = watch::channel(Status::default());
    save(Job {
        archive: Some(archive),
        sources,
        picker,
        target: Target {
            chat: request.chat,
            message: request.id,
            parent: String::new(),
            demo: None,
            album: false,
        },
        control: Control::default(),
        updates,
    })
    .await
    .unwrap();
    assert_eq!(std::fs::read(destination).unwrap(), bytes);
    assert_eq!(status.borrow().phase, Phase::Saved);
}
async fn phase(rx: &mut watch::Receiver<Status>, wanted: i32) -> Status {
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let status = rx.borrow().clone();
            if status.phase as i32 == wanted {
                return status;
            }
            rx.changed().await.unwrap();
        }
    })
    .await
    .unwrap()
}
fn clean(path: &std::path::Path) {
    assert!(!std::fs::read_dir(path).unwrap().any(|e| {
        e.unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".heya-download-")
    }));
}
fn start(request: &Request) -> Command {
    Command::Start(Target {
        chat: request.chat,
        message: request.id,
        parent: String::new(),
        demo: None,
        album: false,
    })
}

#[tokio::test]
async fn saved_status_expires_without_hiding_a_new_download_or_failure() {
    let bytes = b"synthetic attachment";
    let (_dir, archive, request) = seed(Kind::Document, bytes).await;
    let files = tempfile::tempdir().unwrap();
    let target = files.path().join("saved.txt");
    let picker = Arc::new(Choose {
        path: Some(target.clone()),
        calls: AtomicUsize::new(0),
        hold: false,
        opened: Notify::new(),
    });
    let source = Arc::new(Network::new(bytes));
    let (_archives, arx) = watch::channel(Some(archive));
    let (_sources, srx) = watch::channel(Some(source.clone() as Arc<dyn Source>));
    let (tx, rx) = mpsc::channel(8);
    let (updates, mut status) = watch::channel(Status::default());
    let task = tokio::spawn(run(arx, srx, rx, updates, picker));

    tx.send(start(&request)).await.unwrap();
    phase(&mut status, 4).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(status.borrow().phase, Phase::Saved);

    source.hold.store(true, Ordering::SeqCst);
    tx.send(start(&request)).await.unwrap();
    phase(&mut status, 2).await;
    tokio::time::sleep(SAVED_FOR + Duration::from_millis(100)).await;
    assert_eq!(status.borrow().phase, Phase::Downloading);
    tx.send(Command::Cancel).await.unwrap();
    phase(&mut status, 6).await;

    source.hold.store(false, Ordering::SeqCst);
    source.failed.store(true, Ordering::SeqCst);
    tx.send(Command::Retry).await.unwrap();
    phase(&mut status, 5).await;
    tokio::time::sleep(SAVED_FOR + Duration::from_millis(100)).await;
    assert_eq!(status.borrow().phase, Phase::Failed);
    assert_eq!(std::fs::read(&target).unwrap(), bytes);

    source.failed.store(false, Ordering::SeqCst);
    tx.send(Command::Retry).await.unwrap();
    phase(&mut status, 4).await;
    tokio::time::timeout(SAVED_FOR + Duration::from_secs(2), async {
        status.wait_for(|s| s.phase == Phase::Hidden).await.unwrap();
    })
    .await
    .unwrap();
    assert!(status.borrow().name.is_empty());
    assert_eq!(std::fs::read(&target).unwrap(), bytes);
    clean(files.path());
    drop(tx);
    task.await.unwrap();
}

#[tokio::test]
async fn explicit_save_coalesces_requests_retries_authentication_failure_and_never_redirects() {
    let bytes = b"synthetic authenticated original";
    let (_dir, archive, request) = seed(Kind::Document, bytes).await;
    let files = tempfile::tempdir().unwrap();
    let target = files.path().join("chosen.txt");
    std::fs::write(&target, b"old content").unwrap();
    let picker = Arc::new(Choose {
        path: Some(target.clone()),
        calls: AtomicUsize::new(0),
        hold: false,
        opened: Notify::new(),
    });
    let source = Arc::new(Network::new(bytes));
    source.failed.store(true, Ordering::SeqCst);
    let (_archives, arx) = watch::channel(Some(archive));
    let (_sources, srx) = watch::channel(Some(source.clone() as Arc<dyn Source>));
    let (tx, rx) = mpsc::channel(8);
    let (updates, mut status) = watch::channel(Status::default());
    let task = tokio::spawn(run(arx, srx, rx, updates, picker.clone()));
    assert_eq!(
        picker.calls.load(Ordering::SeqCst),
        0,
        "idle startup cannot open a chooser"
    );
    tx.send(start(&request)).await.unwrap();
    assert_eq!(phase(&mut status, 5).await.error, Some(Error::Integrity));
    assert_eq!(std::fs::read(&target).unwrap(), b"old content");
    clean(files.path());
    source.failed.store(false, Ordering::SeqCst);
    source.hold.store(true, Ordering::SeqCst);
    tx.send(Command::Retry).await.unwrap();
    while source.calls.load(Ordering::SeqCst) < 2 {
        tokio::task::yield_now().await;
    }
    tx.send(start(&request)).await.unwrap();
    tx.send(Command::Start(Target {
        chat: 999,
        message: 999,
        parent: String::new(),
        demo: None,
        album: false,
    }))
    .await
    .unwrap();
    // A command after the duplicate requests is a deterministic service barrier.
    tx.send(Command::Cancel).await.unwrap();
    phase(&mut status, 6).await;
    assert_eq!(picker.calls.load(Ordering::SeqCst), 2);
    assert_eq!(source.calls.load(Ordering::SeqCst), 2);
    assert_eq!(std::fs::read(&target).unwrap(), b"old content");
    clean(files.path());
    source.hold.store(false, Ordering::SeqCst);
    tx.send(Command::Retry).await.unwrap();
    assert_eq!(phase(&mut status, 4).await.name, "chosen.txt");
    assert_eq!(std::fs::read(&target).unwrap(), bytes);
    clean(files.path());
    tx.send(Command::Dismiss).await.unwrap();
    phase(&mut status, 0).await;
    drop(tx);
    tokio::time::timeout(Duration::from_secs(3), task)
        .await
        .unwrap()
        .unwrap();
}
#[tokio::test]
async fn cached_original_saves_offline_and_cancellation_does_not_create_any_output() {
    let bytes = b"synthetic cached original";
    let (_dir, archive, request) = seed(Kind::Photo, bytes).await;
    archive
        .save_photo(
            &crate::photos::Request {
                id: request.id,
                raw: request.raw.clone(),
            },
            crate::photos::Cached {
                original: bytes.to_vec(),
                preview: Vec::new(),
            },
        )
        .await
        .unwrap();
    let files = tempfile::tempdir().unwrap();
    let target = files.path().join("offline.png");
    let chooser = Arc::new(Choose {
        path: Some(target.clone()),
        calls: AtomicUsize::new(0),
        hold: false,
        opened: Notify::new(),
    });
    let (_archives, arx) = watch::channel(Some(archive.clone()));
    let (_sources, srx) = watch::channel(None);
    let (tx, rx) = mpsc::channel(8);
    let (updates, mut status) = watch::channel(Status::default());
    let task = tokio::spawn(run(arx, srx, rx, updates, chooser));
    tx.send(start(&request)).await.unwrap();
    phase(&mut status, 4).await;
    assert_eq!(std::fs::read(&target).unwrap(), bytes);
    drop(tx);
    task.await.unwrap();
    for (path, hold) in [(None, false), (Some(files.path().join("cancelled")), true)] {
        let chooser = Arc::new(Choose {
            path,
            calls: AtomicUsize::new(0),
            hold,
            opened: Notify::new(),
        });
        let (_archives, arx) = watch::channel(Some(archive.clone()));
        let (_sources, srx) = watch::channel(None);
        let (tx, rx) = mpsc::channel(8);
        let (updates, mut status) = watch::channel(Status::default());
        let task = tokio::spawn(run(arx, srx, rx, updates, chooser.clone()));
        tx.send(start(&request)).await.unwrap();
        chooser.opened.notified().await;
        if hold {
            tx.send(Command::Cancel).await.unwrap();
        }
        phase(&mut status, 6).await;
        drop(tx);
        task.await.unwrap();
        clean(files.path());
    }
    assert!(!files.path().join("cancelled").exists());
}
#[tokio::test]
async fn expiry_during_transfer_and_disconnect_prevent_publication_and_release_work() {
    for disconnect in [false, true] {
        let bytes = b"synthetic streaming attachment";
        let (_dir, archive, request) = seed(Kind::Document, bytes).await;
        let files = tempfile::tempdir().unwrap();
        let target = files.path().join("must-not-exist");
        let source = Arc::new(Network::new(bytes));
        source.hold.store(true, Ordering::SeqCst);
        let chooser = Arc::new(Choose {
            path: Some(target.clone()),
            calls: AtomicUsize::new(0),
            hold: false,
            opened: Notify::new(),
        });
        let (_archives, arx) = watch::channel(Some(archive.clone()));
        let (sources, srx) = watch::channel(Some(source.clone() as Arc<dyn Source>));
        let (tx, rx) = mpsc::channel(8);
        let (updates, mut status) = watch::channel(Status::default());
        let task = tokio::spawn(run(arx, srx, rx, updates, chooser));
        tx.send(start(&request)).await.unwrap();
        source.started.notified().await;
        if disconnect {
            sources.send_replace(None);
        } else {
            let id = request.id;
            archive
                .call(move |c| {
                    c.execute(
                        "UPDATE messages SET expires=unixepoch()-1 WHERE id=?1",
                        [id],
                    )?;
                    Ok(())
                })
                .await
                .unwrap();
            source.release.notify_one();
        }
        let result = phase(&mut status, 5).await;
        assert_eq!(
            result.error,
            Some(if disconnect {
                Error::Offline
            } else {
                Error::Unavailable
            })
        );
        assert!(!target.exists());
        clean(files.path());
        drop(tx);
        task.await.unwrap();
    }
}
#[tokio::test]
async fn offline_missing_original_fails_before_asking_for_a_destination_and_shutdown_cancels() {
    let bytes = b"synthetic attachment";
    let (_dir, archive, request) = seed(Kind::Document, bytes).await;
    let chooser = Arc::new(Choose {
        path: None,
        calls: AtomicUsize::new(0),
        hold: false,
        opened: Notify::new(),
    });
    let (_archives, arx) = watch::channel(Some(archive));
    let (_sources, srx) = watch::channel(None);
    let (tx, rx) = mpsc::channel(8);
    let (updates, mut status) = watch::channel(Status::default());
    let task = tokio::spawn(run(arx, srx, rx, updates, chooser.clone()));
    tx.send(start(&request)).await.unwrap();
    assert_eq!(phase(&mut status, 5).await.error, Some(Error::Offline));
    assert_eq!(chooser.calls.load(Ordering::SeqCst), 0);
    drop(tx);
    task.await.unwrap();
    let chooser = Arc::new(Choose {
        path: None,
        calls: AtomicUsize::new(0),
        hold: true,
        opened: Notify::new(),
    });
    let (_archives, arx) = watch::channel(None);
    let (_sources, srx) = watch::channel(None);
    let (tx, rx) = mpsc::channel(8);
    let (updates, _) = watch::channel(Status::default());
    let task = tokio::spawn(run(arx, srx, rx, updates, chooser.clone()));
    tx.send(Command::Start(Target {
        chat: 1,
        message: 1,
        parent: String::new(),
        demo: Some(Kind::Document),
        album: false,
    }))
    .await
    .unwrap();
    chooser.opened.notified().await;
    drop(tx);
    tokio::time::timeout(Duration::from_secs(3), task)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn corrupt_cached_bytes_need_verification_and_can_recover_from_the_network() {
    let bytes = b"verified synthetic original";
    let (_dir, archive, request) = seed(Kind::Photo, bytes).await;
    assert!(
        archive
            .download_request(request.chat + 100, request.id)
            .await
            .unwrap()
            .is_none()
    );
    archive
        .save_photo(
            &crate::photos::Request {
                id: request.id,
                raw: request.raw.clone(),
            },
            crate::photos::Cached {
                original: b"corrupt cached bytes".to_vec(),
                preview: Vec::new(),
            },
        )
        .await
        .unwrap();
    let files = tempfile::tempdir().unwrap();
    let target = files.path().join("verified.png");
    let chooser = Arc::new(Choose {
        path: Some(target.clone()),
        calls: AtomicUsize::new(0),
        hold: false,
        opened: Notify::new(),
    });
    let (_archives, arx) = watch::channel(Some(archive));
    let (sources, srx) = watch::channel(None);
    let (tx, rx) = mpsc::channel(8);
    let (updates, mut status) = watch::channel(Status::default());
    let task = tokio::spawn(run(arx, srx, rx, updates, chooser.clone()));
    tx.send(start(&request)).await.unwrap();
    assert_eq!(phase(&mut status, 5).await.error, Some(Error::Integrity));
    assert_eq!(chooser.calls.load(Ordering::SeqCst), 0);
    assert!(!target.exists());
    let network = Arc::new(Network::new(bytes));
    sources.send_replace(Some(network.clone() as Arc<dyn Source>));
    tx.send(Command::Retry).await.unwrap();
    phase(&mut status, 4).await;
    assert_eq!(network.calls.load(Ordering::SeqCst), 1);
    assert_eq!(std::fs::read(target).unwrap(), bytes);
    clean(files.path());
    drop(tx);
    task.await.unwrap();
}

#[tokio::test]
async fn rewound_downloads_with_the_wrong_length_still_preserve_the_destination() {
    for bytes in [
        b"short".as_slice(),
        b"longer than the declared document length".as_slice(),
    ] {
        let (dir, archive, request) = seed(Kind::Document, b"expected document bytes").await;
        let destination = dir.path().join("synthetic.doc");
        std::fs::write(&destination, b"original user content").unwrap();
        let picker = Arc::new(Choose {
            path: Some(destination.clone()),
            calls: AtomicUsize::new(0),
            hold: false,
            opened: Notify::new(),
        });
        let (_source, sources) =
            watch::channel(Some(Arc::new(Network::new(bytes)) as Arc<dyn Source>));
        let (updates, status) = watch::channel(Status::default());
        assert_eq!(
            save(Job {
                archive: Some(archive),
                sources,
                picker,
                target: Target {
                    chat: request.chat,
                    message: request.id,
                    parent: String::new(),
                    demo: None,
                    album: false,
                },
                control: Control::default(),
                updates
            })
            .await,
            Err(Error::Integrity)
        );
        assert_ne!(status.borrow().phase, Phase::Saved);
        assert_eq!(
            std::fs::read(destination).unwrap(),
            b"original user content"
        );
        clean(dir.path());
    }
}

/// Distinct synthetic originals per envelope; one envelope may fail or hold.
struct Originals {
    by_raw: std::collections::HashMap<Vec<u8>, Vec<u8>>,
    calls: AtomicUsize,
    fail: std::sync::Mutex<Option<Vec<u8>>>,
    hold: std::sync::Mutex<Option<Vec<u8>>>,
    started: Notify,
}
#[async_trait::async_trait]
impl Source for Originals {
    async fn fetch(&self, raw: &[u8], mut sink: Sink) -> Result<Sink, Error> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let bytes = self.by_raw.get(raw).ok_or(Error::Unavailable)?;
        sink.write_all(&bytes[..1]).map_err(|_| Error::Storage)?;
        if self.hold.lock().unwrap().as_deref() == Some(raw) {
            self.started.notify_one();
            std::future::pending::<()>().await;
        }
        sink.write_all(&bytes[1..]).map_err(|_| Error::Storage)?;
        if self.fail.lock().unwrap().as_deref() == Some(raw) {
            return Err(Error::Integrity);
        }
        sink.rewind().map_err(|_| Error::Storage)?;
        Ok(sink)
    }
}

struct AlbumFixture {
    _dir: tempfile::TempDir,
    archive: Archive,
    chat: i32,
    /// Message IDs and original bytes, in album order.
    photos: Vec<(i32, Vec<u8>)>,
    raws: Vec<Vec<u8>>,
}

/// Three photos one second apart: an explicit protocol album, or (without the
/// association) a run the archive infers as a local display album.
async fn seed_album(explicit: bool) -> AlbumFixture {
    let (dir, archive) = fixture();
    let mut rows = Vec::new();
    let mut originals = Vec::new();
    for i in 0..3u32 {
        let bytes: Vec<u8> = (0..(1000 + i * 337))
            .map(|n| (n * (i + 3) % 251) as u8)
            .collect();
        let (raw, content) = attachment(Kind::Photo, &bytes);
        let mut row = record(&format!("synthetic-album-{i}"));
        row.timestamp += i64::from(i);
        row.text = String::new();
        row.raw = raw;
        row.content = content;
        if explicit {
            // Indices reverse arrival order: the zip follows album order.
            row.album = Some(crate::message_content::Album {
                parent: "synthetic-album".into(),
                index: Some(2 - i),
            });
        }
        rows.push(row);
        originals.push(bytes);
    }
    archive
        .ingest(Batch {
            messages: rows,
            ..Default::default()
        })
        .await
        .unwrap();
    let chat = archive
        .view(0, 100, String::new(), false, false)
        .await
        .unwrap()
        .chats[0]
        .id;
    let messages = archive
        .view(chat, 100, String::new(), false, false)
        .await
        .unwrap()
        .conversation
        .unwrap()
        .messages;
    assert_eq!(messages.len(), 3);
    let mut photos = Vec::new();
    let mut raws = Vec::new();
    for (message, bytes) in messages.iter().zip(&originals) {
        let request = archive
            .download_request(chat, message.id)
            .await
            .unwrap()
            .unwrap();
        raws.push(request.raw);
        photos.push((message.id, bytes.clone()));
    }
    if explicit {
        photos.reverse();
        raws.reverse();
    }
    AlbumFixture {
        _dir: dir,
        archive,
        chat,
        photos,
        raws,
    }
}
fn originals(album: &AlbumFixture) -> Arc<Originals> {
    Arc::new(Originals {
        by_raw: album
            .raws
            .iter()
            .cloned()
            .zip(album.photos.iter().map(|(_, b)| b.clone()))
            .collect(),
        calls: AtomicUsize::new(0),
        fail: Default::default(),
        hold: Default::default(),
        started: Notify::new(),
    })
}
fn start_album(album: &AlbumFixture, message: i32) -> Command {
    Command::Start(Target {
        chat: album.chat,
        message,
        parent: String::new(),
        demo: None,
        album: true,
    })
}
fn zip_entries(path: &std::path::Path) -> Vec<(String, Vec<u8>)> {
    use std::io::Read;
    let mut zip = zip::ZipArchive::new(std::fs::File::open(path).unwrap()).unwrap();
    (0..zip.len())
        .map(|i| {
            let mut file = zip.by_index(i).unwrap();
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes).unwrap();
            (file.name().unwrap().to_string(), bytes)
        })
        .collect()
}

#[tokio::test]
async fn album_saves_every_photo_into_one_verified_zip_for_explicit_and_inferred_albums() {
    for explicit in [true, false] {
        let album = seed_album(explicit).await;
        // The first photo is already cached; the others need the network.
        let (first, first_bytes) = album.photos[0].clone();
        album
            .archive
            .save_photo(
                &crate::photos::Request {
                    id: first,
                    raw: album.raws[0].clone(),
                },
                crate::photos::Cached {
                    original: first_bytes,
                    preview: Vec::new(),
                },
            )
            .await
            .unwrap();
        let files = tempfile::tempdir().unwrap();
        let target = files.path().join("group.zip");
        let picker = Arc::new(Choose {
            path: Some(target.clone()),
            calls: AtomicUsize::new(0),
            hold: false,
            opened: Notify::new(),
        });
        let source = originals(&album);
        let (_archives, arx) = watch::channel(Some(album.archive.clone()));
        let (_sources, srx) = watch::channel(Some(source.clone() as Arc<dyn Source>));
        let (tx, rx) = mpsc::channel(8);
        let (updates, mut status) = watch::channel(Status::default());
        let task = tokio::spawn(run(arx, srx, rx, updates, picker.clone()));
        // Any member of the card starts the same group save.
        tx.send(start_album(&album, album.photos[1].0))
            .await
            .unwrap();
        let saved = phase(&mut status, 4).await;
        assert_eq!(saved.files, Some((3, 3)));
        assert_eq!(saved.name, "group.zip");
        assert_eq!(picker.calls.load(Ordering::SeqCst), 1, "one Save As");
        assert_eq!(
            source.calls.load(Ordering::SeqCst),
            2,
            "the verified cached original is not fetched again"
        );
        let entries = zip_entries(&target);
        assert_eq!(entries.len(), 3);
        for ((name, bytes), (_, original)) in entries.iter().zip(&album.photos) {
            assert_eq!(bytes, original, "{name} holds its own verified original");
            assert!(
                name.starts_with("Photo ") && name.ends_with(".jpg"),
                "{name}"
            );
        }
        let mut names: Vec<_> = entries.iter().map(|(n, _)| n.clone()).collect();
        names.dedup();
        assert_eq!(names.len(), 3, "entry names are unique");
        clean(files.path());
        drop(tx);
        task.await.unwrap();
    }
}

#[tokio::test]
async fn album_failure_or_cancellation_publishes_nothing_and_keeps_the_destination() {
    let album = seed_album(true).await;
    let files = tempfile::tempdir().unwrap();
    let target = files.path().join("group.zip");
    std::fs::write(&target, b"existing user file").unwrap();
    let picker = Arc::new(Choose {
        path: Some(target.clone()),
        calls: AtomicUsize::new(0),
        hold: false,
        opened: Notify::new(),
    });
    let source = originals(&album);
    *source.fail.lock().unwrap() = Some(album.raws[2].clone());
    let (_archives, arx) = watch::channel(Some(album.archive.clone()));
    let (_sources, srx) = watch::channel(Some(source.clone() as Arc<dyn Source>));
    let (tx, rx) = mpsc::channel(8);
    let (updates, mut status) = watch::channel(Status::default());
    let task = tokio::spawn(run(arx, srx, rx, updates, picker));
    tx.send(start_album(&album, album.photos[0].0))
        .await
        .unwrap();
    let failed = phase(&mut status, 5).await;
    assert_eq!(failed.error, Some(Error::Integrity));
    assert_eq!(std::fs::read(&target).unwrap(), b"existing user file");
    clean(files.path());

    // Cancel while the second photo is still downloading.
    *source.fail.lock().unwrap() = None;
    *source.hold.lock().unwrap() = Some(album.raws[1].clone());
    tx.send(Command::Retry).await.unwrap();
    source.started.notified().await;
    assert_eq!(status.borrow().files, Some((2, 3)));
    tx.send(Command::Cancel).await.unwrap();
    phase(&mut status, 6).await;
    assert_eq!(std::fs::read(&target).unwrap(), b"existing user file");
    clean(files.path());

    // Retry after both problems are gone replaces the file with the archive.
    *source.hold.lock().unwrap() = None;
    tx.send(Command::Retry).await.unwrap();
    phase(&mut status, 4).await;
    assert_eq!(zip_entries(&target).len(), 3);
    clean(files.path());
    drop(tx);
    task.await.unwrap();
}

#[tokio::test]
async fn album_offline_with_uncached_photos_fails_before_the_chooser() {
    let album = seed_album(false).await;
    let picker = Arc::new(Choose {
        path: None,
        calls: AtomicUsize::new(0),
        hold: false,
        opened: Notify::new(),
    });
    let (_archives, arx) = watch::channel(Some(album.archive.clone()));
    let (_sources, srx) = watch::channel(None);
    let (tx, rx) = mpsc::channel(8);
    let (updates, mut status) = watch::channel(Status::default());
    let task = tokio::spawn(run(arx, srx, rx, updates, picker.clone()));
    tx.send(start_album(&album, album.photos[2].0))
        .await
        .unwrap();
    assert_eq!(phase(&mut status, 5).await.error, Some(Error::Offline));
    assert_eq!(picker.calls.load(Ordering::SeqCst), 0);
    drop(tx);
    task.await.unwrap();
}

#[tokio::test]
async fn demo_album_zip_numbers_photos_sharing_a_send_time() {
    let files = tempfile::tempdir().unwrap();
    let target = files.path().join("demo.zip");
    let picker = Arc::new(Choose {
        path: Some(target.clone()),
        calls: AtomicUsize::new(0),
        hold: false,
        opened: Notify::new(),
    });
    let (updates, status) = watch::channel(Status::default());
    save_album(Job {
        archive: None,
        sources: watch::channel(None).1,
        picker,
        target: Target {
            chat: 9,
            message: 1,
            parent: String::new(),
            demo: Some(Kind::Photo),
            album: true,
        },
        control: Control::default(),
        updates,
    })
    .await
    .unwrap();
    assert_eq!(status.borrow().phase, Phase::Saved);
    let names: Vec<_> = zip_entries(&target).into_iter().map(|(n, _)| n).collect();
    assert_eq!(names.len(), 3);
    assert!(names[2].ends_with(" (1).png"), "{names:?}");
    assert_eq!(names[1].replace(".png", " (1).png"), names[2]);
}
