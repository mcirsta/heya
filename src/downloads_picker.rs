//! Native file choosers: Linux desktop portal, macOS AppKit sheets and Windows
//! common item dialogs.
use crate::downloads::{Control, Error, Picker};
use std::path::PathBuf;
pub struct NativePicker(
    #[cfg_attr(
        not(any(target_os = "linux", target_os = "macos", windows)),
        allow(dead_code)
    )]
    pub tokio::sync::watch::Receiver<crate::preferences::Preferences>,
);
#[async_trait::async_trait]
impl Picker for NativePicker {
    async fn save(
        &self,
        name: &str,
        parent: &str,
        control: &Control,
    ) -> Result<Option<PathBuf>, Error> {
        if control.is_cancelled() {
            return Err(Error::Cancelled);
        }
        #[cfg(target_os = "linux")]
        {
            let folder = self.0.borrow().download_directory.clone();
            let create = folder.clone();
            crate::local_worker::run(move || std::fs::create_dir_all(create))
                .await
                .map_err(|_| Error::Storage)?
                .map_err(|_| Error::Destination)?;
            portal(name, parent, Some(&folder), control).await
        }
        #[cfg(target_os = "macos")]
        {
            let _ = parent;
            let folder = self.0.borrow().download_directory.clone();
            let create = folder.clone();
            crate::local_worker::run(move || std::fs::create_dir_all(create))
                .await
                .map_err(|_| Error::Storage)?
                .map_err(|_| Error::Destination)?;
            Ok(crate::macos::choose(0, name, Some(&folder), control)
                .await?
                .into_iter()
                .next())
        }
        #[cfg(windows)]
        {
            let folder = self.0.borrow().download_directory.clone();
            let create = folder.clone();
            crate::local_worker::run(move || std::fs::create_dir_all(create))
                .await
                .map_err(|_| Error::Storage)?
                .map_err(|_| Error::Destination)?;
            Ok(crate::windows_dialogs::choose(
                crate::windows_dialogs::Dialog::Save,
                &windows_file_name(name),
                Some(&folder),
                parent,
                control,
            )
            .await?
            .into_iter()
            .next())
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
        {
            let _ = (name, parent);
            Err(Error::Picker)
        }
    }
}
#[cfg(target_os = "linux")]
async fn portal(
    name: &str,
    parent: &str,
    folder: Option<&std::path::Path>,
    control: &Control,
) -> Result<Option<PathBuf>, Error> {
    let connection = zbus::Connection::session()
        .await
        .map_err(|_| Error::Picker)?;
    let result = portal_request(&connection, name, parent, folder, control).await;
    let _ = connection.close().await;
    result
}

#[cfg(target_os = "linux")]
async fn portal_request(
    connection: &zbus::Connection,
    name: &str,
    parent: &str,
    folder: Option<&std::path::Path>,
    control: &Control,
) -> Result<Option<PathBuf>, Error> {
    let paths = portal_choice(
        connection,
        parent,
        Choice {
            method: "SaveFile",
            title: "Save attachment",
            name,
            images: false,
            directory: false,
            folder,
        },
        control,
    )
    .await?;
    Ok(paths.into_iter().next())
}

pub async fn open(images: bool, parent: &str, control: &Control) -> Result<Vec<PathBuf>, Error> {
    #[cfg(target_os = "linux")]
    {
        let connection = zbus::Connection::session()
            .await
            .map_err(|_| Error::Picker)?;
        let result = portal_choice(
            &connection,
            parent,
            Choice {
                method: "OpenFile",
                title: if images {
                    "Choose photos and videos"
                } else {
                    "Choose files"
                },
                name: "",
                images,
                directory: false,
                folder: None,
            },
            control,
        )
        .await;
        let _ = connection.close().await;
        result
    }
    #[cfg(target_os = "macos")]
    {
        let _ = parent;
        crate::macos::choose(if images { 2 } else { 1 }, "", None, control).await
    }
    #[cfg(windows)]
    {
        let dialog = if images {
            crate::windows_dialogs::Dialog::Photos
        } else {
            crate::windows_dialogs::Dialog::Documents
        };
        crate::windows_dialogs::choose(dialog, "", None, parent, control).await
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        let _ = (images, parent, control);
        Err(Error::Picker)
    }
}
pub async fn folder(
    parent: &str,
    current: &std::path::Path,
    control: &Control,
) -> Result<Option<PathBuf>, Error> {
    #[cfg(target_os = "linux")]
    {
        let connection = zbus::Connection::session()
            .await
            .map_err(|_| Error::Picker)?;
        let result = portal_choice(
            &connection,
            parent,
            Choice {
                method: "OpenFile",
                title: "Choose download folder",
                name: "",
                images: false,
                directory: true,
                folder: Some(current),
            },
            control,
        )
        .await;
        let _ = connection.close().await;
        let path = result?.into_iter().next();
        if let Some(ref selected) = path {
            let check = selected.clone();
            if !crate::local_worker::run(move || check.is_dir())
                .await
                .map_err(|_| Error::Destination)?
            {
                return Err(Error::Destination);
            }
        }
        Ok(path)
    }
    #[cfg(target_os = "macos")]
    {
        let _ = parent;
        Ok(crate::macos::choose(3, "", Some(current), control)
            .await?
            .into_iter()
            .next())
    }
    #[cfg(windows)]
    {
        Ok(crate::windows_dialogs::choose(
            crate::windows_dialogs::Dialog::Folder,
            "",
            Some(current),
            parent,
            control,
        )
        .await?
        .into_iter()
        .next())
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    {
        let _ = (parent, current, control);
        Err(Error::Picker)
    }
}
#[cfg(target_os = "linux")]
struct Choice<'a> {
    method: &'a str,
    title: &'a str,
    name: &'a str,
    images: bool,
    directory: bool,
    folder: Option<&'a std::path::Path>,
}
#[cfg(target_os = "linux")]
async fn portal_choice(
    connection: &zbus::Connection,
    parent: &str,
    choice: Choice<'_>,
    control: &Control,
) -> Result<Vec<PathBuf>, Error> {
    let Choice {
        method,
        title,
        name,
        images,
        directory,
        folder,
    } = choice;
    use futures_util::StreamExt;
    use std::collections::HashMap;
    use zbus::{
        Proxy,
        zvariant::{OwnedObjectPath, OwnedValue, Value},
    };
    if control.is_cancelled() {
        return Err(Error::Cancelled);
    }
    let mut random = [0; 12];
    getrandom::fill(&mut random).map_err(|_| Error::Picker)?;
    let token = format!(
        "heya_{}",
        random
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    );
    let sender = connection
        .unique_name()
        .ok_or(Error::Picker)?
        .as_str()
        .trim_start_matches(':')
        .replace('.', "_");
    let path = format!("/org/freedesktop/portal/desktop/request/{sender}/{token}");
    let request = Proxy::new(
        connection,
        "org.freedesktop.portal.Desktop",
        path.as_str(),
        "org.freedesktop.portal.Request",
    )
    .await
    .map_err(|_| Error::Picker)?;
    // Subscribe before SaveFile: its Response may precede the method reply.
    let mut responses = request
        .receive_signal("Response")
        .await
        .map_err(|_| Error::Picker)?;
    let chooser = Proxy::new(
        connection,
        "org.freedesktop.portal.Desktop",
        "/org/freedesktop/portal/desktop",
        "org.freedesktop.portal.FileChooser",
    )
    .await
    .map_err(|_| Error::Picker)?;
    let mut options = HashMap::from([
        ("handle_token", Value::from(token.as_str())),
        ("current_name", Value::from(name)),
        ("modal", Value::from(!parent.is_empty())),
    ]);
    if let Some(folder) = folder {
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let mut path = folder.as_os_str().as_bytes().to_vec();
            path.push(0);
            options.insert("current_folder", Value::from(path));
        }
    }
    if method == "OpenFile" {
        options.remove("current_name");
        options.insert("multiple", Value::from(!directory));
        options.insert("directory", Value::from(directory));
        if images {
            options.insert(
                "filters",
                Value::from(vec![(
                    "Photos and videos",
                    vec![
                        (1u32, "image/jpeg"),
                        (1u32, "image/png"),
                        (1u32, "video/mp4"),
                        (1u32, "video/x-m4v"),
                        (1u32, "video/quicktime"),
                    ],
                )]),
            );
        }
    }
    let response = async {
        let returned: OwnedObjectPath = chooser
            .call(method, &(parent, title, options))
            .await
            .map_err(|_| Error::Picker)?;
        if returned.as_str() != path {
            return Err(Error::Picker);
        }
        let response = responses.next().await.ok_or(Error::Picker)?;
        let (code, results): (u32, HashMap<String, OwnedValue>) =
            response.body().deserialize().map_err(|_| Error::Picker)?;
        match code {
            0 => {
                let uris = results
                    .get("uris")
                    .ok_or(Error::Picker)?
                    .try_clone()
                    .map_err(|_| Error::Picker)?;
                let uris: Vec<String> = uris.try_into().map_err(|_| Error::Picker)?;
                if uris.is_empty() || uris.len() > if method == "SaveFile" { 1 } else { 100 } {
                    return Err(Error::Picker);
                }
                uris.iter()
                    .map(|uri| {
                        url::Url::parse(uri)
                            .ok()
                            .and_then(|u| u.to_file_path().ok())
                            .filter(|p| p.is_absolute())
                            .ok_or(Error::Picker)
                    })
                    .collect()
            }
            1 => Ok(Vec::new()),
            _ => Err(Error::Picker),
        }
    };
    tokio::select! {
        result = response => result,
        _ = control.cancelled() => {
            let _ = tokio::time::timeout(std::time::Duration::from_secs(1), request.call::<_,_,()>("Close",&())).await;
            Err(Error::Cancelled)
        }
    }
}

