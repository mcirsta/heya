//! SDK crypto/upload/message construction; file I/O and decoding never run in Slint.
#[cfg(test)]
#[path = "protocol_uploads_tests.rs"]
pub(crate) mod tests;
use crate::{
    attachments::{self, Destination, Error, Kind, Staged, Uploader},
    downloads::Control,
    message_actions::Prepared,
    photos::Pixels,
};
use std::{
    fs::Metadata,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock},
    time::Instant,
};
use tokio::sync::watch;
use whatsapp_rust::{
    Client,
    prelude::wa,
    wacore::{
        download::MediaType,
        upload::{EncryptedMediaInfo, UploadSource},
    },
    waproto::{codec, protobuf::MessageField},
};
static PREPARE: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
static UPLOAD: LazyLock<Arc<tokio::sync::Semaphore>> =
    LazyLock::new(|| Arc::new(tokio::sync::Semaphore::new(1)));
fn cancelled(c: &Control) -> Result<(), Error> {
    if c.is_cancelled() {
        Err(Error::Cancelled)
    } else {
        Ok(())
    }
}
pub async fn stage(
    paths: Vec<PathBuf>,
    kind: Kind,
    control: Control,
) -> Result<Vec<Arc<Staged>>, Error> {
    stage_input(attachments::Input::Paths(paths, Some(kind)), control).await
}
pub async fn stage_input(
    input: attachments::Input,
    control: Control,
) -> Result<Vec<Arc<Staged>>, Error> {
    let permit = tokio::select! {_ = control.cancelled()=>return Err(Error::Cancelled),p=PREPARE.acquire()=>p.map_err(|_|Error::File)?};
    crate::attachment_worker::blocking(control.clone(), move || {
        let _permit = permit;
        cancelled(&control)?;
        let (paths, kind) = match input {
            attachments::Input::Png(bytes) => {
                return Ok(vec![Arc::new(prepare_reader(
                    Box::new(io::Cursor::new(bytes)),
                    "Pasted image.png".into(),
                    Kind::Photo,
                    &control,
                )?)]);
            }
            attachments::Input::Paths(paths, kind) => (paths, kind),
        };
        if kind == Some(Kind::Voice) {
            return Err(Error::File);
        }
        if paths.is_empty() || paths.len() > attachments::MAX_FILES {
            return Err(Error::Limit);
        }
        // Finder drags arrive as file IDs; name, type and checks need the path.
        #[cfg(target_os = "macos")]
        let paths: Vec<PathBuf> = paths.into_iter().map(crate::macos::file_path).collect();
        let mut files = Vec::new();
        let mut total = 0u64;
        for path in &paths {
            let metadata = std::fs::symlink_metadata(path).map_err(|_| Error::File)?;
            if !metadata.is_file() {
                return Err(Error::File);
            }
            total = total.checked_add(metadata.len()).ok_or(Error::Limit)?;
            if total > attachments::MAX_BYTES {
                return Err(Error::Limit);
            }
        }
        let mut prepared_total = 0u64;
        for path in paths {
            cancelled(&control)?;
            let extension = path
                .extension()
                .and_then(|e| e.to_str())
                .map(str::to_ascii_lowercase)
                .unwrap_or_default();
            // Files chosen as Photos and videos, dropped or pasted. Files
            // chosen as Files are always sent as they are.
            let kind = match kind {
                Some(Kind::Photo) | None if crate::outgoing_video::candidate(&extension) => {
                    Kind::Video
                }
                Some(kind) => kind,
                None if matches!(extension.as_str(), "jpg" | "jpeg" | "png") => Kind::Photo,
                None => Kind::Document,
            };
            let file = prepare(&path, kind, &control)?;
            prepared_total = prepared_total.checked_add(file.size).ok_or(Error::Limit)?;
            if prepared_total > attachments::MAX_BYTES {
                return Err(Error::Limit);
            }
            files.push(Arc::new(file));
        }
        Ok(files)
    })
    .await
}
fn unchanged(a: &Metadata, b: &Metadata) -> bool {
    a.is_file()
        && b.is_file()
        && a.len() == b.len()
        && a.modified()
            .ok()
            .zip(b.modified().ok())
            .is_some_and(|(a, b)| a == b)
}
fn prepare(path: &Path, kind: Kind, control: &Control) -> Result<Staged, Error> {
    let before = std::fs::symlink_metadata(path).map_err(|_| Error::File)?;
    if !before.is_file() {
        return Err(Error::File);
    }
    if before.len() > attachments::MAX_BYTES
        || (kind == Kind::Photo && before.len() > crate::photos::MAX_BYTES as u64)
    {
        return Err(Error::Limit);
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    let input = crate::windows_files::open_no_final_link(&options, path);
    #[cfg(not(windows))]
    let input = options.open(path);
    let input = input.map_err(|_| Error::File)?;
    let before = input.metadata().map_err(|_| Error::File)?;
    if !before.is_file() {
        return Err(Error::File);
    }
    if before.len() > attachments::MAX_BYTES
        || (kind == Kind::Photo && before.len() > crate::photos::MAX_BYTES as u64)
    {
        return Err(Error::Limit);
    }
    let name = path
        .file_name()
        .ok_or(Error::File)?
        .to_string_lossy()
        .chars()
        .filter(|c| !c.is_control() && !matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'))
        .collect::<String>();
    let file = prepare_reader(
        Box::new(input.try_clone().map_err(|_| Error::File)?),
        name,
        kind,
        control,
    )?;
    if file.size != before.len() || !unchanged(&before, &input.metadata().map_err(|_| Error::File)?)
    {
        return Err(Error::Changed);
    }
    Ok(file)
}
fn prepare_reader(
    mut input: Box<dyn Read>,
    name: String,
    mut kind: Kind,
    control: &Control,
) -> Result<Staged, Error> {
    let (mut width, mut height, mut seconds) = (0, 0, 0);
    let mut thumbnail = Vec::new();
    let mut preview = None;
    if kind == Kind::Video {
        let mut bytes = Vec::new();
        (&mut input)
            .take(crate::video::MAX_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| Error::File)?;
        cancelled(control)?;
        let clip = crate::outgoing_video::prepare(&bytes, control);
        cancelled(control)?;
        if let Some(clip) = clip {
            (width, height, seconds) = (clip.width, clip.height, clip.seconds);
            if let Some(poster) = clip.poster {
                thumbnail = jpeg_thumbnail(&poster)?;
                preview = Some(Arc::new(bounded(poster)?));
            }
        } else {
            kind = Kind::Document;
        }
        input = Box::new(io::Cursor::new(bytes).chain(input));
    }
    let photo = if kind == Kind::Photo {
        let mut bytes = Vec::new();
        (&mut input)
            .take(crate::photos::MAX_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| Error::File)?;
        if bytes.len() > crate::photos::MAX_BYTES {
            return Err(Error::Limit);
        }
        cancelled(control)?;
        let (dimensions, pixels) =
            crate::photos::decode_with_dimensions(&bytes, 512).ok_or(Error::Image)?;
        (width, height) = dimensions;
        thumbnail = jpeg_thumbnail(&pixels)?;
        preview = Some(Arc::new(pixels));
        Some(bytes)
    } else {
        None
    };
    let mime = if let Some(bytes) = &photo {
        match image::guess_format(bytes).map_err(|_| Error::Image)? {
            image::ImageFormat::Jpeg => "image/jpeg",
            image::ImageFormat::Png => "image/png",
            _ => return Err(Error::Image),
        }
    } else if kind == Kind::Video {
        "video/mp4"
    } else {
        mime(&name)
    }
    .to_owned();
    cancelled(control)?;
    let mut blob = tempfile::tempfile().map_err(|_| Error::File)?;
    let media = media_type(kind);
    let reader: Box<dyn Read> = if let Some(bytes) = photo {
        Box::new(io::Cursor::new(bytes))
    } else {
        input
    };
    let mut source = Keep {
        inner: reader,
        copy: (mime == "application/pdf").then(Vec::new),
    };
    let info = whatsapp_rust::wacore::upload::encrypt_media_streaming(
        CheckRead {
            inner: &mut source,
            control: control.clone(),
            left: attachments::MAX_BYTES + 1,
        },
        &mut blob,
        media,
    )
    .map_err(|_| {
        if control.is_cancelled() {
            Error::Cancelled
        } else {
            Error::File
        }
    })?;
    cancelled(control)?;
    if info.file_length > attachments::MAX_BYTES {
        return Err(Error::Limit);
    }
    let encrypted_len = blob.metadata().map_err(|_| Error::File)?.len();
    let document = source
        .copy
        .and_then(|pdf| crate::document_thumbnails::prepare(pdf, control));
    cancelled(control)?;
    Ok(Staged {
        id: crate::messaging::fresh_id().map_err(|_| Error::File)?,
        blob: Arc::new(blob),
        key: info.media_key,
        hash: info.file_sha256,
        encrypted_hash: info.file_enc_sha256,
        sidecar: info.streaming_sidecar,
        encrypted_len,
        size: info.file_length,
        kind,
        name,
        mime,
        width,
        height,
        thumbnail,
        preview,
        voice: None,
        seconds,
        document,
    })
}
fn media_type(kind: Kind) -> MediaType {
    match kind {
        Kind::Photo => MediaType::Image,
        Kind::Video => MediaType::Video,
        Kind::Document => MediaType::Document,
        Kind::Voice => MediaType::Audio,
    }
}
/// The small image embedded in the message, on white where transparent.
fn jpeg_thumbnail(pixels: &Pixels) -> Result<Vec<u8>, Error> {
    let mut image = image::RgbaImage::from_raw(pixels.width, pixels.height, pixels.rgba.clone())
        .ok_or(Error::Image)?;
    for pixel in image.pixels_mut() {
        let alpha = pixel[3] as u16;
        for c in 0..3 {
            pixel[c] = ((pixel[c] as u16 * alpha + 255 * (255 - alpha)) / 255) as u8;
        }
        pixel[3] = 255;
    }
    let thumb = image::DynamicImage::ImageRgba8(image)
        .thumbnail(240, 240)
        .to_rgb8();
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 80)
        .encode_image(&thumb)
        .map_err(|_| Error::Image)?;
    Ok(jpeg)
}
/// A video frame no larger than the review images of photos.
fn bounded(pixels: Pixels) -> Result<Pixels, Error> {
    if pixels.width <= 512 && pixels.height <= 512 {
        return Ok(pixels);
    }
    let image =
        image::RgbaImage::from_raw(pixels.width, pixels.height, pixels.rgba).ok_or(Error::Image)?;
    let image = image::DynamicImage::ImageRgba8(image)
        .thumbnail(512, 512)
        .into_rgba8();
    Ok(Pixels {
        width: image.width(),
        height: image.height(),
        rgba: image.into_raw(),
    })
}
fn mime(name: &str) -> &'static str {
    match name
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "pdf" => "application/pdf",
        "txt" => "text/plain",
        "csv" => "text/csv",
        "json" => "application/json",
        "zip" => "application/zip",
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "mp4" => "video/mp4",
        "mp3" => "audio/mpeg",
        "ogg" | "opus" => "audio/ogg",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        _ => "application/octet-stream",
    }
}
/// Keeps the plaintext of a PDF small enough to render for its thumbnail.
/// Larger files drop the copy and are sent without one.
struct Keep<R> {
    inner: R,
    copy: Option<Vec<u8>>,
}
impl<R: Read> Read for Keep<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        if let Some(copy) = &mut self.copy {
            if copy.len() + n > crate::pdf_preview::MAX_PDF_BYTES {
                self.copy = None;
            } else {
                copy.extend_from_slice(&buf[..n]);
            }
        }
        Ok(n)
    }
}
struct CheckRead<R> {
    inner: R,
    control: Control,
    left: u64,
}
impl<R: Read> Read for CheckRead<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.control.is_cancelled() {
            return Err(io::Error::other("cancelled"));
        }
        if self.left == 0 {
            return Err(io::Error::other("size limit"));
        }
        let len = buf.len().min(self.left as usize);
        let n = self.inner.read(&mut buf[..len])?;
        self.left -= n as u64;
        Ok(n)
    }
}
struct Body {
    file: Arc<Staged>,
    control: Control,
    progress: watch::Sender<u64>,
    _permit: Arc<tokio::sync::OwnedSemaphorePermit>,
}
struct Reader {
    _body: Arc<Body>,
    at: u64,
    last: Instant,
}
impl Read for Reader {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        if self._body.control.is_cancelled() {
            return Err(io::Error::other("cancelled"));
        }
        #[cfg(unix)]
        let n = std::os::unix::fs::FileExt::read_at(&*self._body.file.blob, bytes, self.at)?;
        #[cfg(windows)]
        let n = std::os::windows::fs::FileExt::seek_read(&*self._body.file.blob, bytes, self.at)?;
        self.at += n as u64;
        if self.last.elapsed() >= std::time::Duration::from_millis(100) {
            self.last = Instant::now();
            self._body.progress.send_replace(self.at);
        }
        Ok(n)
    }
}
struct UploadBody(Arc<Body>);
impl UploadSource for UploadBody {
    fn len(&self) -> u64 {
        self.0.file.encrypted_len
    }
    fn reader_from(&self, offset: u64) -> io::Result<Box<dyn Read + Send>> {
        if offset > self.len() {
            return Err(io::Error::other("invalid offset"));
        }
        Ok(Box::new(Reader {
            _body: self.0.clone(),
            at: offset,
            last: Instant::now(),
        }))
    }
}
pub struct Uploads(pub Arc<Client>);
#[async_trait::async_trait]
impl Uploader for Uploads {
    async fn upload(
        &self,
        file: Arc<Staged>,
        caption: String,
        destination: &Destination,
        control: Control,
        progress: watch::Sender<u64>,
    ) -> Result<Prepared, Error> {
        let permit = UPLOAD
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| Error::Upload)?;
        cancelled(&control)?;
        let info = EncryptedMediaInfo {
            media_key: file.key,
            file_sha256: file.hash,
            file_enc_sha256: file.encrypted_hash,
            file_length: file.size,
            streaming_sidecar: file.sidecar.clone(),
        };
        let body = Arc::new(Body {
            file: file.clone(),
            control,
            progress,
            _permit: Arc::new(permit),
        });
        let client = self.0.clone();
        let cancel = body.control.clone();
        let media = media_type(file.kind);
        let page = file.document.as_ref().map(|d| d.jpeg.clone());
        let key = file.key;
        let (uploaded, thumbnail) = crate::attachment_worker::upload(cancel, async move {
            let uploaded = client
                .upload_stream(UploadBody(body), info, media)
                .await
                .map_err(|_| Error::Upload)?;
            // Optional, like WhatsApp Web's: a failed thumbnail upload sends
            // the document without one rather than failing or retrying it.
            let thumbnail = match page {
                Some(jpeg) => tokio::time::timeout(
                    THUMBNAIL_TIMEOUT,
                    client.upload(
                        jpeg,
                        MediaType::DocumentThumbnail,
                        whatsapp_rust::UploadOptions::new().with_media_key(key),
                    ),
                )
                .await
                .ok()
                .and_then(Result::ok)
                .filter(|t| t.media_key == key)
                .map(|t| Thumbnail {
                    direct_path: t.direct_path,
                    hash: t.file_sha256,
                    encrypted_hash: t.file_enc_sha256,
                }),
                None => None,
            };
            Ok((uploaded, thumbnail))
        })
        .await?;
        message(
            &file,
            caption,
            destination,
            Uploaded {
                url: uploaded.url,
                direct_path: uploaded.direct_path,
                timestamp: uploaded.media_key_timestamp,
                thumbnail,
            },
        )
    }
}
/// Bounds the extra wait after the document itself has uploaded.
const THUMBNAIL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);
struct Uploaded {
    url: String,
    direct_path: String,
    timestamp: i64,
    thumbnail: Option<Thumbnail>,
}
/// An uploaded `thumbnail-document`, encrypted with the document's media key.
struct Thumbnail {
    direct_path: String,
    hash: [u8; 32],
    encrypted_hash: [u8; 32],
}
fn message(
    file: &Staged,
    caption: String,
    destination: &Destination,
    uploaded: Uploaded,
) -> Result<Prepared, Error> {
    let mut message = wa::Message::default();
    if let Some(voice) = &file.voice {
        let mut audio = wa::message::AudioMessage::default();
        audio.url = Some(uploaded.url);
        audio.direct_path = Some(uploaded.direct_path);
        audio.media_key = Some(file.key.to_vec());
        audio.file_sha256 = Some(file.hash.to_vec());
        audio.file_enc_sha256 = Some(file.encrypted_hash.to_vec());
        audio.file_length = Some(file.size);
        audio.media_key_timestamp = Some(uploaded.timestamp);
        audio.mimetype = Some(file.mime.clone());
        audio.streaming_sidecar = file.sidecar.clone();
        audio.ptt = Some(true);
        audio.seconds = Some(voice.seconds);
        audio.waveform = Some(voice.waveform.clone());
        message.audio_message = MessageField::some(audio);
    } else if file.kind == Kind::Photo {
        let mut image = wa::message::ImageMessage::default();
        image.url = Some(uploaded.url);
        image.direct_path = Some(uploaded.direct_path);
        image.media_key = Some(file.key.to_vec());
        image.file_sha256 = Some(file.hash.to_vec());
        image.file_enc_sha256 = Some(file.encrypted_hash.to_vec());
        image.file_length = Some(file.size);
        image.media_key_timestamp = Some(uploaded.timestamp);
        image.mimetype = Some(file.mime.clone());
        image.caption = Some(caption);
        image.width = Some(file.width);
        image.height = Some(file.height);
        image.jpeg_thumbnail = Some(file.thumbnail.clone());
        message.image_message = MessageField::some(image);
    } else if file.kind == Kind::Video {
        let mut video = wa::message::VideoMessage::default();
        video.url = Some(uploaded.url);
        video.direct_path = Some(uploaded.direct_path);
        video.media_key = Some(file.key.to_vec());
        video.file_sha256 = Some(file.hash.to_vec());
        video.file_enc_sha256 = Some(file.encrypted_hash.to_vec());
        video.file_length = Some(file.size);
        video.media_key_timestamp = Some(uploaded.timestamp);
        video.mimetype = Some(file.mime.clone());
        video.caption = Some(caption);
        video.seconds = Some(file.seconds);
        video.width = Some(file.width);
        video.height = Some(file.height);
        video.streaming_sidecar = file.sidecar.clone();
        if !file.thumbnail.is_empty() {
            video.jpeg_thumbnail = Some(file.thumbnail.clone());
        }
        message.video_message = MessageField::some(video);
    } else {
        let mut doc = wa::message::DocumentMessage::default();
        doc.url = Some(uploaded.url);
        doc.direct_path = Some(uploaded.direct_path);
        doc.media_key = Some(file.key.to_vec());
        doc.file_sha256 = Some(file.hash.to_vec());
        doc.file_enc_sha256 = Some(file.encrypted_hash.to_vec());
        doc.file_length = Some(file.size);
        doc.media_key_timestamp = Some(uploaded.timestamp);
        doc.mimetype = Some(file.mime.clone());
        doc.file_name = Some(file.name.clone());
        doc.title = Some(file.name.clone());
        doc.caption = Some(caption);
        if let Some(page) = &file.document {
            doc.page_count = page.pages;
            if !page.embedded.is_empty() {
                doc.jpeg_thumbnail = Some(page.embedded.clone());
            }
            if let Some(thumbnail) = uploaded.thumbnail {
                doc.thumbnail_direct_path = Some(thumbnail.direct_path);
                doc.thumbnail_sha256 = Some(thumbnail.hash.to_vec());
                doc.thumbnail_enc_sha256 = Some(thumbnail.encrypted_hash.to_vec());
                doc.thumbnail_width = Some(page.width);
                doc.thumbnail_height = Some(page.height);
            }
        }
        message.document_message = MessageField::some(doc);
    }
    crate::protocol_actions::quote(&mut message, destination.reply.as_ref(), &destination.owner)
        .map_err(|_| Error::Archive)?;
    let (text, content, thumbnail) = crate::protocol_content::extract(&message);
    let text = text.unwrap_or_else(|| {
        let caption = content.body.as_deref().unwrap_or("");
        match file.kind {
            Kind::Voice => "[Audio message]".into(),
            Kind::Video => format!("[Video] {caption}"),
            _ => format!("[Photo] {caption}"),
        }
    });
    Ok(Prepared {
        raw: codec::message_to_vec(&message),
        text,
        content,
        thumbnail,
        visible: true,
    })
}

