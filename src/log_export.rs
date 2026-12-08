//! Saves Heya's startup logs as one ZIP file where the user chooses, to send
//! with a problem report. The logs hold no account data (startup.rs); nothing
//! else is added.
use crate::{
    downloads::{Control, Error, Picker, Progress},
    downloads_file::Partial,
    startup,
    zip_store::ZipWriter,
};
use std::{io::Read, path::Path};

/// Whether this platform writes startup logs without being asked to.
pub fn available() -> bool {
    startup::log_directory().is_some()
}

struct Log {
    name: String,
    modified: Option<chrono::NaiveDateTime>,
    bytes: Vec<u8>,
}

/// The startup logs in `directory`, oldest first. Links and other files are
/// left out.
fn collect(directory: &Path) -> Vec<Log> {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return Vec::new();
    };
    let mut logs: Vec<Log> = entries
        .flatten()
        .filter(|entry| startup::is_startup_log(&entry.path()))
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .filter_map(|entry| {
            let file = std::fs::File::open(entry.path()).ok()?;
            let modified = file.metadata().and_then(|data| data.modified()).ok();
            let mut bytes = Vec::new();
            // Startup never writes more than the limit.
            file.take(startup::LOG_LIMIT).read_to_end(&mut bytes).ok()?;
            Some(Log {
                name: entry.file_name().into_string().ok()?,
                modified: modified
                    .map(|time| chrono::DateTime::<chrono::Local>::from(time).naive_local()),
                bytes,
            })
        })
        .collect();
    logs.sort_by(|a, b| a.name.cmp(&b.name));
    logs
}

/// Asks where to save and writes the ZIP. Returns its file name.
pub async fn export(
    directory: Option<std::path::PathBuf>,
    picker: &dyn Picker,
    parent: &str,
    control: &Control,
) -> Result<String, Error> {
    let directory = directory.ok_or(Error::Unavailable)?;
    let logs = crate::local_worker::run(move || collect(&directory))
        .await
        .map_err(|_| Error::Storage)?;
    if logs.is_empty() {
        return Err(Error::Unavailable);
    }
    let name = format!(
        "heya-logs-{}.zip",
        chrono::Local::now().format("%Y-%m-%d-%H%M")
    );
    let path = picker
        .save(&name, parent, control)
        .await?
        .ok_or(Error::Cancelled)?;
    let name = path
        .file_name()
        .map_or(name, |name| name.to_string_lossy().into_owned());
    let control = control.clone();
    crate::local_worker::run(move || {
        let progress = tokio::sync::watch::channel(Progress::default()).0;
        let (partial, sink) = Partial::create(path, control, progress)?;
        let mut zip = ZipWriter::new(sink);
        for log in logs {
            zip.add(&log.name, log.modified, &mut &log.bytes[..])
                .map_err(|_| Error::Storage)?;
        }
        partial.publish(zip.finish().map_err(|_| Error::Storage)?)
    })
    .await
    .map_err(|_| Error::Storage)??;
    Ok(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    struct Choose(Option<PathBuf>);
    #[async_trait::async_trait]
    impl Picker for Choose {
        async fn save(&self, name: &str, _: &str, _: &Control) -> Result<Option<PathBuf>, Error> {
            assert!(name.starts_with("heya-logs-") && name.ends_with(".zip"));
            Ok(self.0.clone())
        }
    }

    #[tokio::test]
    async fn the_zip_holds_only_startup_logs() {
        let logs = tempfile::tempdir().unwrap();
        let saved = tempfile::tempdir().unwrap();
        let target = saved.path().join("report.zip");
        let picker = Choose(Some(target.clone()));
        let control = Control::default();
        let directory = || Some(logs.path().to_owned());
        let export = |picker: Choose| {
            let control = control.clone();
            async move { export(directory(), &picker, "", &control).await }
        };
        // Nothing to save: no file chooser result is used.
        assert_eq!(
            export(Choose(Some(target.clone()))).await,
            Err(Error::Unavailable)
        );
        assert!(!target.exists());

        std::fs::write(logs.path().join("startup-2-20.log"), "second\n").unwrap();
        std::fs::write(logs.path().join("startup-1-10.log"), "first\n").unwrap();
        std::fs::write(logs.path().join("private.txt"), "not a log").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(
            logs.path().join("private.txt"),
            logs.path().join("startup-3-30.log"),
        )
        .unwrap();
        assert_eq!(export(Choose(None)).await, Err(Error::Cancelled));
        assert_eq!(std::fs::read_dir(saved.path()).unwrap().count(), 0);

        assert_eq!(export(picker).await.as_deref(), Ok("report.zip"));
        let mut zip = zip::ZipArchive::new(std::fs::File::open(&target).unwrap()).unwrap();
        let mut found = Vec::new();
        for index in 0..zip.len() {
            let mut entry = zip.by_index(index).unwrap();
            let mut text = String::new();
            entry.read_to_string(&mut text).unwrap();
            found.push((entry.name().unwrap().into_owned(), text));
        }
        assert_eq!(
            found,
            [
                ("startup-1-10.log".to_owned(), "first\n".to_owned()),
                ("startup-2-20.log".to_owned(), "second\n".to_owned()),
            ]
        );
    }
}
