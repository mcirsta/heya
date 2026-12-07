//! Shared authenticated, bounded media transport. The writer retains its permit
//! and cancellation flag while the SDK finishes any blocking HTTP read.
#[derive(Clone, Copy)]
pub enum Error {
    Failed,
    TooLarge,
    Unavailable,
}
use std::{
    io::{self, Cursor, Seek, SeekFrom, Write},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use whatsapp_rust::{
    Client,
    download::{ClientDownloadError, DownloadWriter, Downloadable},
};
// Held by the writer even if the async caller is cancelled while the SDK's
// blocking HTTP read is still unwinding. Reconnect cannot multiply downloads.
static DOWNLOAD: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
// An explicitly opened document must not wait behind automatic previews.
static VIEW: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
struct Cancel(Arc<AtomicBool>);
impl Drop for Cancel {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}
struct Bounded {
    bytes: Cursor<Vec<u8>>,
    cancelled: Arc<AtomicBool>,
    limit: usize,
    _permit: tokio::sync::SemaphorePermit<'static>,
}
impl Write for Bounded {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.cancelled.load(Ordering::Acquire) {
            return Err(io::Error::other("media cancelled"));
        }
        if self.bytes.position().saturating_add(bytes.len() as u64) > self.limit as u64 {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                "media size limit",
            ));
        }
        self.bytes.write(bytes)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
impl Seek for Bounded {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.bytes.seek(pos)
    }
}
impl DownloadWriter for Bounded {
    fn truncate(&mut self, len: u64) -> io::Result<()> {
        self.bytes.get_mut().truncate(len as usize);
        Ok(())
    }
}

pub async fn download(
    client: &Client,
    media: &dyn Downloadable,
    limit: usize,
) -> Result<Vec<u8>, Error> {
    fetch(client, media, writer(limit, &DOWNLOAD).await?, 45).await
}

/// The authenticated original of a document the user opened, held only in RAM.
pub async fn view(
    client: &Client,
    media: &dyn Downloadable,
    limit: usize,
) -> Result<Vec<u8>, Error> {
    fetch(client, media, writer(limit, &VIEW).await?, 300).await
}

async fn fetch(
    client: &Client,
    media: &dyn Downloadable,
    (_cancel, writer): (Cancel, Bounded),
    seconds: u64,
) -> Result<Vec<u8>, Error> {
    let result = tokio::time::timeout(
        Duration::from_secs(seconds),
        client.download_to_writer(media, writer, Default::default()),
    )
    .await;
    match result {
        Ok(Ok(writer)) => Ok(writer.bytes.into_inner()),
        Ok(Err(
            ClientDownloadError::ReferenceRejected(_) | ClientDownloadError::Preparation(_),
        )) => Err(Error::Unavailable),
        Ok(Err(ClientDownloadError::WriterIo(_))) => Err(Error::TooLarge),
        _ => Err(Error::Failed),
    }
}

/// Preview-only prefix, deliberately separate from authenticated full media.
/// It can feed only the finite poster decoder, never a playback/download cache.
pub async fn video_prefix(
    client: &Client,
    video: &whatsapp_rust::waproto::whatsapp::message::VideoMessage,
    seconds: f64,
) -> Result<Vec<u8>, Error> {
    const LIMIT: usize = 4 * 1024 * 1024;
    let (_cancel, writer) = writer(LIMIT, &DOWNLOAD).await?;
    match tokio::time::timeout(
        Duration::from_secs(12),
        client.download_video_preview_to_writer(video, seconds, LIMIT, writer),
    )
    .await
    {
        Ok(Ok(writer)) => Ok(writer.bytes.into_inner()),
        _ => Err(Error::Failed),
    }
}

async fn writer(
    limit: usize,
    permits: &'static tokio::sync::Semaphore,
) -> Result<(Cancel, Bounded), Error> {
    let permit = permits.acquire().await.map_err(|_| Error::Failed)?;
    let cancelled = Arc::new(AtomicBool::new(false));
    let cancel = Cancel(cancelled.clone());
    let writer = Bounded {
        bytes: Cursor::new(Vec::new()),
        cancelled,
        _permit: permit,
        limit,
    };
    Ok((cancel, writer))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn streaming_writer_bounds_unknown_lengths_cleans_retries_and_cancels() {
        let cancelled = Arc::new(AtomicBool::new(false));
        let cancel = Cancel(cancelled.clone());
        let mut sink = Bounded {
            bytes: Cursor::new(Vec::new()),
            cancelled,
            _permit: DOWNLOAD.acquire().await.unwrap(),
            limit: crate::photos::MAX_BYTES,
        };
        sink.write_all(b"synthetic encrypted-media output").unwrap();
        sink.truncate(0).unwrap();
        sink.rewind().unwrap();
        sink.write_all(b"fresh retry").unwrap();
        assert_eq!(sink.bytes.get_ref(), b"fresh retry");
        sink.seek(SeekFrom::Start(crate::photos::MAX_BYTES as u64 - 1))
            .unwrap();
        assert_eq!(
            sink.write(b"xx").unwrap_err().kind(),
            io::ErrorKind::FileTooLarge
        );
        assert_eq!(sink.bytes.get_ref().len(), 11);
        drop(cancel);
        sink.rewind().unwrap();
        assert_eq!(
            sink.write_all(b"late result").unwrap_err().kind(),
            io::ErrorKind::Other
        );
        sink.truncate(0).unwrap();
        assert!(sink.bytes.get_ref().is_empty());
    }
}
