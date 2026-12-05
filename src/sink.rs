//! Optional capture of a running program's standard streams.
//!
//! The MCP server runs programs in-process, and its own stdout carries
//! protocol messages, so it captures `io.print` / `io.eprint` into buffers
//! for the calling thread (and gives the program an empty stdin). Without an
//! active capture, the interpreter writes to the real streams as before.

use std::cell::RefCell;

/// Captured output beyond this many bytes per stream is dropped.
const LIMIT: usize = 1 << 20;

#[derive(Default, Debug)]
pub struct Captured {
    pub stdout: String,
    pub stderr: String,
    pub truncated: bool,
}

thread_local! {
    static CAPTURE: RefCell<Option<Captured>> = const { RefCell::new(None) };
}

/// Start capturing on this thread (discarding any earlier capture).
pub fn begin() {
    CAPTURE.with(|c| *c.borrow_mut() = Some(Captured::default()));
}

/// Stop capturing on this thread and return what was captured.
pub fn end() -> Captured {
    CAPTURE.with(|c| c.borrow_mut().take().unwrap_or_default())
}

pub fn capturing() -> bool {
    CAPTURE.with(|c| c.borrow().is_some())
}

fn push(line: &str, err: bool) -> bool {
    CAPTURE.with(|c| match c.borrow_mut().as_mut() {
        Some(cap) => {
            let buf = if err { &mut cap.stderr } else { &mut cap.stdout };
            if buf.len() + line.len() + 1 > LIMIT {
                cap.truncated = true;
            } else {
                buf.push_str(line);
                buf.push('\n');
            }
            true
        }
        None => false,
    })
}

/// Append a line to the captured stdout. Returns false when not capturing.
pub fn out_line(line: &str) -> bool {
    push(line, false)
}

/// Append a line to the captured stderr. Returns false when not capturing.
pub fn err_line(line: &str) -> bool {
    push(line, true)
}