/// A suggested name the Windows save dialog accepts as one plain file name.
/// The sender chooses the document name, so characters Windows rejects
/// (`<>:"/\|?*` and controls; `:` would also name an alternate data stream)
/// become `_`, trailing dots and spaces go, and reserved device names such as
/// `CON` or `com1.txt` get a `_` prefix. At most 255 UTF-16 units, keeping a
/// short extension.
#[cfg(any(windows, test))]
fn windows_file_name(name: &str) -> String {
    const MAX: usize = 255;
    let mut name: String = name
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trim = |name: &mut String| name.truncate(name.trim_end_matches(['.', ' ']).len());
    trim(&mut name);
    let stem = name.split('.').next().unwrap_or_default().trim_end();
    let reserved = matches!(
        stem.to_ascii_uppercase().as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || {
        let upper = stem.to_uppercase();
        (upper.starts_with("COM") || upper.starts_with("LPT"))
            && upper.chars().count() == 4
            && upper
                .chars()
                .nth(3)
                .is_some_and(|c| c.is_ascii_digit() || matches!(c, '¹' | '²' | '³'))
    };
    if reserved {
        name.insert(0, '_');
    }
    if name.encode_utf16().count() > MAX {
        let extension = name
            .rfind('.')
            .map(|dot| name[dot..].to_owned())
            .filter(|e| e.encode_utf16().count() <= 16)
            .unwrap_or_default();
        let room = MAX - extension.encode_utf16().count();
        let mut stem = String::new();
        for c in name[..name.len() - extension.len()].chars() {
            if stem.encode_utf16().count() + c.len_utf16() > room {
                break;
            }
            stem.push(c);
        }
        trim(&mut stem);
        name = stem + &extension;
    }
    if name.is_empty() {
        "Download".to_owned()
    } else {
        name
    }
}

#[cfg(test)]
mod windows_name_tests {
    use super::windows_file_name as name;

    #[test]
    fn windows_names_drop_reserved_characters_devices_and_trailing_dots() {
        assert_eq!(name("Report 2026.pdf"), "Report 2026.pdf");
        assert_eq!(name("résumé 你好 😀.pdf"), "résumé 你好 😀.pdf");
        assert_eq!(
            name(r#"a<b>c:d"e/f\g|h?i*j.txt"#),
            "a_b_c_d_e_f_g_h_i_j.txt"
        );
        assert_eq!(name("evil.pdf:Zone.Identifier"), "evil.pdf_Zone.Identifier");
        assert_eq!(name("line\nbreak\u{7}.txt"), "line_break_.txt");
        assert_eq!(name("trailing. . "), "trailing");
        assert_eq!(name("CON"), "_CON");
        assert_eq!(name("con.txt"), "_con.txt");
        assert_eq!(name("Nul .tar.gz"), "_Nul .tar.gz");
        assert_eq!(name("COM1.log"), "_COM1.log");
        assert_eq!(name("lpt9"), "_lpt9");
        assert_eq!(name("COM¹"), "_COM¹");
        assert_eq!(name("CONSOLE.txt"), "CONSOLE.txt");
        assert_eq!(name("COM10.txt"), "COM10.txt");
        assert_eq!(name(""), "Download");
        assert_eq!(name("..."), "Download");
    }

    #[test]
    fn long_windows_names_keep_their_extension_within_255_units() {
        let long = format!("{}.pdf", "a".repeat(400));
        let short = name(&long);
        assert_eq!(short.encode_utf16().count(), 255);
        assert!(short.ends_with("aaa.pdf"));
        // Never splits a surrogate pair.
        let emoji = format!("{}.pdf", "😀".repeat(200));
        let short = name(&emoji);
        assert!(short.encode_utf16().count() <= 255);
        assert!(short.ends_with("😀.pdf"));
        // A long "extension" is just part of the name.
        let dotted = format!("x.{}", "b".repeat(300));
        assert_eq!(name(&dotted).encode_utf16().count(), 255);
    }
}

#[cfg(all(test, target_os = "linux"))]
#[path = "downloads_picker_tests.rs"]
mod tests;
