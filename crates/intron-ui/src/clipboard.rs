//! Clipboard access for the composer.
//!
//! The OS clipboard is used when it is reachable. Every copy also writes an
//! OSC 52 sequence to the terminal, which is the only clipboard channel that
//! survives SSH, a multiplexer, or a headless session where arboard has no
//! display. Terminals and tmux may ignore OSC 52 unless it is enabled, so the
//! two paths are independent: the internal kill ring remains the final
//! fallback for a yank.

use std::io::Write;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;

/// Raw RGBA pixels copied from the clipboard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardImage {
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
}

/// The OS clipboard operations, behind a trait so the fallback order can be
/// tested without a display.
pub trait ClipboardBackend: Send + Sync {
    /// Write `text` to the OS clipboard. Returns whether it succeeded.
    fn copy(&self, text: &str) -> bool;

    /// Read the OS clipboard. `None` when it is unavailable or empty.
    fn paste(&self) -> Option<String>;

    /// Read an image from the OS clipboard. The default keeps text-only test
    /// backends and headless targets compiling without an image path.
    fn paste_image(&self) -> Option<ClipboardImage> {
        None
    }
}

/// arboard-backed clipboard. One handle lives for the lifetime of the TUI:
/// the X11 and Wayland implementations serve selection requests from a
/// background thread that stops when the handle is dropped, so opening a
/// fresh handle per operation would clear the clipboard (and arboard prints a
/// warning under a terminal when that happens too quickly). The handle is
/// behind a mutex because the trait is shared and `get_text` needs `&mut`.
#[derive(Default)]
pub struct SystemClipboard {
    clipboard: std::sync::Mutex<Option<arboard::Clipboard>>,
}

impl SystemClipboard {
    fn with_clipboard<R>(&self, f: impl FnOnce(&mut arboard::Clipboard) -> R) -> Option<R> {
        let mut guard = match self.clipboard.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if guard.is_none() {
            *guard = arboard::Clipboard::new().ok();
        }
        guard.as_mut().map(f)
    }
}

impl ClipboardBackend for SystemClipboard {
    fn copy(&self, text: &str) -> bool {
        self.with_clipboard(|clipboard| clipboard.set_text(text.to_owned()).is_ok())
            .unwrap_or(false)
    }

    fn paste(&self) -> Option<String> {
        self.with_clipboard(|clipboard| clipboard.get_text().ok())
            .flatten()
            .filter(|text| !text.is_empty())
    }

    fn paste_image(&self) -> Option<ClipboardImage> {
        let image = self
            .with_clipboard(|clipboard| clipboard.get_image().ok())
            .flatten()?;
        let expected = image.width.checked_mul(image.height)?.checked_mul(4)?;
        if image.width == 0 || image.height == 0 || image.bytes.len() != expected {
            return None;
        }
        Some(ClipboardImage {
            width: image.width,
            height: image.height,
            rgba: image.bytes.into_owned(),
        })
    }
}

/// The OSC 52 sequence that asks the terminal to put `text` on the clipboard:
/// `ESC ] 52 ; c ; <base64> BEL`.
pub fn osc52(text: &str) -> String {
    format!("\x1b]52;c;{}\x07", STANDARD.encode(text.as_bytes()))
}

/// Emit an OSC 52 copy without going through the OS clipboard. This is a
/// best-effort terminal fallback; a terminal that does not understand OSC 52
/// (or tmux without `set-clipboard on`) silently ignores it.
pub fn emit_osc52(text: &str) {
    let mut stdout = std::io::stdout().lock();
    let _ = stdout.write_all(osc52(text).as_bytes());
    let _ = stdout.flush();
}

/// Prefer the OS clipboard, then the caller's internal-ring fallback. Empty
/// clipboard contents count as unavailable.
pub fn paste_or_ring(
    backend: &dyn ClipboardBackend,
    ring_fallback: Option<String>,
) -> Option<String> {
    match backend.paste() {
        Some(text) if !text.is_empty() => Some(text),
        _ => ring_fallback,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    #[derive(Default)]
    struct FakeClipboard {
        copied: Arc<Mutex<Vec<String>>>,
        paste: Option<String>,
        copy_ok: bool,
    }

    impl ClipboardBackend for FakeClipboard {
        fn copy(&self, text: &str) -> bool {
            self.copied
                .lock()
                .expect("fake clipboard mutex")
                .push(text.to_string());
            self.copy_ok
        }

        fn paste(&self) -> Option<String> {
            self.paste.clone()
        }
    }

    #[test]
    fn osc52_encodes_base64_with_bel() {
        assert_eq!(osc52("hi"), "\x1b]52;c;aGk=\x07");
    }

    #[test]
    fn the_backend_records_copies_and_reports_success() {
        let copied = Arc::new(Mutex::new(Vec::new()));
        let backend = FakeClipboard {
            copied: Arc::clone(&copied),
            copy_ok: true,
            ..FakeClipboard::default()
        };
        assert!(backend.copy("kill"));
        assert_eq!(
            copied.lock().expect("fake clipboard mutex").as_slice(),
            ["kill"]
        );
    }

    #[test]
    fn a_copy_failure_is_reported_but_not_fatal() {
        let backend = FakeClipboard {
            copy_ok: false,
            ..FakeClipboard::default()
        };
        assert!(!backend.copy("hello"));
    }

    #[test]
    fn paste_prefers_the_os_clipboard() {
        let backend = FakeClipboard {
            paste: Some("from os".into()),
            ..FakeClipboard::default()
        };
        assert_eq!(
            paste_or_ring(&backend, Some("from ring".into())).as_deref(),
            Some("from os")
        );
    }

    #[test]
    fn paste_falls_back_to_the_ring_when_unavailable_or_empty() {
        let unavailable = FakeClipboard::default();
        assert_eq!(
            paste_or_ring(&unavailable, Some("from ring".into())).as_deref(),
            Some("from ring")
        );
        let empty = FakeClipboard {
            paste: Some(String::new()),
            ..FakeClipboard::default()
        };
        assert_eq!(
            paste_or_ring(&empty, Some("from ring".into())).as_deref(),
            Some("from ring")
        );
        assert_eq!(paste_or_ring(&unavailable, None), None);
    }
}
