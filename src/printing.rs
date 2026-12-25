//! Pages as PDF files, made by the browser that comes with the computer.
use crate::{Error, Result};
use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// A day book of a busy year has a thousand pages.
const PATIENCE: Duration = Duration::from_secs(300);

/// Edge, Chrome or Chromium. All of them can print without a window.
fn browser() -> Option<PathBuf> {
    if let Some(chosen) = std::env::var_os("BALANCE_BROWSER") {
        return Some(chosen.into());
    }
    let mut places = Vec::new();
    for folder in ["ProgramFiles(x86)", "ProgramFiles", "LOCALAPPDATA"] {
        if let Some(folder) = std::env::var_os(folder) {
            let folder = PathBuf::from(folder);
            places.push(folder.join(r"Microsoft\Edge\Application\msedge.exe"));
            places.push(folder.join(r"Google\Chrome\Application\chrome.exe"));
        }
    }
    for path in [
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
        "/usr/bin/google-chrome",
        "/usr/bin/chromium",
        "/usr/bin/chromium-browser",
        "/usr/bin/microsoft-edge",
        "/snap/bin/chromium",
    ] {
        places.push(path.into());
    }
    places.into_iter().find(|path| path.is_file())
}

/// A folder of its own that goes away again.
struct Desk(PathBuf);
impl Desk {
    fn new() -> Result<Self> {
        let mut bytes = [0_u8; 8];
        getrandom::fill(&mut bytes).map_err(|e| fail(&e.to_string()))?;
        let age = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |age| age.as_nanos());
        let path = std::env::temp_dir().join(format!(
            "balance-pdf-{age:x}-{:x}",
            u64::from_ne_bytes(bytes)
        ));
        std::fs::create_dir(&path).map_err(|e| fail(&e.to_string()))?;
        Ok(Self(path))
    }
}
impl Drop for Desk {
    fn drop(&mut self) {
        // The browser lets go of its files a moment after it ends.
        for _ in 0..20 {
            if std::fs::remove_dir_all(&self.0).is_ok() || !self.0.exists() {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

fn fail(reason: &str) -> Error {
    Error::Validation(format!("Cannot make the PDF: {reason}"))
}

fn address(path: &Path) -> String {
    let mut out = String::from("file://");
    let text = path.to_string_lossy().replace('\\', "/");
    if !text.starts_with('/') {
        out.push('/');
    }
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"/:._-~".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// The page as a PDF file, on the paper its style asks for.
pub fn pdf(html: &str) -> Result<Vec<u8>> {
    let browser = browser().ok_or_else(|| {
        fail("it needs Microsoft Edge or Google Chrome. Save the page as .html instead")
    })?;
    let desk = Desk::new()?;
    let (page, out) = (desk.0.join("page.html"), desk.0.join("page.pdf"));
    // The page is only looked at: nothing in it may run or fetch anything.
    let html = html.replacen(
        "<head>",
        "<head><meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; style-src 'unsafe-inline'; img-src data:\">",
        1,
    );
    std::fs::write(&page, html).map_err(|e| fail(&e.to_string()))?;
    let mut command = Command::new(&browser);
    command
        .args([
            "--headless",
            "--disable-gpu",
            "--no-first-run",
            "--disable-extensions",
            "--disable-background-networking",
            "--no-pdf-header-footer",
            // Tags triple the size of a long report.
            "--disable-pdf-tagging",
        ])
        .arg(format!(
            "--user-data-dir={}",
            desk.0.join("profile").display()
        ))
        .arg(format!("--print-to-pdf={}", out.display()))
        .arg(address(&page))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = command.spawn().map_err(|e| fail(&e.to_string()))?;
    let started = Instant::now();
    loop {
        if child
            .try_wait()
            .map_err(|e| fail(&e.to_string()))?
            .is_some()
        {
            break;
        }
        if started.elapsed() > PATIENCE {
            let _ = child.kill();
            let _ = child.wait();
            return Err(fail("the browser took too long"));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let bytes = std::fs::read(&out).map_err(|_| fail("the browser made no file"))?;
    if !bytes.starts_with(b"%PDF") {
        return Err(fail("the browser made no PDF"));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_become_pdf_files() {
        assert_eq!(
            address(Path::new("/tmp/a b/é.html")),
            "file:///tmp/a%20b/%C3%A9.html"
        );
        if browser().is_none() {
            return;
        }
        let file = pdf("<!doctype html><html><head><title>Hello</title></head><body><p>Rupees 100</p></body></html>").unwrap();
        let text = pdf_extract::extract_text_from_mem(&file).unwrap();
        assert!(text.contains("Rupees 100"), "{text}");
    }
}
