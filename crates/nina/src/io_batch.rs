//! Cross-platform batched I/O writer facade with Linux `io_uring` backend.
//!
//! Nina owns the observable batched-write contract: callers stage one or more encoded RPC
//! frames into a single upfront reusable buffer and flush them in one bounded submission.
//! On Linux, [`BatchedWriter::from_fd`] uses `io_uring` (`opcode::Write` + `submit_and_wait`),
//! degrading cleanly to standard `Write` if the kernel/seccomp disallows `io_uring` or on
//! non-Linux targets.

use std::io::{self, Write};
#[cfg(target_os = "linux")]
use std::os::fd::{AsRawFd, OwnedFd};

/// Initial reusable staging buffer capacity in bytes (4 KiB).
pub const INITIAL_STAGING_CAPACITY: usize = 4096;

/// Upper bound before shrinking an oversized staging buffer back down (64 KiB).
pub const MAX_RETAINED_STAGING_CAPACITY: usize = 64 * 1024;

#[cfg(target_os = "linux")]
struct IoUringSink {
    ring: io_uring::IoUring,
    fd: OwnedFd,
}

#[cfg(target_os = "linux")]
impl IoUringSink {
    fn try_new(fd: OwnedFd) -> Result<Self, OwnedFd> {
        match io_uring::IoUring::new(8) {
            Ok(ring) => Ok(Self { ring, fd }),
            Err(_) => Err(fd),
        }
    }

    fn write_all_uring(&mut self, bytes: &[u8]) -> io::Result<()> {
        let mut written = 0usize;
        let raw_fd = io_uring::types::Fd(self.fd.as_raw_fd());

        while written < bytes.len() {
            let chunk = &bytes[written..];
            let chunk_len = u32::try_from(chunk.len()).unwrap_or(u32::MAX);
            // Offset `-1` tells Linux `IORING_OP_WRITE` to use the current file/pipe/socket offset.
            let sqe = io_uring::opcode::Write::new(raw_fd, chunk.as_ptr(), chunk_len)
                .offset(u64::MAX)
                .build()
                .user_data(1);

            // SAFETY: `chunk` points into `bytes`, which remains valid and immutably borrowed
            // until `submit_and_wait(1)` returns and the matching CQE is consumed below before
            // this function exits. `raw_fd` is owned by `self.fd` for the entire lifetime of `self`.
            let push_res = unsafe { self.ring.submission().push(&sqe) };
            if push_res.is_err() {
                return Err(io::Error::other("io_uring submission queue full"));
            }

            self.ring.submit_and_wait(1)?;

            let cqe_result = {
                let mut cq = self.ring.completion();
                cq.next()
                    .map(|cqe| cqe.result())
                    .ok_or_else(|| io::Error::other("io_uring returned no completion entry"))?
            };

            if cqe_result < 0 {
                let err = io::Error::from_raw_os_error(-cqe_result);
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(err);
            }
            if cqe_result == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "io_uring write returned 0 bytes",
                ));
            }
            let n = usize::try_from(cqe_result).unwrap_or(0);
            written += n;
        }
        Ok(())
    }
}

enum WriterBackend {
    #[cfg(target_os = "linux")]
    IoUring(Box<IoUringSink>),
    Std(Box<dyn Write + Send>),
}

/// Reusable, bounded, batched outbound byte writer isolating OS I/O mechanics behind one safe API.
pub struct BatchedWriter {
    backend: WriterBackend,
    staging: Vec<u8>,
}

