use std::alloc::{alloc_zeroed, dealloc, handle_alloc_error, Layout};
use std::ops::Deref;
use std::ptr::NonNull;
use std::sync::Arc;
use std::time::Duration;

use crossbeam_channel::{bounded, Receiver, RecvTimeoutError, Sender};

/// 4096-byte page/sector alignment required by Windows `FILE_FLAG_NO_BUFFERING`
/// and Linux `O_DIRECT` DMA transfers.
pub const PAGE_ALIGNMENT: usize = 4096;

/// Rounds `size` up to the nearest multiple of `PAGE_ALIGNMENT` (minimum 4096).
#[inline]
pub const fn round_up_aligned(size: usize) -> usize {
    let s = if size == 0 { PAGE_ALIGNMENT } else { size };
    (s + PAGE_ALIGNMENT - 1) & !(PAGE_ALIGNMENT - 1)
}

/// Heap-allocated buffer guaranteed to start on a 4096-byte boundary with a
/// capacity that is a multiple of 4096 bytes.
pub struct AlignedBuffer {
    ptr: NonNull<u8>,
    layout: Layout,
    len: usize,
}

// SAFETY: `AlignedBuffer` uniquely owns its heap allocation until wrapped in `Arc`.
unsafe impl Send for AlignedBuffer {}
unsafe impl Sync for AlignedBuffer {}

impl AlignedBuffer {
    pub fn new(min_capacity: usize) -> Self {
        let cap = round_up_aligned(min_capacity);
        let layout =
            Layout::from_size_align(cap, PAGE_ALIGNMENT).expect("valid 4096-aligned layout");
        // SAFETY: `cap` >= 4096 (non-zero) and `PAGE_ALIGNMENT` is a power of two.
        let raw = unsafe { alloc_zeroed(layout) };
        let ptr = NonNull::new(raw).unwrap_or_else(|| handle_alloc_error(layout));
        Self {
            ptr,
            layout,
            len: 0,
        }
    }

