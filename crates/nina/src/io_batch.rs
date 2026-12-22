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

/// Delivery evidence for a failed outbound write, independent of editor execution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteDisposition {
    /// No bytes from this batch entered the stream.
    NotSent,
    /// Some or all bytes may have entered the stream; resending is unsafe.
    PossiblySent,
}

pub(crate) struct BatchFailure {
    pub disposition: WriteDisposition,
    pub error: io::Error,
}

impl BatchFailure {
    fn new(error: io::Error, possibly_sent: bool) -> Self {
        let disposition = if possibly_sent {
            WriteDisposition::PossiblySent
        } else {
            WriteDisposition::NotSent
        };
        Self { disposition, error }
    }
}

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

    fn write_all_uring(&mut self, bytes: &mut Vec<u8>) -> Result<(), BatchFailure> {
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

            // SAFETY: at most one SQE is in flight on this private, non-SQPOLL ring.
            // Its slice stays allocated and unchanged until the CQE releases the borrow.
            // On a wait failure after the kernel consumed the SQE, abandon the allocation
            // rather than free memory still accessible to the kernel.
            if unsafe { self.ring.submission().push(&sqe) }.is_err() {
                return Err(BatchFailure::new(
                    io::Error::other("io_uring submission queue full"),
                    written != 0,
                ));
            }

            let cqe_result = loop {
                let result = self.ring.submit_and_wait(1);
                if let Some(cqe) = self.ring.completion().next() {
                    break cqe.result();
                }
                if let Err(error) = result {
                    if error.kind() == io::ErrorKind::Interrupted {
                        // The SQ head decides whether the next enter submits or only waits.
                        continue;
                    }
                    let consumed = self.ring.submission().is_empty();
                    if consumed {
                        // No CQE and no safe way to prove the kernel dropped the pointer.
                        // The writer is retired below; this exceptional path leaks one buffer.
                        std::mem::forget(std::mem::take(bytes));
                    }
                    return Err(BatchFailure::new(error, consumed || written != 0));
                }
            };

            if cqe_result < 0 {
                let err = io::Error::from_raw_os_error(-cqe_result);
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(BatchFailure::new(err, written != 0));
            }
            if cqe_result == 0 {
                return Err(BatchFailure::new(
                    io::ErrorKind::WriteZero.into(),
                    written != 0,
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
    failure: Option<WriteDisposition>,
}

impl BatchedWriter {
    /// Creates a [`BatchedWriter`] backed by a generic `std::io::Write` stream.
    pub fn from_write<W: Write + Send + 'static>(stream: W) -> Self {
        Self {
            backend: WriterBackend::Std(Box::new(stream)),
            staging: Vec::with_capacity(INITIAL_STAGING_CAPACITY),
            failure: None,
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
            failure: None,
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

    /// Appends encoded bytes without flushing, unless this writer has already failed.
    pub fn stage(&mut self, encode_fn: impl FnOnce(&mut Vec<u8>)) {
        if self.failure.is_none() {
            encode_fn(&mut self.staging);
        }
    }

    pub(crate) const fn failure(&self) -> Option<WriteDisposition> {
        self.failure
    }

    /// Returns the number of bytes currently staged for the next flush.
    pub fn staged_len(&self) -> usize {
        self.staging.len()
    }

    /// Flushes all staged bytes in one batched write and resets the staging buffer for reuse.
    ///
    /// # Errors
    /// A failed flush may have written a prefix or the entire batch. It discards the staging
    /// buffer and permanently disables this writer; further flushes fail without writing.
    pub fn flush(&mut self) -> io::Result<()> {
        self.flush_classified().map_err(|failure| failure.error)
    }

    pub(crate) fn flush_classified(&mut self) -> Result<(), BatchFailure> {
        if self.failure.is_some() {
            return Err(BatchFailure::new(io::ErrorKind::BrokenPipe.into(), false));
        }
        if self.staging.is_empty() {
            return Ok(());
        }
        let staged_bytes = self.staging.len();
        let backend_name = self.backend_name();
        let result = match &mut self.backend {
            #[cfg(target_os = "linux")]
            WriterBackend::IoUring(uring) => uring.write_all_uring(&mut self.staging),
            WriterBackend::Std(stream) => write_all_std(stream, &self.staging),
        };
        if let Err(failure) = &result {
            self.failure = Some(failure.disposition);
        }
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

fn write_all_std(stream: &mut dyn Write, bytes: &[u8]) -> Result<(), BatchFailure> {
    let mut remaining = bytes;
    while !remaining.is_empty() {
        let written = remaining.len() != bytes.len();
        match stream.write(remaining) {
            Ok(0) => return Err(BatchFailure::new(io::ErrorKind::WriteZero.into(), written)),
            Ok(count) => remaining = &remaining[count..],
            Err(error) if error.kind() == io::ErrorKind::Interrupted => (),
            Err(error) => return Err(BatchFailure::new(error, written)),
        }
    }
    stream
        .flush()
        .map_err(|error| BatchFailure::new(error, true))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_fd_writer_delivers_batches_and_stops_after_failure() {
        use std::io::Read as _;
        use std::net::Shutdown;
        use std::os::unix::net::UnixStream;

        let _ = crate::test_logging::init_test_logging();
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

        reader.shutdown(Shutdown::Read).unwrap();
        writer.stage(|buf| buf.extend_from_slice(b"unsent"));
        assert_eq!(
            writer.flush_classified().err().unwrap().disposition,
            WriteDisposition::NotSent
        );
        assert_eq!(writer.staged_len(), 0);
        assert!(writer.flush().is_err());
    }

    #[test]
    fn failed_batch_never_reenters_the_stream() {
        use std::sync::{Arc, Mutex};

        struct Fault {
            remaining: usize,
            seen: Arc<Mutex<Vec<u8>>>,
        }
        impl Write for Fault {
            fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                if self.remaining == 0 {
                    return Err(io::ErrorKind::BrokenPipe.into());
                }
                let count = bytes.len().min(self.remaining);
                self.seen.lock().unwrap().extend(&bytes[..count]);
                self.remaining -= count;
                Ok(count)
            }
            fn flush(&mut self) -> io::Result<()> {
                Err(io::ErrorKind::ConnectionReset.into())
            }
        }

        let batch = b"edit-1|edit-2";
        for (limit, expected) in [
            (0, WriteDisposition::NotSent),
            (7, WriteDisposition::PossiblySent),
            (batch.len(), WriteDisposition::PossiblySent),
        ] {
            let seen = Arc::new(Mutex::new(Vec::new()));
            let mut writer = BatchedWriter::from_write(Fault {
                remaining: limit,
                seen: Arc::clone(&seen),
            });
            writer.stage(|buf| buf.extend_from_slice(batch));
            assert_eq!(
                writer.flush_classified().err().unwrap().disposition,
                expected
            );
            assert_eq!(writer.staged_len(), 0);
            assert!(writer.flush().is_err());
            writer.stage(|buf| buf.extend_from_slice(b"later"));
            assert!(writer.flush().is_err());
            assert_eq!(*seen.lock().unwrap(), &batch[..limit]);
        }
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
