//! Startup-friendly tracing sink for the TUI.
//!
//! Before the terminal is taken over, log lines go to stderr so the slow parts
//! of boot (notably scheme-rs importing and JIT-compiling `(rnrs)`) are
//! visible. Once the TUI starts drawing, stderr would corrupt the frame, so
//! lines move into a bounded in-memory buffer instead. The buffer is not shown
//! yet; a future log viewer can read [`TuiLog::snapshot`].
//!
//! The same sink also mirrors every line to the state log file, so nothing is
//! lost while the buffer has no viewer.

use std::collections::VecDeque;
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::sync::{Arc, Mutex};

/// The default cap for the in-memory log buffer.
pub const DEFAULT_MAX_BYTES: usize = 256 * 1024;
/// The default number of lines kept in the in-memory log buffer.
pub const DEFAULT_MAX_LINES: usize = 2_000;

struct State {
    tui: bool,
    pending: String,
    lines: VecDeque<String>,
    bytes: usize,
}

/// A tracing writer that changes destination when the TUI takes the screen.
pub struct TuiLog {
    file: Option<Mutex<std::fs::File>>,
    state: Mutex<State>,
    max_bytes: usize,
    max_lines: usize,
}

impl TuiLog {
    /// Open the state log file and create the sink.
    ///
    /// A failure to open the file is not fatal: the terminal and the buffer
    /// still receive the lines.
    pub fn open() -> Arc<Self> {
        let path = intron_core::config::log_file();
        if let Some(parent) = path.parent() {
            let _ = intron_core::config::ensure_dir(parent);
        }
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .ok();
        Self::new(file, DEFAULT_MAX_BYTES, DEFAULT_MAX_LINES)
    }

    /// Build a sink around an optional mirror file, with explicit bounds.
    pub fn new(file: Option<std::fs::File>, max_bytes: usize, max_lines: usize) -> Arc<Self> {
        Arc::new(Self {
            file: file.map(Mutex::new),
            state: Mutex::new(State {
                tui: false,
                pending: String::new(),
                lines: VecDeque::new(),
                bytes: 0,
            }),
            max_bytes: max_bytes.max(64),
            max_lines: max_lines.max(1),
        })
    }

    /// Switch from startup stderr to the bounded TUI buffer.
    ///
    /// Call this immediately before `ratatui::init()`: after it returns, no
    /// write may reach stderr while the frame is on screen.
    pub fn begin_tui(&self) {
        let mut state = self.lock();
        state.tui = true;
        state.pending.clear();
    }

    /// Whether the sink is in TUI mode.
    pub fn is_tui(&self) -> bool {
        self.lock().tui
    }

    /// A copy of the buffered lines for a future log viewer.
    ///
    /// Nothing in the TUI reads this yet; it exists so the buffer has a
    /// stable accessor instead of exposing its internals.
    #[allow(dead_code)]
    pub fn snapshot(&self) -> Vec<String> {
        self.lock().lines.iter().cloned().collect()
    }

    /// The number of buffered bytes.
    #[allow(dead_code)]
    pub fn buffered_bytes(&self) -> usize {
        self.lock().bytes
    }

    /// Write raw bytes from a tracing formatter.
    pub fn write(&self, bytes: &[u8]) {
        if let Some(file) = &self.file
            && let Ok(mut file) = file.lock()
        {
            let _ = file.write_all(bytes);
        }

        let mut state = self.lock();
        if !state.tui {
            // The TUI has not taken the terminal; progress belongs on screen.
            let mut stderr = io::stderr().lock();
            let _ = stderr.write_all(bytes);
            let _ = stderr.flush();
            return;
        }

        state.pending.push_str(&String::from_utf8_lossy(bytes));
        let mut start = 0usize;
        while let Some(offset) = state.pending[start..].find('\n') {
            let end = start + offset;
            let line = state.pending[start..end].trim_end_matches('\r').to_string();
            push_line(&mut state, line, self.max_bytes, self.max_lines);
            start = end + 1;
        }
        if start > 0 {
            state.pending.drain(..start);
        }
        // A stray write with no newline must not grow without bound either.
        if state.pending.len() > self.max_bytes {
            let line = std::mem::take(&mut state.pending);
            push_line(&mut state, line, self.max_bytes, self.max_lines);
        }
    }