    #[inline]
    pub fn capacity(&self) -> usize {
        self.layout.size()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.len
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    pub fn set_len(&mut self, new_len: usize) {
        assert!(
            new_len <= self.capacity(),
            "AlignedBuffer::set_len({new_len}) exceeds capacity {}",
            self.capacity()
        );
        self.len = new_len;
    }

    /// Full aligned mutable backing slice (`0..capacity`), suitable for direct/unbuffered reads.
    #[inline]
    pub fn as_mut_capacity_slice(&mut self) -> &mut [u8] {
        // SAFETY: `self.ptr` points to `self.capacity()` initialized bytes.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.capacity()) }
    }

    /// Valid payload slice (`0..len`).
    #[inline]
    pub fn as_slice(&self) -> &[u8] {
        // SAFETY: `self.len <= self.capacity()` and memory was zero-initialized / filled.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }
}

impl Deref for AlignedBuffer {
    type Target = [u8];

    #[inline]
    fn deref(&self) -> &Self::Target {
        self.as_slice()
    }
}

impl Drop for AlignedBuffer {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` was allocated with `self.layout` via `alloc_zeroed`.
        unsafe {
            dealloc(self.ptr.as_ptr(), self.layout);
        }
    }
}

/// RAII mutable buffer lease checked out from `BufferPool`.
///
/// Guarantees zero pool slot leaks: if dropped early (e.g. on EOF `read == 0`, I/O error,
/// or cancellation) without calling `.freeze()`, the underlying `AlignedBuffer` is
/// automatically returned to `BufferPool` instead of being deallocated!
pub struct PooledBufferMut {
    buf: Option<AlignedBuffer>,
    return_tx: Sender<AlignedBuffer>,
}

impl PooledBufferMut {
    #[inline]
    pub fn capacity(&self) -> usize {
        self.buf.as_ref().expect("buffer present").capacity()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.buf.as_ref().expect("buffer present").len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[inline]
    pub fn set_len(&mut self, new_len: usize) {
        self.buf.as_mut().expect("buffer present").set_len(new_len);
    }

    #[inline]
    pub fn as_mut_capacity_slice(&mut self) -> &mut [u8] {
        self.buf
            .as_mut()
            .expect("buffer present")
            .as_mut_capacity_slice()
    }

    #[inline]
    pub fn as_slice(&self) -> &[u8] {
        self.buf.as_ref().expect("buffer present").as_slice()
    }

    /// Transitions this mutable lease into an immutable reference-counted `SharedChunk`
    /// that can be fanned out to N destination writers with zero copying.
    #[inline]
    pub fn freeze(mut self) -> SharedChunk {
        let buf = self.buf.take().expect("buffer present on freeze");
        SharedChunk {
            inner: Arc::new(PooledInner {
                buf: Some(buf),
                return_tx: self.return_tx.clone(),
            }),
        }
    }
}

impl Drop for PooledBufferMut {
    fn drop(&mut self) {
        if let Some(mut buf) = self.buf.take() {
            buf.set_len(0);
            let _ = self.return_tx.try_send(buf);
        }
    }
}

struct PooledInner {
    buf: Option<AlignedBuffer>,
    return_tx: Sender<AlignedBuffer>,
}

impl Drop for PooledInner {
    fn drop(&mut self) {
        if let Some(mut buf) = self.buf.take() {
            buf.set_len(0);
            let _ = self.return_tx.try_send(buf);
        }
    }
}

/// Reference-counted read-only chunk shared across all N destination writers.
/// When the slowest destination finishes writing and drops its `SharedChunk`,
/// the underlying 4KB-aligned buffer is automatically recycled back into `BufferPool`.
#[derive(Clone)]
pub struct SharedChunk {
    inner: Arc<PooledInner>,
}

impl SharedChunk {
    #[inline]
    pub fn as_slice(&self) -> &[u8] {
        self.inner
            .buf
            .as_ref()
            .expect("buffer alive while SharedChunk exists")
            .as_slice()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.as_slice().len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl Deref for SharedChunk {
    type Target = [u8];

    #[inline]
    fn deref(&self) -> &Self::Target {
        self.as_slice()
    }
}

/// Bounded pool of reusable 4KB-aligned buffers preventing unbounded RAM growth
/// on multi-terabyte offloads (especially critical on iOS/Android).
#[derive(Clone)]
pub struct BufferPool {
    rx: Receiver<AlignedBuffer>,
    tx: Sender<AlignedBuffer>,
    chunk_capacity: usize,
    pool_count: usize,
}

impl BufferPool {
    pub fn new(chunk_capacity: usize, pool_count: usize) -> Self {
        let count = pool_count.max(2);
        let aligned_cap = round_up_aligned(chunk_capacity);
        let (tx, rx) = bounded(count);
        for _ in 0..count {
            tx.send(AlignedBuffer::new(aligned_cap))
                .expect("fresh bounded channel accepts initial buffers");
        }
        Self {
            rx,
            tx,
            chunk_capacity: aligned_cap,
            pool_count: count,
        }
    }

    /// Desktop default: 64 x 2 MiB = 128 MiB bounded pool.
    pub fn desktop_default() -> Self {
        Self::new(2 * 1024 * 1024, 64)
    }

    /// Mobile default: 32 x 1 MiB = 32 MiB bounded pool for strict iOS/Android Jetsam safety.
    pub fn mobile_default() -> Self {
        Self::new(1024 * 1024, 32)
    }

    #[inline]
    pub fn chunk_capacity(&self) -> usize {
        self.chunk_capacity
    }

    #[inline]
    pub fn available_buffers(&self) -> usize {
        self.rx.len()
    }

    #[inline]
    pub fn total_bytes_budget(&self) -> usize {
        self.chunk_capacity * self.pool_count
    }

    /// Blocks (providing natural backpressure) until a free aligned buffer is available,
    /// returning an RAII `PooledBufferMut` that auto-recycles even on early drop/EOF.
    pub fn checkout(&self) -> PooledBufferMut {
        let buf = self
            .rx
            .recv()
            .expect("BufferPool channel never closes while BufferPool is alive");
        PooledBufferMut {
            buf: Some(buf),
            return_tx: self.tx.clone(),
        }
    }

    /// Like `checkout`, but cancellation can release a producer waiting behind
    /// retained chunks. Existing leases are untouched and still recycle normally.
    pub fn checkout_with_control<F>(&self, mut should_cancel: F) -> Option<PooledBufferMut>
    where
        F: FnMut() -> bool,
    {
        loop {
            if should_cancel() {
                return None;
            }
            match self.rx.recv_timeout(Duration::from_millis(25)) {
                Ok(buf) => {
                    let lease = PooledBufferMut {
                        buf: Some(buf),
                        return_tx: self.tx.clone(),
                    };
                    if should_cancel() {
                        return None;
                    }
                    return Some(lease);
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    unreachable!("BufferPool retains its own sender")
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aligned_buffer_satisfies_4k_alignment_and_recycles_on_both_freeze_and_early_drop() {
        let pool = BufferPool::new(8192, 4);
        assert_eq!(pool.available_buffers(), 4);

        // Simulate 100 consecutive EOF early drops without calling freeze()!
        for _ in 0..100 {
            let mut eof_buf = pool.checkout();
            assert_eq!(
                eof_buf.as_mut_capacity_slice().as_ptr() as usize % PAGE_ALIGNMENT,
                0
            );
            // Dropped directly here without freeze()
        }
        assert_eq!(pool.available_buffers(), 4);

        let mut buf = pool.checkout();
        buf.as_mut_capacity_slice()[..5].copy_from_slice(b"hello");
        buf.set_len(5);

        let chunk_a = buf.freeze();
        let chunk_b = chunk_a.clone();
        assert_eq!(&*chunk_a, b"hello");
        assert_eq!(&*chunk_b, b"hello");
        assert_eq!(pool.available_buffers(), 3);

        drop(chunk_a);
        drop(chunk_b);
        assert_eq!(pool.available_buffers(), 4);
    }

    #[test]
    fn cancellation_releases_waiting_checkout_without_waiting_for_retained_chunks() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let pool = BufferPool::new(4096, 2);
        let first = pool.checkout().freeze();
        let second = pool.checkout().freeze();
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_pool = pool.clone();
        let worker_cancelled = cancelled.clone();
        let (done_tx, done_rx) = bounded(1);
        let worker = std::thread::spawn(move || {
            let lease =
                worker_pool.checkout_with_control(|| worker_cancelled.load(Ordering::Relaxed));
            done_tx.send(lease.is_none()).unwrap();
        });
        cancelled.store(true, Ordering::Relaxed);
        assert!(done_rx.recv_timeout(Duration::from_secs(2)).unwrap());
        worker.join().unwrap();
        drop((first, second));
        assert_eq!(pool.available_buffers(), 2);
        assert!(pool.checkout_with_control(|| false).is_some());
    }

    #[test]
    fn cancellation_after_acquiring_a_buffer_returns_its_lease() {
        let pool = BufferPool::new(4096, 2);
        let mut polls = 0;
        assert!(pool
            .checkout_with_control(|| {
                polls += 1;
                polls > 1
            })
            .is_none());
        assert_eq!(pool.available_buffers(), 2);
    }
}
