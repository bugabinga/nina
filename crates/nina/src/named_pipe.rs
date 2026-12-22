//! Windows named-pipe client for Nvim's default server addresses (`\\.\pipe\nvim.<pid>.0`).
//!
//! Synchronous I/O on one pipe handle is serialized by Windows: a reader blocked in
//! `ReadFile` would stall every `WriteFile` on the same handle, including the request whose
//! reply it waits for. Both halves therefore use overlapped I/O, each with its own event.

use std::io::{self, Read, Write};
use std::os::windows::ffi::OsStrExt as _;
use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use windows_sys::Win32::Foundation::{
    ERROR_BROKEN_PIPE, ERROR_IO_PENDING, ERROR_PIPE_BUSY, GENERIC_READ, GENERIC_WRITE, HANDLE,
    INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_OVERLAPPED, OPEN_EXISTING, ReadFile, WriteFile,
};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Pipes::WaitNamedPipeW;
use windows_sys::Win32::System::Threading::CreateEventW;

struct Pipe {
    handle: OwnedHandle,
    closed: AtomicBool,
}

impl Pipe {
    fn raw(&self) -> HANDLE {
        self.handle.as_raw_handle()
    }

    /// Cancels pending and future I/O so both halves return and release the handle.
    fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        // SAFETY: the handle is open for the lifetime of `self`; a null OVERLAPPED cancels
        // every pending operation on it, and no operation is pending is not an error.
        unsafe { CancelIoEx(self.raw(), std::ptr::null()) };
    }
}

/// One direction of a connected pipe. Implements [`Read`] or [`Write`] with blocking semantics.
pub(crate) struct PipeHalf {
    pipe: Arc<Pipe>,
    event: OwnedHandle,
}

impl PipeHalf {
    fn new(pipe: Arc<Pipe>) -> io::Result<Self> {
        // SAFETY: null attributes and name create an unnamed manual-reset event, as
        // overlapped I/O requires; the returned handle is checked before use.
        let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        if event.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `event` is a fresh, valid handle owned by nothing else.
        let event = unsafe { OwnedHandle::from_raw_handle(event) };
        Ok(Self { pipe, event })
    }

    /// Runs one overlapped operation and waits for its completion.
    fn transfer(&self, start: impl FnOnce(HANDLE, *mut OVERLAPPED) -> i32) -> io::Result<usize> {
        if self.pipe.closed.load(Ordering::SeqCst) {
            return Err(io::ErrorKind::NotConnected.into());
        }
        let mut overlapped = OVERLAPPED {
            hEvent: self.event.as_raw_handle(),
            ..OVERLAPPED::default()
        };
        let handle = self.pipe.raw();
        if start(handle, &raw mut overlapped) == 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() != Some(ERROR_IO_PENDING.cast_signed()) {
                return Err(err);
            }
        }
        // `close` may have run just before this operation started; cancel it ourselves.
        if self.pipe.closed.load(Ordering::SeqCst) {
            // SAFETY: `overlapped` identifies this half's operation on the open handle.
            unsafe { CancelIoEx(handle, &raw const overlapped) };
        }
        let mut transferred = 0;
        // SAFETY: waiting (bWait = TRUE) keeps `overlapped` and the caller's buffer alive
        // until the kernel has finished with them.
        if unsafe { GetOverlappedResult(handle, &raw const overlapped, &raw mut transferred, 1) }
            == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(transferred as usize)
    }
}

impl Read for PipeHalf {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let len = u32::try_from(buf.len()).unwrap_or(u32::MAX);
        let ptr = buf.as_mut_ptr();
        match self.transfer(|handle, overlapped| {
            // SAFETY: `ptr` is valid for `len` bytes until `transfer` has waited for completion.
            unsafe { ReadFile(handle, ptr, len, std::ptr::null_mut(), overlapped) }
        }) {
            // Like a socket after `shutdown`, a deliberate close reads as end of stream.
            Err(_) if self.pipe.closed.load(Ordering::SeqCst) => Ok(0),
            Err(err) if err.raw_os_error() == Some(ERROR_BROKEN_PIPE.cast_signed()) => Ok(0),
            result => result,
        }
    }
}

impl Write for PipeHalf {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let len = u32::try_from(buf.len()).unwrap_or(u32::MAX);
        let ptr = buf.as_ptr();
        self.transfer(|handle, overlapped| {
            // SAFETY: `ptr` is valid for `len` bytes until `transfer` has waited for completion.
            unsafe { WriteFile(handle, ptr, len, std::ptr::null_mut(), overlapped) }
        })
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Connected reader, writer and shutdown.
///
/// Shutdown cancels pending I/O and fails later I/O, so the reader thread ends. Nvim sees
/// the client leave once both halves are dropped and the handle closes: unlike a socket's
/// `shutdown`, a pipe has no half-close that would tell Nvim earlier.
pub(crate) type PipeConnection = (PipeHalf, PipeHalf, Box<dyn FnOnce() + Send>);

/// Opens a client end of the named pipe at `path`, waiting for a busy server until `deadline`.
pub(crate) fn connect(path: &str, deadline: Instant) -> io::Result<PipeConnection> {
    let wide: Vec<u16> = std::ffi::OsStr::new(path)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let handle = loop {
        // SAFETY: `wide` is NUL-terminated and outlives the call; the other arguments are
        // plain flags or null, and the result is checked before use.
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                std::ptr::null_mut(),
            )
        };
        if handle != INVALID_HANDLE_VALUE {
            break handle;
        }
        let err = io::Error::last_os_error();
        let remaining = deadline.saturating_duration_since(Instant::now());
        if err.raw_os_error() != Some(ERROR_PIPE_BUSY.cast_signed()) || remaining.is_zero() {
            return Err(err);
        }
        let wait_ms = u32::try_from(remaining.as_millis())
            .unwrap_or(u32::MAX)
            .max(1);
        // SAFETY: `wide` is NUL-terminated and outlives the call. Failure or timeout is
        // reported by the next CreateFileW attempt.
        unsafe { WaitNamedPipeW(wide.as_ptr(), wait_ms) };
    };
    // SAFETY: `handle` is a fresh, valid handle owned by nothing else.
    let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
    let pipe = Arc::new(Pipe {
        handle,
        closed: AtomicBool::new(false),
    });
    let reader = PipeHalf::new(Arc::clone(&pipe))?;
    let writer = PipeHalf::new(Arc::clone(&pipe))?;
    Ok((reader, writer, Box::new(move || pipe.close())))
}
