#![allow(unreachable_code)] // the bridge macro emits a tail unreachable for unit returns

//! Scheme output capture.
//!
//! scheme-rs's `display`, `write` and `newline` default to the dynamic
//! `current-output-port`, which is the process stdout. In a TUI that is a
//! direct write underneath ratatui's frame: the text lands wherever the cursor
//! happened to be and the next diff leaves ghost lines, duplicated messages
//! and stray scrollbar cells behind.
//!
//! scheme-rs keeps `ContBarrier::push_dyn_stack` (`pub(crate)`) private, so an
//! embedder cannot install a string port as the current output port for the
//! duration of an eval. The least invasive fix is a Scheme-level proxy in the
//! prelude: the default arities of `display`, `write` and `newline` call the
//! host bridges below, while an explicit port still reaches the original
//! procedure. Output captured during an eval becomes `ReplResult.output`;
//! output outside one becomes a transcript note. `(standard-output-port)` and
//! `(put-string (current-output-port) ...)` can still bypass the proxy, which
//! is the documented limitation of this scheme-rs revision.

use scheme_rs::exceptions::Exception;
use scheme_rs::registry::bridge;
use scheme_rs::value::Value;

use crate::host::require_host;

/// Keep a runaway `(display huge-value)` from turning the transcript into a
/// multi-megabyte block.
pub const MAX_CAPTURED_OUTPUT: usize = 64 * 1024;

#[derive(Debug, Default)]
pub struct OutputCapture {
    active: bool,
    buffer: String,
}

impl OutputCapture {
    pub fn begin(&mut self) {
        self.active = true;
        self.buffer.clear();
    }

    pub fn finish(&mut self) -> String {
        self.active = false;
        std::mem::take(&mut self.buffer)
    }

    /// Returns whether the text was captured. `false` means no eval is active
    /// and the caller should surface it another way.
    pub fn push(&mut self, text: &str) -> bool {
        if !self.active {
            return false;
        }
        let remaining = MAX_CAPTURED_OUTPUT.saturating_sub(self.buffer.len());
        if remaining == 0 {
            return true;
        }
        if text.len() <= remaining {
            self.buffer.push_str(text);
        } else {
            let end = text
                .char_indices()
                .take_while(|(offset, _)| *offset < remaining)
                .last()
                .map(|(offset, chr)| offset + chr.len_utf8())
                .unwrap_or(0);
            self.buffer.push_str(&text[..end]);
        }
        true
    }
}

#[bridge(name = "host/display-output", lib = "(intron host)")]
pub fn host_display_output(object: Value) -> Result<(), Exception> {
    require_host()?.append_output(&format!("{object}"));
    Ok(())
}

#[bridge(name = "host/write-output", lib = "(intron host)")]
pub fn host_write_output(object: Value) -> Result<(), Exception> {
    require_host()?.append_output(&format!("{object:?}"));
    Ok(())
}

#[bridge(name = "host/newline-output", lib = "(intron host)")]
pub fn host_newline_output() -> Result<(), Exception> {
    require_host()?.append_output("\n");
    Ok(())
}

#[bridge(name = "host/write-char-output", lib = "(intron host)")]
pub fn host_write_char_output(chr: char) -> Result<(), Exception> {
    require_host()?.append_output(&chr.to_string());
    Ok(())
}