impl BatchedWriter {
    /// Creates a [`BatchedWriter`] backed by a generic `std::io::Write` stream.
    pub fn from_write<W: Write + Send + 'static>(stream: W) -> Self {
        Self {
            backend: WriterBackend::Std(Box::new(stream)),
            staging: Vec::with_capacity(INITIAL_STAGING_CAPACITY),
        }
    }

    /// Creates a [`BatchedWriter`] backed by a Linux `io_uring` submission ring over `fd`,
    /// falling back transparently to `std::fs::File` writes if `io_uring` is unavailable.
    #[cfg(target_os = "linux")]
    pub fn from_fd(fd: OwnedFd) -> Self {
        let backend = match IoUringSink::try_new(fd) {
            Ok(uring) => {
                tracing::debug!("initialized Linux io_uring batched writer");
                WriterBackend::IoUring(Box::new(uring))
            }
            Err(fd) => {
                tracing::warn!("io_uring unavailable; falling back to standard write backend");
                WriterBackend::Std(Box::new(std::fs::File::from(fd)))
            }
        };
        Self {
            backend,
            staging: Vec::with_capacity(INITIAL_STAGING_CAPACITY),
        }
    }

    /// Returns the active backend label (`"io_uring"` or `"std-write"`).
    pub const fn backend_name(&self) -> &'static str {
        match self.backend {
            #[cfg(target_os = "linux")]
            WriterBackend::IoUring(_) => "io_uring",
            WriterBackend::Std(_) => "std-write",
        }
    }

    /// Appends encoded bytes into the reusable staging buffer without flushing.
    pub fn stage(&mut self, encode_fn: impl FnOnce(&mut Vec<u8>)) {
        encode_fn(&mut self.staging);
    }

    /// Returns the number of bytes currently staged for the next flush.
    pub fn staged_len(&self) -> usize {
        self.staging.len()
    }

    /// Flushes all staged bytes in one batched write and resets the staging buffer for reuse.
    ///
    /// # Errors
    /// Returns an `io::Error` if the underlying write or `io_uring` submission fails.
    pub fn flush(&mut self) -> io::Result<()> {
        if self.staging.is_empty() {
            return Ok(());
        }
        let staged_bytes = self.staging.len();
        let backend_name = self.backend_name();
        let result = match &mut self.backend {
            #[cfg(target_os = "linux")]
            WriterBackend::IoUring(uring) => uring.write_all_uring(&self.staging),
            WriterBackend::Std(stream) => stream
                .write_all(&self.staging)
                .and_then(|()| stream.flush()),
        };
        tracing::trace!(
            bytes = staged_bytes,
            backend = backend_name,
            ok = result.is_ok(),
            "flushed batched RPC write"
        );
        self.staging.clear();
        if self.staging.capacity() > MAX_RETAINED_STAGING_CAPACITY {
            self.staging.shrink_to(INITIAL_STAGING_CAPACITY);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_io_uring_batched_writer_delivers_staged_frames_and_reuses_buffer() {
        use std::io::Read as _;
        use std::os::unix::net::UnixStream;

        let (mut reader, writer_stream) = UnixStream::pair().unwrap();
        let owned_fd: OwnedFd = writer_stream.into();
        let mut writer = BatchedWriter::from_fd(owned_fd);

        let initial_cap = writer.staging.capacity();
        writer.stage(|buf| buf.extend_from_slice(b"frame-1:"));
        writer.stage(|buf| buf.extend_from_slice(b"frame-2:"));
        writer.stage(|buf| buf.extend_from_slice(b"frame-3"));
        writer.flush().unwrap();

        // Buffer capacity is retained across flushes for zero steady-state allocations.
        assert_eq!(writer.staged_len(), 0);
        assert_eq!(writer.staging.capacity(), initial_cap);

        let mut received = [0u8; 23];
        reader.read_exact(&mut received).unwrap();
        assert_eq!(&received, b"frame-1:frame-2:frame-3");
    }

    #[test]
    fn std_batched_writer_reuses_staging_capacity() {
        let mut writer = BatchedWriter::from_write(Vec::<u8>::new());
        let cap = writer.staging.capacity();
        writer.stage(|buf| buf.extend_from_slice(b"hello"));
        writer.flush().unwrap();
        assert_eq!(writer.staged_len(), 0);
        assert_eq!(writer.staging.capacity(), cap);
    }
}
