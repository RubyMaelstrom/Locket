//! The Wayland wire format: 32-bit words, `[object id][size << 16 | opcode]`
//! headers, strings and arrays padded to 4 bytes, and file descriptors passed
//! out-of-band as SCM_RIGHTS ancillary data.

use crate::sys;
use std::collections::VecDeque;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;

/// An outgoing request under construction.
pub struct Message {
    data: Vec<u8>,
    fds: Vec<OwnedFd>,
}

impl Message {
    pub fn new(object: u32, opcode: u16) -> Message {
        let mut data = Vec::with_capacity(64);
        data.extend_from_slice(&object.to_ne_bytes());
        data.extend_from_slice(&(opcode as u32).to_ne_bytes());
        Message {
            data,
            fds: Vec::new(),
        }
    }

    pub fn uint(mut self, v: u32) -> Self {
        self.data.extend_from_slice(&v.to_ne_bytes());
        self
    }

    pub fn int(mut self, v: i32) -> Self {
        self.data.extend_from_slice(&v.to_ne_bytes());
        self
    }

    /// An object reference; 0 encodes null.
    pub fn object(self, id: u32) -> Self {
        self.uint(id)
    }

    pub fn new_id(self, id: u32) -> Self {
        self.uint(id)
    }

    pub fn string(mut self, s: &str) -> Self {
        // Interior NULs would truncate the string on the server side.
        let bytes: Vec<u8> = s.bytes().filter(|&b| b != 0).collect();
        self.data
            .extend_from_slice(&((bytes.len() + 1) as u32).to_ne_bytes());
        self.data.extend_from_slice(&bytes);
        self.data.push(0);
        self.pad();
        self
    }

    pub fn opt_string(self, s: Option<&str>) -> Self {
        match s {
            Some(s) => self.string(s),
            None => self.uint(0),
        }
    }

    pub fn fd(mut self, fd: OwnedFd) -> Self {
        self.fds.push(fd);
        self
    }

    fn pad(&mut self) {
        while !self.data.len().is_multiple_of(4) {
            self.data.push(0);
        }
    }
}

/// A received event: object id, opcode and raw argument bytes.
pub struct RawEvent {
    pub object: u32,
    pub opcode: u16,
    pub args: Vec<u8>,
}

pub struct Connection {
    sock: UnixStream,
    out: Vec<u8>,
    out_fds: Vec<OwnedFd>,
    inbuf: Vec<u8>,
    in_fds: VecDeque<OwnedFd>,
}

impl Connection {
    #[cfg(test)]
    pub(super) fn from_stream(sock: UnixStream) -> Connection {
        Connection {
            sock,
            out: Vec::new(),
            out_fds: Vec::new(),
            inbuf: Vec::new(),
            in_fds: VecDeque::new(),
        }
    }

    /// Connects using WAYLAND_SOCKET, or WAYLAND_DISPLAY relative to
    /// XDG_RUNTIME_DIR (an absolute WAYLAND_DISPLAY is used as-is).
    pub fn connect() -> io::Result<Connection> {
        let sock = if let Some(fd) = std::env::var("WAYLAND_SOCKET")
            .ok()
            .and_then(|s| s.parse::<RawFd>().ok())
        {
            unsafe { UnixStream::from_raw_fd(fd) }
        } else {
            let display = std::env::var("WAYLAND_DISPLAY").unwrap_or_else(|_| "wayland-0".into());
            let path = if display.starts_with('/') {
                std::path::PathBuf::from(display)
            } else {
                let dir = std::env::var("XDG_RUNTIME_DIR").map_err(|_| {
                    io::Error::new(io::ErrorKind::NotFound, "XDG_RUNTIME_DIR is not set")
                })?;
                std::path::Path::new(&dir).join(display)
            };
            UnixStream::connect(&path).map_err(|e| {
                io::Error::new(
                    e.kind(),
                    format!("cannot connect to {}: {e}", path.display()),
                )
            })?
        };
        Ok(Connection {
            sock,
            out: Vec::with_capacity(4096),
            out_fds: Vec::new(),
            inbuf: Vec::new(),
            in_fds: VecDeque::new(),
        })
    }

