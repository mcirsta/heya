//! Private streaming staging files. Only authenticated, complete output is published.
#[cfg(test)]
#[path = "downloads_file_tests.rs"]
mod tests;
use crate::downloads::{Control, Error, MAX_BYTES, Progress};
use std::{
    fs::{self, File, Metadata},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    time::Instant,
};
use tempfile::TempPath;
use tokio::sync::watch;

pub struct Sink {
    file: File,
    /// Logical output length; a verified SDK download is returned rewound.
    pub bytes: u64,
    position: u64,
    control: Control,
    progress: watch::Sender<Progress>,
    last: Instant,
}
pub struct Partial {
    path: TempPath,
    destination: PathBuf,
    previous: Option<Metadata>,
}
impl Partial {
    pub fn create(
        destination: PathBuf,
        control: Control,
        progress: watch::Sender<Progress>,
    ) -> Result<(Self, Sink), Error> {
        let parent = destination
            .parent()
            .ok_or(Error::Destination)?
            .canonicalize()
            .map_err(|_| Error::Destination)?;
        let name = destination.file_name().ok_or(Error::Destination)?;
        let destination = parent.join(name);
        let previous = metadata(&destination)?;
        if previous.as_ref().is_some_and(|m| !m.is_file()) {
            return Err(Error::Destination);
        }
        let temp = tempfile::Builder::new()
            .prefix(".heya-download-")
            .tempfile_in(parent)
            .map_err(|_| Error::Storage)?;
        let (file, path) = temp.into_parts();
        Ok((
            Self {
                path,
                destination,
                previous,
            },
            Sink {
                file,
                bytes: 0,
                position: 0,
                control,
                progress,
                last: Instant::now(),
            },
        ))
    }
    /// The canonical folder that receives the published file.
    pub fn folder(&self) -> &Path {
        self.destination.parent().unwrap_or(Path::new("."))
    }
    pub fn publish(self, mut sink: Sink) -> Result<(), Error> {
        sink.check().map_err(|_| Error::Cancelled)?;
        sink.file.flush().map_err(|_| Error::Storage)?;
        sink.file.sync_all().map_err(|_| Error::Storage)?;
        if !same(
            self.previous.as_ref(),
            metadata(&self.destination)?.as_ref(),
        ) {
            return Err(Error::DestinationChanged);
        }
        sink.check().map_err(|_| Error::Cancelled)?;
        // Dropping the future before this stage unlinks the partial immediately,
        // even if an SDK blocking HTTP reader still holds its file descriptor.
        drop(sink.file);
        #[cfg(windows)]
        mark_from_internet(&self.path);
        if self.previous.is_some() {
            self.path
                .persist(&self.destination)
                .map_err(|_| Error::Storage)?;
        } else {
            self.path
                .persist_noclobber(&self.destination)
                .map_err(|_| Error::DestinationChanged)?;
        }
        Ok(())
    }
}
/// Mark of the Web: tags the staged file as downloaded from the internet
/// before it is published, so the rename carries the tag and the file is
/// never visible without it. SmartScreen then checks programs and Office opens
/// documents in Protected View, as for browser downloads. Only the zone is
/// recorded: no sender, chat or URL. Volumes without alternate data streams
/// (FAT32/exFAT, some network shares) cannot keep it; the save still succeeds.
#[cfg(windows)]
fn mark_from_internet(path: &Path) {
    let mut stream = path.as_os_str().to_owned();
    stream.push(":Zone.Identifier");
    let _ = fs::write(stream, b"[ZoneTransfer]\r\nZoneId=3\r\n");
}
fn metadata(path: &Path) -> Result<Option<Metadata>, Error> {
    match fs::symlink_metadata(path) {
        Ok(m) => Ok(Some(m)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(Error::Destination),
    }
}
fn same(a: Option<&Metadata>, b: Option<&Metadata>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if a.dev() != b.dev() || a.ino() != b.ino() {
                    return false;
                }
            }
            a.is_file()
                && b.is_file()
                && a.len() == b.len()
                && a.modified()
                    .ok()
                    .zip(b.modified().ok())
                    .is_some_and(|(a, b)| a == b)
        }
        _ => false,
    }
}
impl Sink {
    /// An unnamed private staging file in `folder`; the OS removes it when it
    /// is dropped, including after abrupt termination.
    pub fn scratch(
        folder: &Path,
        control: Control,
        progress: watch::Sender<Progress>,
    ) -> Result<Self, Error> {
        Ok(Self {
            file: tempfile::tempfile_in(folder).map_err(|_| Error::Storage)?,
            bytes: 0,
            position: 0,
            control,
            progress,
            last: Instant::now(),
        })
    }
    /// The first `bytes` of the staged output, for copying elsewhere.
    pub fn into_reader(mut self) -> io::Result<io::Take<File>> {
        self.file.seek(SeekFrom::Start(0))?;
        Ok(self.file.take(self.bytes))
    }
    pub fn control_cancelled(&self) -> bool {
        self.control.is_cancelled()
    }
    fn check(&self) -> io::Result<()> {
        if self.control.is_cancelled() {
            Err(io::Error::other("download cancelled"))
        } else {
            Ok(())
        }
    }
    pub fn truncate(&mut self, len: u64) -> io::Result<()> {
        self.file.set_len(len)?;
        self.bytes = len;
        self.progress.send_replace(Progress { bytes: len });
        Ok(())
    }
}
impl Write for Sink {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.check()?;
        if self.position.saturating_add(bytes.len() as u64) > MAX_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                "download limit",
            ));
        }
        let written = self.file.write(bytes)?;
        self.position += written as u64;
        self.bytes = self.bytes.max(self.position);
        if self.last.elapsed() >= std::time::Duration::from_millis(100) {
            self.last = Instant::now();
            self.progress.send_replace(Progress { bytes: self.bytes });
        }
        Ok(written)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}
impl Seek for Sink {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.position = self.file.seek(position)?;
        Ok(self.position)
    }
}
