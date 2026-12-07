//! Starts Heya at login through the desktop's autostart directory.
use std::{
    io::{self, Write},
    path::{Path, PathBuf},
};

const FILE: &str = "org.heya.Heya.desktop";

/// Starts `program` at login, or nothing.
pub fn apply_login_item(program: Option<&Path>) -> Option<()> {
    let directory = directories::BaseDirs::new()?.config_dir().join("autostart");
    set_login_item(&directory, program).ok()
}

fn set_login_item(directory: &Path, program: Option<&Path>) -> io::Result<()> {
    let path: PathBuf = directory.join(FILE);
    let before = match std::fs::read_to_string(&path) {
        Ok(text) => Some(text),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    let Some(program) = program else {
        return before.map_or(Ok(()), |_| std::fs::remove_file(&path));
    };
    let entry = entry(program).ok_or_else(|| io::Error::other("Unsupported program path"))?;
    // The desktop's own startup settings can disable the entry; leave it so.
    if before.is_some_and(|text| text == entry || disabled(&text)) {
        return Ok(());
    }
    std::fs::create_dir_all(directory)?;
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    file.write_all(entry.as_bytes())?;
    file.as_file().sync_all()?;
    crate::atomic_replace::persist(file, &path).map_err(io::Error::other)?;
    Ok(())
}

fn disabled(text: &str) -> bool {
    text.lines().any(|line| {
        line.split_once('=').is_some_and(|(key, value)| {
            matches!(
                (key.trim(), value.trim()),
                ("Hidden", "true") | ("X-GNOME-Autostart-enabled", "false")
            )
        })
    })
}

/// None for a path a desktop entry cannot name. `TryExec` makes the desktop
/// skip the entry once the program is gone.
fn entry(program: &Path) -> Option<String> {
    let path = program.to_str()?;
    if path.chars().any(char::is_control) || path.contains('=') {
        return None;
    }
    Some(format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=Heya\n\
         Comment=Start Heya when you sign in\n\
         TryExec={}\n\
         Exec={} --background\n\
         Icon=org.heya.Heya\n\
         Terminal=false\n\
         StartupNotify=false\n",
        path.replace('\\', "\\\\"),
        quoted(path)
    ))
}

/// Quoted for `Exec`, then escaped as a desktop-entry string.
fn quoted(path: &str) -> String {
    let path = path.replace('%', "%%");
    if path
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "/_.+-".contains(c))
    {
        return path;
    }
    let mut argument = String::from('"');
    for c in path.chars() {
        if "\\\"`$".contains(c) {
            argument.push('\\');
        }
        argument.push(c);
    }
    argument.push('"');
    argument.replace('\\', "\\\\")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_entries_are_written_updated_and_removed() {
        let temp = tempfile::tempdir().unwrap();
        // The autostart directory need not exist.
        let directory = temp.path().join("autostart");
        let path = directory.join(FILE);
        set_login_item(&directory, None).unwrap();
        assert!(!directory.exists());
        set_login_item(&directory, Some(Path::new("/opt/heya/heya"))).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("\nExec=/opt/heya/heya --background\n"));
        assert!(text.contains("\nTryExec=/opt/heya/heya\n"));
        // It follows the program.
        set_login_item(&directory, Some(Path::new("/usr/bin/heya"))).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("\nExec=/usr/bin/heya --background\n"));
        assert_eq!(std::fs::read_dir(&directory).unwrap().count(), 1);
        set_login_item(&directory, None).unwrap();
        assert!(!path.exists());
        set_login_item(&directory, None).unwrap();
    }

    #[test]
    fn entries_disabled_in_the_desktops_settings_stay_disabled() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join(FILE);
        for line in ["Hidden=true", "X-GNOME-Autostart-enabled=false"] {
            let text = format!("[Desktop Entry]\nExec=/old/heya\n{line}\n");
            std::fs::write(&path, &text).unwrap();
            set_login_item(temp.path(), Some(Path::new("/usr/bin/heya"))).unwrap();
            assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
            // Switching it off in Heya still removes it.
            set_login_item(temp.path(), None).unwrap();
            assert!(!path.exists());
        }
    }

    #[test]
    fn unusual_program_paths_are_quoted_or_refused() {
        assert_eq!(quoted("/usr/bin/heya"), "/usr/bin/heya");
        assert_eq!(quoted("/home/a b/100%/ü"), "\"/home/a b/100%%/ü\"");
        assert_eq!(quoted("/a$b\"c\\d"), r#""/a\\$b\\"c\\\\d""#);
        assert_eq!(entry(Path::new("/a\nExec=evil")), None);
    }

    /// The desktop's own parser agrees, where it is installed.
    #[test]
    fn the_entry_is_a_valid_desktop_file() {
        let temp = tempfile::tempdir().unwrap();
        for program in ["/usr/bin/heya", "/home/a b/$x/heya ü"] {
            set_login_item(temp.path(), Some(Path::new(program))).unwrap();
            let Ok(output) = std::process::Command::new("desktop-file-validate")
                .arg(temp.path().join(FILE))
                .output()
            else {
                return;
            };
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stdout)
            );
        }
    }
}