    pub fn raw_fd(&self) -> RawFd {
        self.sock.as_raw_fd()
    }

    pub fn send(&mut self, mut msg: Message) {
        let size = msg.data.len() as u32;
        let opcode = u32::from_ne_bytes(msg.data[4..8].try_into().unwrap());
        msg.data[4..8].copy_from_slice(&((size << 16) | opcode).to_ne_bytes());
        self.out.extend_from_slice(&msg.data);
        self.out_fds.append(&mut msg.fds);
        // Keep each sendmsg's fd count well under the kernel/libwayland limits.
        if self.out_fds.len() >= 16 || self.out.len() >= 32 * 1024 {
            let _ = self.flush();
        }
    }

    pub fn flush(&mut self) -> io::Result<()> {
        let mut first = true;
        while !self.out.is_empty() || (first && !self.out_fds.is_empty()) {
            first = false;
            let fds: Vec<RawFd> = self.out_fds.iter().map(|f| f.as_raw_fd()).collect();
            let n = sys::send_with_fds(self.sock.as_raw_fd(), &self.out, &fds)?;
            // Descriptors go out with the first chunk; we can close ours now.
            self.out_fds.clear();
            self.out.drain(..n);
        }
        Ok(())
    }

    /// Reads whatever is available without blocking. Returns false on EOF.
    pub fn read(&mut self) -> io::Result<bool> {
        let mut buf = vec![0u8; 16 * 1024];
        loop {
            let mut fds = Vec::new();
            match sys::recv_with_fds(self.sock.as_raw_fd(), &mut buf, &mut fds)? {
                None => return Ok(true),
                Some(0) => return Ok(false),
                Some(n) => {
                    self.inbuf.extend_from_slice(&buf[..n]);
                    self.in_fds.extend(fds);
                }
            }
        }
    }

    /// Pops the next complete event from the input buffer.
    pub fn next_event(&mut self) -> Option<RawEvent> {
        if self.inbuf.len() < 8 {
            return None;
        }
        let object = u32::from_ne_bytes(self.inbuf[0..4].try_into().unwrap());
        let word = u32::from_ne_bytes(self.inbuf[4..8].try_into().unwrap());
        let size = (word >> 16) as usize;
        if size < 8 || self.inbuf.len() < size {
            return None;
        }
        let args = self.inbuf[8..size].to_vec();
        self.inbuf.drain(..size);
        Some(RawEvent {
            object,
            opcode: (word & 0xffff) as u16,
            args,
        })
    }

    /// Takes the next received file descriptor (in arrival order).
    pub fn take_fd(&mut self) -> Option<OwnedFd> {
        self.in_fds.pop_front()
    }
}

/// Sequential decoder for event arguments. Out-of-range reads yield zeroes
/// rather than panicking; a malformed event is the compositor's bug.
pub struct Args<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Args<'a> {
    pub fn new(data: &'a [u8]) -> Args<'a> {
        Args { data, pos: 0 }
    }

    pub fn uint(&mut self) -> u32 {
        let v = self
            .data
            .get(self.pos..self.pos + 4)
            .map(|b| u32::from_ne_bytes(b.try_into().unwrap()))
            .unwrap_or(0);
        self.pos += 4;
        v
    }

    pub fn int(&mut self) -> i32 {
        self.uint() as i32
    }

    pub fn fixed(&mut self) -> f64 {
        self.int() as f64 / 256.0
    }

    pub fn string(&mut self) -> String {
        let len = self.uint() as usize;
        if len == 0 {
            return String::new();
        }
        let end = (self.pos + len).min(self.data.len());
        let raw = &self.data[self.pos.min(end)..end];
        let raw = raw.strip_suffix(&[0]).unwrap_or(raw);
        let s = String::from_utf8_lossy(raw).into_owned();
        self.pos += len.div_ceil(4) * 4;
        s
    }

    pub fn array(&mut self) -> &'a [u8] {
        let len = self.uint() as usize;
        let end = (self.pos + len).min(self.data.len());
        let raw = &self.data[self.pos.min(end)..end];
        self.pos += len.div_ceil(4) * 4;
        raw
    }
}