    /// Flush the mirror file and any partial line.
    pub fn flush(&self) {
        if let Some(file) = &self.file
            && let Ok(mut file) = file.lock()
        {
            let _ = file.flush();
        }
        let line = {
            let mut state = self.lock();
            if state.tui && !state.pending.is_empty() {
                Some(std::mem::take(&mut state.pending))
            } else {
                None
            }
        };
        if let Some(line) = line {
            let mut state = self.lock();
            push_line(&mut state, line, self.max_bytes, self.max_lines);
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

fn push_line(state: &mut State, mut line: String, max_bytes: usize, max_lines: usize) {
    if line.is_empty() {
        return;
    }
    if line.len() > max_bytes {
        line = truncate_to_bytes(line, max_bytes);
    }
    let cost = line.len().saturating_add(1);
    state.bytes = state.bytes.saturating_add(cost);
    state.lines.push_back(line);
    while state.bytes > max_bytes || state.lines.len() > max_lines {
        let Some(front) = state.lines.pop_front() else {
            break;
        };
        state.bytes = state.bytes.saturating_sub(front.len().saturating_add(1));
    }
}

/// Truncate at a UTF-8 boundary and mark that the line was cut.
fn truncate_to_bytes(mut line: String, max: usize) -> String {
    // Reserve one byte for the newline and three for the ellipsis.
    let budget = max.saturating_sub(4).min(line.len());
    let mut end = budget;
    while end > 0 && !line.is_char_boundary(end) {
        end -= 1;
    }
    line.truncate(end);
    line.push('…');
    line
}

/// A `std::io::Write` adapter for `tracing-subscriber`.
pub struct LogWriter {
    log: Arc<TuiLog>,
}

impl LogWriter {
    pub fn new(log: Arc<TuiLog>) -> Self {
        Self { log }
    }
}

impl Write for LogWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.log.write(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.log.flush();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tui_log(max_bytes: usize, max_lines: usize) -> Arc<TuiLog> {
        let log = TuiLog::new(None, max_bytes, max_lines);
        log.begin_tui();
        log
    }

    #[test]
    fn partial_writes_become_lines() {
        let log = tui_log(1024, 10);
        log.write(b"hel");
        log.write(b"lo\nwor");
        assert_eq!(log.snapshot(), vec!["hello"]);
        log.flush();
        assert_eq!(log.snapshot(), vec!["hello", "wor"]);
    }

    #[test]
    fn old_lines_are_evicted_to_keep_a_fixed_bound() {
        let log = tui_log(64, 4);
        for index in 0..20 {
            log.write(format!("line {index}\n").as_bytes());
        }
        let lines = log.snapshot();
        assert!(lines.len() <= 4, "{lines:?}");
        assert!(log.buffered_bytes() <= 64);
        assert_eq!(lines.last().map(String::as_str), Some("line 19"));
        assert!(!lines.iter().any(|line| line == "line 0"));
    }

    #[test]
    fn one_huge_line_is_truncated() {
        let log = tui_log(64, 10);
        log.write("é".repeat(100).as_bytes());
        log.write(b"\n");
        let lines = log.snapshot();
        assert_eq!(lines.len(), 1);
        assert!(lines[0].len() <= 64, "{:?}", lines[0]);
        assert!(lines[0].ends_with('…'), "{:?}", lines[0]);
    }

    #[test]
    fn startup_writes_to_stderr_until_the_tui_starts() {
        let log = TuiLog::new(None, 64, 4);
        assert!(!log.is_tui());
        log.write(b"before\n");
        assert!(log.snapshot().is_empty());
        log.begin_tui();
        log.write(b"after\n");
        assert_eq!(log.snapshot(), vec!["after"]);
    }

    #[test]
    fn file_mirror_is_written() {
        let dir = std::env::temp_dir().join(format!("intron-log-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("intron.log");
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .expect("log file");
        let log = TuiLog::new(Some(file), 1024, 10);
        log.begin_tui();
        log.write(b"mirrored\n");
        log.flush();
        let text = std::fs::read_to_string(&path).expect("read log");
        assert!(text.contains("mirrored"), "{text}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
