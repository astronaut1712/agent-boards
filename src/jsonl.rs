//! Incremental reader for append-only JSONL session logs.
//!
//! Agents append to their logs; we remember how far we got and only parse new
//! lines on each refresh, so a multi-megabyte transcript is read once.

use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde_json::Value;

/// On first read, only the tail of very large files is parsed.
const MAX_INITIAL_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Debug)]
pub struct Follower {
    path: PathBuf,
    offset: u64,
    partial: Vec<u8>,
    file_id: Option<u64>,
}

pub struct Batch {
    /// The file was truncated or replaced; previously derived state is stale.
    pub reset: bool,
    pub values: Vec<Value>,
}

impl Follower {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            offset: 0,
            partial: Vec::new(),
            file_id: None,
        }
    }

    /// Reads and parses complete lines appended since the previous call.
    pub fn poll(&mut self) -> io::Result<Batch> {
        let meta = fs::metadata(&self.path)?;
        let len = meta.len();
        let id = file_id(&meta);
        let mut reset = false;
        if (self.file_id.is_some() && self.file_id != id) || len < self.offset {
            reset = true;
            self.offset = 0;
            self.partial.clear();
        }
        self.file_id = id;
        if len == self.offset {
            return Ok(Batch {
                reset,
                values: Vec::new(),
            });
        }

        let mut start = self.offset;
        let mut skip_partial_first_line = false;
        if start == 0 && len > MAX_INITIAL_BYTES {
            start = len - MAX_INITIAL_BYTES;
            skip_partial_first_line = true;
        }
        let mut file = File::open(&self.path)?;
        file.seek(SeekFrom::Start(start))?;
        let mut buf = Vec::with_capacity((len - start) as usize);
        file.take(len - start).read_to_end(&mut buf)?;
        self.offset = start + buf.len() as u64;

        let mut data = std::mem::take(&mut self.partial);
        if data.is_empty() {
            data = buf;
        } else {
            data.extend_from_slice(&buf);
        }

        let mut values = Vec::new();
        let mut line_start = 0;
        if skip_partial_first_line {
            match data.iter().position(|&b| b == b'\n') {
                Some(pos) => line_start = pos + 1,
                None => {
                    self.partial = data;
                    return Ok(Batch { reset, values });
                }
            }
        }
        while let Some(rel) = data[line_start..].iter().position(|&b| b == b'\n') {
            let line = &data[line_start..line_start + rel];
            if !line.iter().all(u8::is_ascii_whitespace)
                && let Ok(v) = serde_json::from_slice::<Value>(line)
            {
                values.push(v);
            }
            line_start += rel + 1;
        }
        self.partial = data[line_start..].to_vec();
        Ok(Batch { reset, values })
    }
}

/// Reads only the first line of a file (session metadata headers).
pub fn first_line(path: &Path) -> Option<Value> {
    let mut file = File::open(path).ok()?;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 16 * 1024];
    loop {
        let n = file.read(&mut chunk).ok()?;
        if n == 0 {
            break;
        }
        if let Some(pos) = chunk[..n].iter().position(|&b| b == b'\n') {
            buf.extend_from_slice(&chunk[..pos]);
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        // Session headers can embed full system prompts; give up past 4 MiB.
        if buf.len() > 4 * 1024 * 1024 {
            return None;
        }
    }
    serde_json::from_slice(&buf).ok()
}

#[cfg(unix)]
fn file_id(meta: &fs::Metadata) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    Some(meta.ino())
}

#[cfg(not(unix))]
fn file_id(_meta: &fs::Metadata) -> Option<u64> {
    None
}
