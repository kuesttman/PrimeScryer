//! Bounded line reader: `\n`, `\r\n` and lone `\r` terminators, no unbounded
//! allocation.

use std::io::{self, BufRead, ErrorKind};

/// Consecutive `Interrupted` results tolerated before giving up, so a reader
/// that only ever returns `Interrupted` cannot spin the parser forever.
const MAX_CONSECUTIVE_INTERRUPTS: u32 = 64;

/// Outcome of one [`LineReader::read_line`] call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LineRead {
    /// End of input; nothing was read.
    Eof,
    /// A complete line is in the buffer (terminator removed).
    Line,
    /// The line exceeded the limit. The buffer holds only its first `max` bytes
    /// and the rest was skipped without being stored.
    Overlong,
}

pub(crate) struct LineReader<R> {
    inner: R,
    /// The previous line ended with `\r`; a `\n` right after it belongs to that
    /// terminator. Kept across calls so a `\r\n` split between two buffer
    /// fills is still one terminator.
    skip_lf: bool,
    bytes_read: u64,
}

impl<R: BufRead> LineReader<R> {
    pub(crate) fn new(inner: R) -> Self {
        Self {
            inner,
            skip_lf: false,
            bytes_read: 0,
        }
    }

    pub(crate) fn bytes_read(&self) -> u64 {
        self.bytes_read
    }

    /// Reads the next line into `buf` (cleared first), keeping at most `max`
    /// bytes of it. Memory use is bounded by `max`, not by the line length.
    pub(crate) fn read_line(&mut self, buf: &mut Vec<u8>, max: usize) -> io::Result<LineRead> {
        buf.clear();
        let mut overlong = false;
        let mut got_any = false;
        let mut interrupts = 0u32;
        loop {
            let available = match self.inner.fill_buf() {
                Ok(available) => available,
                Err(error) if error.kind() == ErrorKind::Interrupted => {
                    interrupts += 1;
                    if interrupts > MAX_CONSECUTIVE_INTERRUPTS {
                        return Err(error);
                    }
                    continue;
                }
                Err(error) => return Err(error),
            };
            if available.is_empty() {
                return Ok(if !got_any {
                    LineRead::Eof
                } else if overlong {
                    LineRead::Overlong
                } else {
                    LineRead::Line
                });
            }
            if self.skip_lf {
                self.skip_lf = false;
                if available.first() == Some(&b'\n') {
                    self.inner.consume(1);
                    self.bytes_read = self.bytes_read.saturating_add(1);
                    continue;
                }
            }
            let terminator = available.iter().position(|&b| b == b'\n' || b == b'\r');
            let content_len = terminator.unwrap_or(available.len());
            append_bounded(
                buf,
                available.get(..content_len).unwrap_or(&[]),
                max,
                &mut overlong,
            );
            let terminator_byte = terminator.and_then(|index| available.get(index).copied());
            let consumed = match terminator {
                Some(index) => index.saturating_add(1),
                None => available.len(),
            };
            got_any = true;
            self.inner.consume(consumed);
            self.bytes_read = self.bytes_read.saturating_add(consumed as u64);
            if let Some(byte) = terminator_byte {
                self.skip_lf = byte == b'\r';
                return Ok(if overlong {
                    LineRead::Overlong
                } else {
                    LineRead::Line
                });
            }
        }
    }
}

/// Appends as much of `chunk` as still fits under `max`, flagging the rest.
fn append_bounded(buf: &mut Vec<u8>, chunk: &[u8], max: usize, overlong: &mut bool) {
    let room = max.saturating_sub(buf.len());
    let take = chunk.len().min(room);
    if let Some(part) = chunk.get(..take) {
        buf.extend_from_slice(part);
    }
    if take < chunk.len() {
        *overlong = true;
    }
}
