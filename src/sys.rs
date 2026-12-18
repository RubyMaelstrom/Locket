//! Thin, safe wrappers over the few libc calls std doesn't expose.
//!
//! std already links glibc, so declaring these ourselves adds no dependency.
//! Struct layouts below are the glibc ones for 64-bit Linux.

#![allow(non_camel_case_types)]

use std::ffi::{CString, c_char, c_int, c_uint, c_ulong, c_void};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};

pub const POLLIN: i16 = 0x1;

const SOL_SOCKET: c_int = 1;
const SCM_RIGHTS: c_int = 1;
const MSG_DONTWAIT: c_int = 0x40;
const MSG_NOSIGNAL: c_int = 0x4000;
const MSG_CMSG_CLOEXEC: c_int = 0x4000_0000;
const PROT_READ: c_int = 1;
const PROT_WRITE: c_int = 2;
const MAP_SHARED: c_int = 1;
const MAP_PRIVATE: c_int = 2;
const MFD_CLOEXEC: c_uint = 1;
const MFD_ALLOW_SEALING: c_uint = 2;
const EFD_CLOEXEC: c_int = 0x80000;
const EFD_NONBLOCK: c_int = 0x800;
const O_NONBLOCK: c_int = 0x800;
const O_CLOEXEC: c_int = 0x80000;
const EAGAIN: i32 = 11;
const EINTR: i32 = 4;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct pollfd {
    pub fd: c_int,
    pub events: i16,
    pub revents: i16,
}

#[repr(C)]
struct iovec {
    iov_base: *mut c_void,
    iov_len: usize,
}

#[repr(C)]
struct msghdr {
    msg_name: *mut c_void,
    msg_namelen: u32,
    msg_iov: *mut iovec,
    msg_iovlen: usize,
    msg_control: *mut c_void,
    msg_controllen: usize,
    msg_flags: c_int,
}

#[repr(C)]
struct cmsghdr {
    cmsg_len: usize,
    cmsg_level: c_int,
    cmsg_type: c_int,
}

unsafe extern "C" {
    fn poll(fds: *mut pollfd, nfds: c_ulong, timeout: c_int) -> c_int;
    fn sendmsg(fd: c_int, msg: *const msghdr, flags: c_int) -> isize;
    fn recvmsg(fd: c_int, msg: *mut msghdr, flags: c_int) -> isize;
    fn memfd_create(name: *const c_char, flags: c_uint) -> c_int;
    fn mmap(
        addr: *mut c_void,
        len: usize,
        prot: c_int,
        flags: c_int,
        fd: c_int,
        off: i64,
    ) -> *mut c_void;
    fn munmap(addr: *mut c_void, len: usize) -> c_int;
    fn eventfd(initval: c_uint, flags: c_int) -> c_int;
    fn pipe2(fds: *mut c_int, flags: c_int) -> c_int;
    fn read(fd: c_int, buf: *mut c_void, count: usize) -> isize;
    fn write(fd: c_int, buf: *const c_void, count: usize) -> isize;

}

fn errno() -> i32 {
    io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

fn cvt(r: c_int) -> io::Result<c_int> {
    if r < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(r)
    }
}

/// Waits for readiness on `fds`; returns the number of ready descriptors.
/// A negative timeout waits forever. EINTR counts as "nothing ready".
pub fn poll_fds(fds: &mut [pollfd], timeout_ms: i32) -> io::Result<usize> {
    let r = unsafe { poll(fds.as_mut_ptr(), fds.len() as c_ulong, timeout_ms) };
    if r < 0 {
        if errno() == EINTR {
            return Ok(0);
        }
        return Err(io::Error::last_os_error());
    }
    Ok(r as usize)
}

/// Sends `data` plus file descriptors over a Unix socket.
pub fn send_with_fds(sock: RawFd, data: &[u8], fds: &[RawFd]) -> io::Result<usize> {
    let mut iov = iovec {
        iov_base: data.as_ptr() as *mut c_void,
        iov_len: data.len(),
    };
    let mut cbuf = [0u64; 32];
    let mut msg = msghdr {
        msg_name: std::ptr::null_mut(),
        msg_namelen: 0,
        msg_iov: &mut iov,
        msg_iovlen: 1,
        msg_control: std::ptr::null_mut(),
        msg_controllen: 0,
        msg_flags: 0,
    };
    if !fds.is_empty() {
        let payload = std::mem::size_of_val(fds);
        let hdr = std::mem::size_of::<cmsghdr>();
        let space = hdr + payload.div_ceil(8) * 8;
        assert!(
            space <= std::mem::size_of_val(&cbuf),
            "too many fds in one message"
        );
        let base = cbuf.as_mut_ptr() as *mut u8;
        unsafe {
            let c = base as *mut cmsghdr;
            (*c).cmsg_len = hdr + payload;
            (*c).cmsg_level = SOL_SOCKET;
            (*c).cmsg_type = SCM_RIGHTS;
            std::ptr::copy_nonoverlapping(fds.as_ptr() as *const u8, base.add(hdr), payload);
        }
        msg.msg_control = base as *mut c_void;
        msg.msg_controllen = space;
    }
    loop {
        let r = unsafe { sendmsg(sock, &msg, MSG_NOSIGNAL) };
        if r >= 0 {
            return Ok(r as usize);
        }
        if errno() != EINTR {
            return Err(io::Error::last_os_error());
        }
    }
}

