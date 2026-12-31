//! Length-bounded, independently authenticated compressed frames. A separate
//! first frame proves ownership even if an upload crashed before completion.
use flate2::{Compression, read::ZlibDecoder, write::ZlibEncoder};
use std::io::{self, Read, Write};

use super::stored_files::{FileIdentity, FileKey};

const BLOCK: usize = 64 * 1024;
const HEADER: &[u8] = b"PrimeScryer M3U v1";

fn corrupt() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

pub(super) struct Blocks<'a, T> {
    io: T,
    key: &'a dyn FileKey,
    file: &'a FileIdentity,
    index: u64,
    remaining: io::Cursor<Vec<u8>>,
    done: bool,
}

impl<'a, T> Blocks<'a, T> {
    pub(super) fn new(io: T, key: &'a dyn FileKey, file: &'a FileIdentity) -> Self {
        Self {
            io,
            key,
            file,
            index: 0,
            remaining: io::Cursor::default(),
            done: false,
        }
    }

    fn aad(&self) -> String {
        format!(
            "ps-m3u-v1/{}/{}/{}",
            self.file.account_id, self.file.id, self.index
        )
    }
}

impl<T: Write> Blocks<'_, T> {
    fn emit(&mut self, data: &[u8]) -> io::Result<()> {
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(data)?;
        let sealed = self
            .key
            .seal(self.aad().as_bytes(), &encoder.finish()?)
            .ok_or_else(corrupt)?;
        self.io.write_all(&(sealed.len() as u32).to_be_bytes())?;
        self.io.write_all(&sealed)?;
        self.index += 1;
        Ok(())
    }

    pub(super) fn start(&mut self) -> io::Result<()> {
        self.emit(HEADER)
    }

    pub(super) fn finish(&mut self) -> io::Result<()> {
        self.emit(&[])
    }
}

impl<T: Write> Write for Blocks<'_, T> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let n = bytes.len().min(BLOCK);
        if n > 0 {
            self.emit(&bytes[..n])?;
        }
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.io.flush()
    }
}

impl<T: Read> Blocks<'_, T> {
    fn frame(&mut self) -> io::Result<Vec<u8>> {
        let mut size = [0; 4];
        self.io.read_exact(&mut size)?;
        let size = u32::from_be_bytes(size) as usize;
        if size == 0 || size > BLOCK * 2 {
            return Err(corrupt());
        }
        let mut sealed = vec![0; size];
        self.io.read_exact(&mut sealed)?;
        let compressed = self
            .key
            .open(self.aad().as_bytes(), &sealed)
            .ok_or_else(corrupt)?;
        let mut data = Vec::new();
        ZlibDecoder::new(compressed.as_slice())
            .take(BLOCK as u64 + 1)
            .read_to_end(&mut data)?;
        if data.len() > BLOCK {
            return Err(corrupt());
        }
        self.index += 1;
        Ok(data)
    }

    pub(super) fn verify_header(&mut self) -> io::Result<()> {
        if self.frame()? != HEADER {
            return Err(corrupt());
        }
        Ok(())
    }
}

impl<T: Read> Read for Blocks<'_, T> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.done || buffer.is_empty() {
            return Ok(0);
        }
        if self.remaining.position() as usize == self.remaining.get_ref().len() {
            let data = self.frame()?;
            if data.is_empty() {
                if self.io.read(&mut [0])? != 0 {
                    return Err(corrupt());
                }
                self.done = true;
                return Ok(0);
            }
            self.remaining = io::Cursor::new(data);
        }
        self.remaining.read(buffer)
    }
}

#[cfg(test)]
#[path = "file_blocks_tests.rs"]
mod tests;