#[cfg(test)]
pub(crate) fn test_reader(file: Arc<Staged>) -> impl Read {
    struct Cipher {
        file: Arc<Staged>,
        at: u64,
    }
    impl Read for Cipher {
        fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
            #[cfg(unix)]
            let n = std::os::unix::fs::FileExt::read_at(&*self.file.blob, bytes, self.at)?;
            #[cfg(windows)]
            let n = std::os::windows::fs::FileExt::seek_read(&*self.file.blob, bytes, self.at)?;
            self.at += n as u64;
            Ok(n)
        }
    }
    Cipher { file, at: 0 }
}

/// Recorded Ogg/Opus stays in bounded memory; only ciphertext is staged on disk.
pub async fn stage_voice(
    clip: crate::voice_recorder::Clip,
    control: Control,
) -> Result<Arc<Staged>, Error> {
    if clip.bytes.is_empty()
        || clip.bytes.as_ref().len() > crate::voice_recorder::MAX_BYTES
        || clip.seconds == 0
        || clip.seconds > crate::voice_recorder::MAX_SECONDS
        || clip.waveform.len() != 64
        || !clip.bytes.starts_with(b"OggS")
        || !clip.bytes.windows(8).take(512).any(|b| b == b"OpusHead")
    {
        return Err(Error::File);
    }
    let permit = tokio::select! {_=control.cancelled()=>return Err(Error::Cancelled),p=PREPARE.acquire()=>p.map_err(|_|Error::File)?};
    crate::attachment_worker::blocking(control.clone(), move || {
        let _permit = permit;
        cancelled(&control)?;
        let mut blob = tempfile::tempfile().map_err(|_| Error::File)?;
        let info = whatsapp_rust::wacore::upload::encrypt_media_streaming(
            CheckRead {
                inner: io::Cursor::new(clip.bytes.clone()),
                control: control.clone(),
                left: crate::voice_recorder::MAX_BYTES as u64 + 1,
            },
            &mut blob,
            MediaType::Audio,
        )
        .map_err(|_| Error::File)?;
        cancelled(&control)?;
        let encrypted_len = blob.metadata().map_err(|_| Error::File)?.len();
        Ok(Arc::new(Staged {
            id: crate::messaging::fresh_id().map_err(|_| Error::File)?,
            blob: Arc::new(blob),
            key: info.media_key,
            hash: info.file_sha256,
            encrypted_hash: info.file_enc_sha256,
            sidecar: info.streaming_sidecar,
            encrypted_len,
            size: info.file_length,
            kind: Kind::Voice,
            name: "Voice message.ogg".into(),
            mime: "audio/ogg; codecs=opus".into(),
            width: 0,
            height: 0,
            thumbnail: Vec::new(),
            preview: None,
            seconds: clip.seconds,
            voice: Some(clip),
            document: None,
        }))
    })
    .await
}
