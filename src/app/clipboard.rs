//! System clipboard access, bounded by a deadline.
//!
//! One `arboard` handle is kept for the life of the TUI. Dropping it after
//! every copy would run arboard's X11 teardown, which writes a warning to
//! stderr (corrupting the alternate screen) and releases the selection
//! before a clipboard manager can take it over.
//!
//! Opening, reading and writing can all block on a stalled X11 or Wayland
//! server, so each call runs on its own thread and the UI thread waits at
//! most `CLIPBOARD_TIMEOUT`.

use std::sync::mpsc;
use std::time::Duration;

/// Longest time the UI thread waits for one clipboard call.
const CLIPBOARD_TIMEOUT: Duration = Duration::from_secs(2);

/// An open clipboard.
pub enum ClipboardHandle {
    System(arboard::Clipboard),
    /// In-memory clipboard, so tests neither need nor touch the real one.
    #[cfg(test)]
    Fake(FakeClipboard),
}

#[cfg(test)]
#[derive(Debug, Default, Clone)]
pub struct FakeClipboard {
    pub content: String,
    /// When set, every call fails.
    pub fail: bool,
}

impl std::fmt::Debug for ClipboardHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClipboardHandle").finish_non_exhaustive()
    }
}

impl ClipboardHandle {
    fn open() -> Result<Self, String> {
        arboard::Clipboard::new()
            .map(Self::System)
            .map_err(|e| e.to_string())
    }

    fn set_text(&mut self, text: String) -> Result<(), String> {
        match self {
            Self::System(cb) => cb.set_text(text).map_err(|e| e.to_string()),
            #[cfg(test)]
            Self::Fake(f) if f.fail => Err("clipboard unavailable".into()),
            #[cfg(test)]
            Self::Fake(f) => {
                f.content = text;
                Ok(())
            }
        }
    }

    fn get_text(&mut self) -> Result<String, String> {
        match self {
            Self::System(cb) => cb.get_text().map_err(|e| e.to_string()),
            #[cfg(test)]
            Self::Fake(f) if f.fail => Err("clipboard unavailable".into()),
            #[cfg(test)]
            Self::Fake(f) => Ok(f.content.clone()),
        }
    }
}

/// Write `text`, opening the clipboard if `slot` is empty.
pub(crate) fn write(slot: &mut Option<ClipboardHandle>, text: String) -> Result<(), String> {
    with_deadline(slot, "write", move |cb| cb.set_text(text))
}

/// Read the clipboard as text, opening it if `slot` is empty.
pub(crate) fn read(slot: &mut Option<ClipboardHandle>) -> Result<String, String> {
    with_deadline(slot, "read", ClipboardHandle::get_text)
}

/// Run `op` on a worker thread. On timeout the thread is left to finish on
/// its own and `slot` stays empty, so the next call opens a new handle.
fn with_deadline<T: Send + 'static>(
    slot: &mut Option<ClipboardHandle>,
    what: &str,
    op: impl FnOnce(&mut ClipboardHandle) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let existing = slot.take();
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("clipboard".into())
        .spawn(move || {
            let opened = match existing {
                Some(handle) => Ok(handle),
                None => ClipboardHandle::open(),
            };
            let reply = match opened {
                Ok(mut handle) => (op(&mut handle), Some(handle)),
                Err(err) => (Err(err), None),
            };
            let _ = tx.send(reply);
        })
        .map_err(|e| format!("cannot start clipboard thread: {e}"))?;

    match rx.recv_timeout(CLIPBOARD_TIMEOUT) {
        Ok((result, handle)) => {
            *slot = handle;
            result
        }
        Err(_) => Err(format!(
            "{what} timed out after {}s",
            CLIPBOARD_TIMEOUT.as_secs()
        )),
    }
}
