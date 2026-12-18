//! Bounded line reader: `\n`, `\r\n` and lone `\r` terminators, no unbounded
//! allocation.

use std::io::{self, BufRead, ErrorKind};

/// Consecutive `Interrupted` results tolerated before giving up, so a reader
/// that only ever returns `Interrupted` cannot spin the parser forever. A
/// successful read starts the count again.
const MAX_CONSECUTIVE_INTERRUPTS: u32 = 64;

const BOM: [u8; 3] = [0xEF, 0xBB, 0xBF];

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

/// Why a read stopped.
#[derive(Debug)]
pub(crate) enum ReadFailure {
    /// The reader failed.
    Io(io::Error),
    /// More than the allowed number of bytes was consumed.
    TotalLimit,
}

/// Where the reader is in the start of a line, which it trims before applying
/// the line limit: leading ASCII blanks and a UTF-8 BOM (also in the middle of
/// a file, when playlists were concatenated) do not count against the limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lead {
    Start,
    Bom1,
    Bom2,
    Content,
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
    /// Fails with [`ReadFailure::TotalLimit`] once more than `max_total` bytes
    /// were consumed from the reader.
    pub(crate) fn read_line(
        &mut self,
        buf: &mut Vec<u8>,
        max: usize,
        max_total: u64,
    ) -> Result<LineRead, ReadFailure> {
        buf.clear();
        let mut overlong = false;
        let mut got_any = false;
        let mut interrupts = 0u32;
        let mut lead = Lead::Start;
        loop {
            let available = match self.inner.fill_buf() {
                Ok(available) => {
                    interrupts = 0;
                    available
                }
                Err(error) if error.kind() == ErrorKind::Interrupted => {
                    interrupts += 1;
                    if interrupts > MAX_CONSECUTIVE_INTERRUPTS {
                        return Err(ReadFailure::Io(error));
                    }
                    continue;
                }
                Err(error) => return Err(ReadFailure::Io(error)),
            };
            if available.is_empty() {
                return Ok(finish(buf, max, overlong, got_any));
            }
            if self.skip_lf {
                self.skip_lf = false;
                if available.first() == Some(&b'\n') {
                    self.inner.consume(1);
                    self.bytes_read = self.bytes_read.saturating_add(1);
                    if self.bytes_read > max_total {
                        return Err(ReadFailure::TotalLimit);
                    }
                    continue;
                }
            }
            let terminator = available.iter().position(|&b| b == b'\n' || b == b'\r');
            let content_len = terminator.unwrap_or(available.len());
            append_line_bytes(
                buf,
                available.get(..content_len).unwrap_or(&[]),
                max,
                &mut overlong,
                &mut lead,
            );
            let terminator_byte = terminator.and_then(|index| available.get(index).copied());
            let consumed = match terminator {
                Some(index) => index.saturating_add(1),
                None => available.len(),
            };
            got_any = true;
            self.inner.consume(consumed);
            self.bytes_read = self.bytes_read.saturating_add(consumed as u64);
            if self.bytes_read > max_total {
                return Err(ReadFailure::TotalLimit);
            }
            if let Some(byte) = terminator_byte {
                self.skip_lf = byte == b'\r';
                return Ok(finish(buf, max, overlong, true));
            }
        }
    }
}

/// Final classification of the line; a trailing unterminated line counts when
/// `got_any`.
fn finish(buf: &mut Vec<u8>, max: usize, mut overlong: bool, got_any: bool) -> LineRead {
    if !got_any {
        return LineRead::Eof;
    }
    // A broken BOM prefix is kept outside the limit (at most two bytes).
    if buf.len() > max {
        buf.truncate(max);
        overlong = true;
    }
    if overlong {
        LineRead::Overlong
    } else {
        LineRead::Line
    }
}

/// Appends a chunk of one line, trimming the leading blanks and BOM first.
fn append_line_bytes(
    buf: &mut Vec<u8>,
    chunk: &[u8],
    max: usize,
    overlong: &mut bool,
    lead: &mut Lead,
) {
    let [bom_first, bom_second, bom_third] = BOM;
    let mut rest = chunk;
    while *lead != Lead::Content {
        let Some((&byte, tail)) = rest.split_first() else {
            return;
        };
        rest = tail;
        match (*lead, byte) {
            (Lead::Start, b' ' | b'\t') => {}
            (Lead::Start, first) if first == bom_first => {
                buf.push(byte);
                *lead = Lead::Bom1;
            }
            (Lead::Bom1, second) if second == bom_second => {
                buf.push(byte);
                *lead = Lead::Bom2;
            }
            (Lead::Bom2, third) if third == bom_third => {
                // A complete BOM: drop it and keep trimming.
                buf.clear();
                *lead = Lead::Start;
            }
            _ => {
                append_bounded(buf, std::slice::from_ref(&byte), max, overlong);
                *lead = Lead::Content;
            }
        }
    }
    append_bounded(buf, rest, max, overlong);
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
