//! Native file pickers. Each returns nothing when the user cancels.
use std::path::PathBuf;

pub(crate) fn open_files(title: &str, kind: &str, extensions: &[&str]) -> Vec<PathBuf> {
    rfd::FileDialog::new()
        .set_title(title)
        .add_filter(kind, extensions)
        .pick_files()
        .unwrap_or_default()
}

/// Ask where to save. An existing file the user agreed to replace is removed
/// first, because the exporters only create new files.
pub(crate) fn save_file(title: &str, name: &str, kind: &str, extension: &str) -> Option<PathBuf> {
    let path = rfd::FileDialog::new()
        .set_title(title)
        .set_file_name(name)
        .add_filter(kind, &[extension])
        .save_file()?;
    let path = if path.extension().is_some() {
        path
    } else {
        path.with_extension(extension)
    };
    if path.is_file() {
        std::fs::remove_file(&path).ok()?;
    }
    Some(path)
}

/// Write a page to a temporary file and open it in the default browser, where
/// it can be printed or saved as PDF.
pub(crate) fn print_html(name: &str, html: &str) -> Result<(), String> {
    let folder = std::env::temp_dir().join("balance-print");
    std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or_default();
    let path = folder.join(format!("{}-{stamp}.html", name.trim()));
    std::fs::write(&path, html).map_err(|e| e.to_string())?;
    open_path(&path)
}

/// Open a draft in the program that .eml files belong to.
pub(crate) fn open_mail(mail: &balance::mail::Mail) -> Result<(), String> {
    let folder = std::env::temp_dir().join("balance-print");
    std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or_default();
    let path = folder.join(format!("email-{stamp}.eml"));
    std::fs::write(&path, mail.to_eml().map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    open_path(&path)
}

pub(crate) fn open_path(path: &std::path::Path) -> Result<(), String> {
    #[cfg(windows)]
    let mut command = {
        let mut command = std::process::Command::new("rundll32.exe");
        command.arg("url.dll,FileProtocolHandler");
        command
    };
    #[cfg(target_os = "macos")]
    let mut command = std::process::Command::new("open");
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut command = std::process::Command::new("xdg-open");
    command
        .arg(path)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Cannot open {}: {e}", path.display()))
}