/// Non-blocking receive. Returns `Ok(None)` when nothing is available,
/// `Ok(Some(0))` on EOF. Received descriptors are appended to `fds_out`.
pub fn recv_with_fds(
    sock: RawFd,
    buf: &mut [u8],
    fds_out: &mut Vec<OwnedFd>,
) -> io::Result<Option<usize>> {
    let mut iov = iovec {
        iov_base: buf.as_mut_ptr() as *mut c_void,
        iov_len: buf.len(),
    };
    let mut cbuf = [0u64; 32];
    let mut msg = msghdr {
        msg_name: std::ptr::null_mut(),
        msg_namelen: 0,
        msg_iov: &mut iov,
        msg_iovlen: 1,
        msg_control: cbuf.as_mut_ptr() as *mut c_void,
        msg_controllen: std::mem::size_of_val(&cbuf),
        msg_flags: 0,
    };
    let n = loop {
        let r = unsafe { recvmsg(sock, &mut msg, MSG_DONTWAIT | MSG_CMSG_CLOEXEC) };
        if r >= 0 {
            break r as usize;
        }
        match errno() {
            EINTR => continue,
            EAGAIN => return Ok(None),
            _ => return Err(io::Error::last_os_error()),
        }
    };
    // Walk the control messages, collecting every SCM_RIGHTS descriptor.
    let hdr = std::mem::size_of::<cmsghdr>();
    let total = msg.msg_controllen;
    let base = cbuf.as_ptr() as *const u8;
    let mut off = 0usize;
    while off + hdr <= total {
        let c = unsafe { &*(base.add(off) as *const cmsghdr) };
        if c.cmsg_len < hdr || off + c.cmsg_len > total {
            break;
        }
        if c.cmsg_level == SOL_SOCKET && c.cmsg_type == SCM_RIGHTS {
            let count = (c.cmsg_len - hdr) / 4;
            for i in 0..count {
                let mut fd: i32 = 0;
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        base.add(off + hdr + i * 4),
                        &mut fd as *mut i32 as *mut u8,
                        4,
                    )
                };
                fds_out.push(unsafe { OwnedFd::from_raw_fd(fd) });
            }
        }
        off += c.cmsg_len.div_ceil(8) * 8;
    }
    Ok(Some(n))
}

/// An anonymous shared-memory file, suitable for wl_shm pools.
pub fn memfd(name: &str) -> io::Result<OwnedFd> {
    let c = CString::new(name).unwrap_or_default();
    let fd = cvt(unsafe { memfd_create(c.as_ptr(), MFD_CLOEXEC | MFD_ALLOW_SEALING) })?;
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// A memory mapping that is unmapped on drop.
pub struct Mmap {
    ptr: *mut u8,
    len: usize,
}

unsafe impl Send for Mmap {}

impl Mmap {
    pub fn shared_rw(fd: &OwnedFd, len: usize) -> io::Result<Mmap> {
        Self::map(fd, len, PROT_READ | PROT_WRITE, MAP_SHARED)
    }

    pub fn private_ro(fd: &OwnedFd, len: usize) -> io::Result<Mmap> {
        Self::map(fd, len, PROT_READ, MAP_PRIVATE)
    }

    fn map(fd: &OwnedFd, len: usize, prot: c_int, flags: c_int) -> io::Result<Mmap> {
        if len == 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "empty mapping"));
        }
        let p = unsafe { mmap(std::ptr::null_mut(), len, prot, flags, fd.as_raw_fd(), 0) };
        if p as isize == -1 {
            return Err(io::Error::last_os_error());
        }
        Ok(Mmap {
            ptr: p as *mut u8,
            len,
        })
    }

    pub fn as_slice(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }

    /// Views the mapping as native-endian 32-bit pixels.
    pub fn as_u32_mut(&mut self) -> &mut [u32] {
        unsafe { std::slice::from_raw_parts_mut(self.ptr as *mut u32, self.len / 4) }
    }
}

impl Drop for Mmap {
    fn drop(&mut self) {
        unsafe { munmap(self.ptr as *mut c_void, self.len) };
    }
}

/// An eventfd used to wake the main loop from worker threads.
pub struct EventFd(OwnedFd);

impl EventFd {
    pub fn new() -> io::Result<EventFd> {
        let fd = cvt(unsafe { eventfd(0, EFD_CLOEXEC | EFD_NONBLOCK) })?;
        Ok(EventFd(unsafe { OwnedFd::from_raw_fd(fd) }))
    }

    pub fn raw(&self) -> RawFd {
        self.0.as_raw_fd()
    }

    pub fn signal(&self) {
        let one: u64 = 1;
        unsafe { write(self.0.as_raw_fd(), &one as *const u64 as *const c_void, 8) };
    }

    pub fn drain(&self) {
        let mut v: u64 = 0;
        unsafe { read(self.0.as_raw_fd(), &mut v as *mut u64 as *mut c_void, 8) };
    }
}

/// Creates a pipe; returns (read end, write end), both close-on-exec.
pub fn pipe(nonblocking_read: bool) -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0 as c_int; 2];
    cvt(unsafe { pipe2(fds.as_mut_ptr(), O_CLOEXEC) })?;
    let (r, w) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    if nonblocking_read {
        set_nonblocking(&r)?;
    }
    Ok((r, w))
}

fn set_nonblocking(fd: &OwnedFd) -> io::Result<()> {
    unsafe extern "C" {
        fn fcntl(fd: c_int, cmd: c_int, ...) -> c_int;
    }
    const F_GETFL: c_int = 3;
    const F_SETFL: c_int = 4;
    let flags = cvt(unsafe { fcntl(fd.as_raw_fd(), F_GETFL) })?;
    cvt(unsafe { fcntl(fd.as_raw_fd(), F_SETFL, flags | O_NONBLOCK) })?;
    Ok(())
}
