//! Bounded, read-only source lookahead. Target IO, hashing, publication and SQLite
//! remain on the engine's existing path. A file lease must outlive its attempt.

use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use crossbeam_channel::{bounded, Receiver, RecvTimeoutError, SendTimeoutError, Sender};
use koalacopy_vfs::{
    capture_file_identity, capture_open_file_identity, BufferPool, FileIdentity, ScannedFileEntry,
    SharedChunk,
};

const CHUNK_COUNT: usize = 32;
const OPEN_FILES: usize = 2;
const POLL: Duration = Duration::from_millis(25);

struct Control {
    stopped: AtomicBool,
    external_cancelled: Box<dyn Fn() -> bool + Send + Sync>,
}

impl Control {
    fn cancelled(&self) -> bool {
        self.stopped.load(Ordering::Acquire) || (self.external_cancelled)()
    }
}

#[derive(Clone)]
struct Failure {
    kind: io::ErrorKind,
    message: String,
}

impl Failure {
    fn from_error(error: io::Error) -> Self {
        Self {
            kind: error.kind(),
            message: error.to_string(),
        }
    }

    fn error(&self) -> io::Error {
        io::Error::new(self.kind, self.message.clone())
    }
}

struct FilePermit(Sender<()>);

impl Drop for FilePermit {
    fn drop(&mut self) {
        let _ = self.0.try_send(());
    }
}

struct SourceFile {
    entry: ScannedFileEntry,
    identity: FileIdentity,
    guard: File,
    abandoned: AtomicBool,
    _permit: FilePermit,
}

impl SourceFile {
    fn validate(&self) -> io::Result<()> {
        if capture_open_file_identity(&self.guard)? != self.identity
            || capture_file_identity(&self.entry.abs_path)? != self.identity
        {
            return Err(changed(
                &self.entry,
                "source identity changed during prefetch",
            ));
        }
        Ok(())
    }
}

enum FileMessage {
    Data(SharedChunk),
    Complete { bytes: u64 },
    ReadError(Failure),
}

enum Delivery {
    File(PrefetchedFile),
    ReadError(Failure),
    Finished,
}

/// Own this value until verification, publication and evidence persistence finish.
/// Its read-only handle and file permit remain held even after `read_next` ends.
pub(crate) struct PrefetchedFile {
    source: Arc<SourceFile>,
    messages: Receiver<FileMessage>,
    control: Arc<Control>,
    bytes_consumed: u64,
    complete: bool,
    failure: Option<Failure>,
}

impl PrefetchedFile {
    pub(crate) fn entry(&self) -> &ScannedFileEntry {
        &self.source.entry
    }

    pub(crate) fn identity(&self) -> &FileIdentity {
        &self.source.identity
    }

    pub(crate) fn guard(&self) -> &File {
        &self.source.guard
    }

    pub(crate) fn validate_unchanged(&self) -> io::Result<()> {
        self.source.validate()
    }

    /// `None` means explicit, length-checked completion; a disconnected producer
    /// never means EOF. The returned chunk can directly fan out to all writers.
    pub(crate) fn read_next(&mut self) -> io::Result<Option<SharedChunk>> {
        if let Some(failure) = &self.failure {
            return Err(failure.error());
        }
        if self.control.cancelled() {
            return Err(cancelled());
        }
        if self.complete {
            return Ok(None);
        }
        let result = loop {
            if self.control.cancelled() {
                break Err(cancelled());
            }
            match self.messages.recv_timeout(POLL) {
                Ok(FileMessage::Data(chunk)) => {
                    self.bytes_consumed += chunk.len() as u64;
                    if self.bytes_consumed > self.source.identity.len {
                        break Err(changed(self.entry(), "prefetch exceeded scanned size"));
                    }
                    break Ok(Some(chunk));
                }
                Ok(FileMessage::Complete { bytes }) => {
                    if bytes != self.bytes_consumed || bytes != self.source.identity.len {
                        break Err(changed(self.entry(), "incomplete prefetched source stream"));
                    }
                    match self.validate_unchanged() {
                        Ok(()) => {
                            self.complete = true;
                            break Ok(None);
                        }
                        Err(error) => break Err(error),
                    }
                }
                Ok(FileMessage::ReadError(error)) => break Err(error.error()),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    break Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "source prefetch disconnected without explicit completion",
                    ));
                }
            }
        };
        if let Err(error) = &result {
            self.failure = Some(Failure {
                kind: error.kind(),
                message: error.to_string(),
            });
        }
        result
    }
}

impl Drop for PrefetchedFile {
    fn drop(&mut self) {
        self.source.abandoned.store(true, Ordering::Release);
    }
}

/// A single producer and at most two open source files, using the existing pool.
/// Each file queues at most 31 chunks; including one producer lease, the next
/// file can read ahead 64 MiB with desktop 2 MiB chunks. Current-file chunks and
/// next-file chunks together remain bounded by the shared 128 MiB desktop pool.
/// Drop cancels all queue/pool waits and joins the producer. An in-flight kernel
/// read still depends on the storage driver returning; this is not overlapped IO.
pub(crate) struct SourcePrefetcher {
    files: Option<Receiver<Delivery>>,
    control: Arc<Control>,
    worker: Option<JoinHandle<()>>,
    finished: bool,
}

impl SourcePrefetcher {
    pub(crate) fn spawn<C, P>(
        entries: Vec<ScannedFileEntry>,
        pool: BufferPool,
        should_cancel: C,
        on_source_read: P,
    ) -> io::Result<Self>
    where
        C: Fn() -> bool + Send + Sync + 'static,
        P: Fn(usize) + Send + Sync + 'static,
    {
        let control = Arc::new(Control {
            stopped: AtomicBool::new(false),
            external_cancelled: Box::new(should_cancel),
        });
        let (tx, rx) = bounded(OPEN_FILES);
        let worker_control = control.clone();
        let worker = std::thread::Builder::new()
            .name("koalacopy-source-prefetch".into())
            .spawn(move || produce(entries, pool, worker_control, tx, on_source_read))?;
        Ok(Self {
            files: Some(rx),
            control,
            worker: Some(worker),
            finished: false,
        })
    }

    pub(crate) fn next_file(&mut self) -> io::Result<Option<PrefetchedFile>> {
        if self.control.cancelled() {
            return Err(cancelled());
        }
        if self.finished {
            return Ok(None);
        }
        loop {
            if self.control.cancelled() {
                return Err(cancelled());
            }
            match self
                .files
                .as_ref()
                .expect("active stream")
                .recv_timeout(POLL)
            {
                Ok(Delivery::File(file)) => return Ok(Some(file)),
                Ok(Delivery::Finished) => {
                    self.finished = true;
                    return Ok(None);
                }
                Ok(Delivery::ReadError(error)) => return Err(error.error()),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "source prefetch stopped without stream completion",
                    ));
                }
            }
        }
    }
}

impl Drop for SourcePrefetcher {
    fn drop(&mut self) {
        self.control.stopped.store(true, Ordering::Release);
        // Drop queued files before joining so their chunks and file permits recycle.
        self.files.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn cancelled() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "source prefetch cancelled")
}

fn changed(entry: &ScannedFileEntry, reason: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("{}: {reason}", entry.rel_path),
    )
}

fn send_controlled<T, C>(sender: &Sender<T>, mut message: T, mut stopped: C) -> bool
where
    C: FnMut() -> bool,
{
    loop {
        if stopped() {
            return false;
        }
        match sender.send_timeout(message, POLL) {
            Ok(()) => return true,
            Err(SendTimeoutError::Timeout(returned)) => message = returned,
            Err(SendTimeoutError::Disconnected(_)) => return false,
        }
    }
}

fn open_source(entry: ScannedFileEntry, permit: FilePermit) -> io::Result<SourceFile> {
    let identity = capture_file_identity(&entry.abs_path)?;
    if identity.len != entry.size_bytes
        || !identity.matches_unix_modified_time(entry.mtime_unix_secs, entry.mtime_nanos)
    {
        return Err(changed(&entry, "source changed after scanning"));
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(0x1);
        // The job rereads source content in its final check. Keep default
        // caching: SEQUENTIAL_SCAN may evict consumed pages too eagerly.
    }
    let guard = options.open(&entry.abs_path)?;
    let source = SourceFile {
        entry,
        identity,
        guard,
        abandoned: AtomicBool::new(false),
        _permit: permit,
    };
    source.validate()?;
    Ok(source)
}

fn read_source<P>(
    source: &SourceFile,
    sender: &Sender<FileMessage>,
    pool: &BufferPool,
    control: &Control,
    on_source_read: &P,
) -> io::Result<()>
where
    P: Fn(usize),
{
    let stopped = || control.cancelled() || source.abandoned.load(Ordering::Acquire);
    let mut input = &source.guard;
    let mut bytes = 0u64;
    loop {
        let Some(mut buffer) = pool.checkout_with_control(stopped) else {
            return if control.cancelled() {
                Err(cancelled())
            } else {
                Ok(()) // The consumer deliberately discarded this file.
            };
        };
        let count = input.read(buffer.as_mut_capacity_slice())?;
        if count == 0 {
            break;
        }
        on_source_read(count); // Source read IO (possibly cached), never logical completion bytes.
        bytes += count as u64;
        if bytes > source.identity.len {
            return Err(changed(&source.entry, "source grew while prefetching"));
        }
        buffer.set_len(count);
        if !send_controlled(sender, FileMessage::Data(buffer.freeze()), stopped) {
            return if control.cancelled() {
                Err(cancelled())
            } else {
                Ok(())
            };
        }
    }
    if bytes != source.identity.len {
        return Err(changed(&source.entry, "source ended before scanned size"));
    }
    source.validate()?;
    send_controlled(sender, FileMessage::Complete { bytes }, stopped);
    Ok(())
}

fn produce<P>(
    entries: Vec<ScannedFileEntry>,
    pool: BufferPool,
    control: Arc<Control>,
    files: Sender<Delivery>,
    on_source_read: P,
) where
    P: Fn(usize),
{
    let (permits_tx, permits_rx) = bounded(OPEN_FILES);
    for _ in 0..OPEN_FILES {
        permits_tx.send(()).expect("fresh permit queue");
    }
    for entry in entries {
        loop {
            if control.cancelled() {
                return;
            }
            match permits_rx.recv_timeout(POLL) {
                Ok(()) => break,
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
        let source = match open_source(entry, FilePermit(permits_tx.clone())) {
            Ok(source) => Arc::new(source),
            Err(error) => {
                send_controlled(
                    &files,
                    Delivery::ReadError(Failure::from_error(error)),
                    || control.cancelled(),
                );
                return;
            }
        };
        let (tx, rx) = bounded(CHUNK_COUNT - 1);
        let file = PrefetchedFile {
            source: source.clone(),
            messages: rx,
            control: control.clone(),
            bytes_consumed: 0,
            complete: false,
            failure: None,
        };
        if !send_controlled(&files, Delivery::File(file), || control.cancelled()) {
            return;
        }
        if let Err(error) = read_source(&source, &tx, &pool, &control, &on_source_read) {
            let failure = Failure::from_error(error);
            send_controlled(&tx, FileMessage::ReadError(failure.clone()), || {
                control.cancelled() || source.abandoned.load(Ordering::Acquire)
            });
            send_controlled(&files, Delivery::ReadError(failure), || control.cancelled());
            return;
        }
    }
    send_controlled(&files, Delivery::Finished, || control.cancelled());
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::AtomicU64;

    fn fixtures(sizes: &[usize]) -> (tempfile::TempDir, Vec<ScannedFileEntry>, Vec<Vec<u8>>) {
        let temp = tempfile::tempdir().unwrap();
        let mut entries = Vec::new();
        let mut payloads = Vec::new();
        for (index, size) in sizes.iter().enumerate() {
            let payload: Vec<_> = (0..*size)
                .map(|n| (n.wrapping_mul(17) + index) as u8)
                .collect();
            let name = format!("file_{index}.bin");
            let path = temp.path().join(&name);
            fs::write(&path, &payload).unwrap();
            let metadata = fs::metadata(&path).unwrap();
            let (mtime_unix_secs, mtime_nanos) =
                koalacopy_vfs::system_time_to_unix_parts(metadata.modified().unwrap()).unwrap();
            entries.push(ScannedFileEntry {
                abs_path: path,
                rel_path: name,
                size_bytes: *size as u64,
                mtime_unix_secs,
                mtime_nanos,
            });
            payloads.push(payload);
        }
        (temp, entries, payloads)
    }

    fn consume(file: &mut PrefetchedFile) -> Vec<u8> {
        let mut bytes = Vec::new();
        while let Some(chunk) = file.read_next().unwrap() {
            bytes.extend_from_slice(&chunk);
        }
        bytes
    }

    fn fake_file(entry: ScannedFileEntry) -> (PrefetchedFile, Sender<FileMessage>) {
        let (permit_tx, _permit_rx) = bounded(OPEN_FILES);
        let source = Arc::new(open_source(entry, FilePermit(permit_tx)).unwrap());
        let (tx, rx) = bounded(2);
        (
            PrefetchedFile {
                source,
                messages: rx,
                control: Arc::new(Control {
                    stopped: AtomicBool::new(false),
                    external_cancelled: Box::new(|| false),
                }),
                bytes_consumed: 0,
                complete: false,
                failure: None,
            },
            tx,
        )
    }

    #[test]
    fn ordered_prefetch_preserves_bytes_identities_and_empty_file_completion() {
        let (_temp, entries, payloads) = fixtures(&[0, 3, 131_073]);
        let io_bytes = Arc::new(AtomicU64::new(0));
        let observed = io_bytes.clone();
        let pool = BufferPool::new(4096, 4);
        let mut pipeline = SourcePrefetcher::spawn(
            entries.clone(),
            pool.clone(),
            || false,
            move |n| {
                observed.fetch_add(n as u64, Ordering::Relaxed);
            },
        )
        .unwrap();
        for (entry, payload) in entries.iter().zip(payloads) {
            let mut file = pipeline.next_file().unwrap().unwrap();
            assert_eq!(file.entry().rel_path, entry.rel_path);
            assert_eq!(
                file.identity(),
                &capture_open_file_identity(file.guard()).unwrap()
            );
            assert_eq!(consume(&mut file), payload);
            file.validate_unchanged().unwrap();
            assert!(file.read_next().unwrap().is_none());
        }
        assert!(pipeline.next_file().unwrap().is_none());
        drop(pipeline);
        assert_eq!(io_bytes.load(Ordering::Relaxed), 131_076);
        assert_eq!(pool.available_buffers(), 4);
    }

    #[test]
    fn disconnected_or_short_stream_is_never_successful_eof() {
        let (_temp, entries, _) = fixtures(&[3]);
        let (mut file, tx) = fake_file(entries[0].clone());
        drop(tx);
        assert_eq!(
            file.read_next().err().unwrap().kind(),
            io::ErrorKind::UnexpectedEof
        );
        assert_eq!(
            file.read_next().err().unwrap().kind(),
            io::ErrorKind::UnexpectedEof
        );
        drop(file);
        let (mut file, tx) = fake_file(entries[0].clone());
        tx.send(FileMessage::Complete { bytes: 0 }).unwrap();
        assert_eq!(
            file.read_next().err().unwrap().kind(),
            io::ErrorKind::InvalidData
        );
    }

    #[test]
    fn explicit_read_failure_is_preserved_even_after_queued_data() {
        let (_temp, entries, _) = fixtures(&[3]);
        let (mut file, tx) = fake_file(entries[0].clone());
        let pool = BufferPool::new(4096, 2);
        let mut chunk = pool.checkout();
        chunk.set_len(1);
        tx.send(FileMessage::Data(chunk.freeze())).unwrap();
        tx.send(FileMessage::ReadError(Failure::from_error(io::Error::new(
            io::ErrorKind::Other,
            "injected source device read failure",
        ))))
        .unwrap();
        assert_eq!(file.read_next().unwrap().unwrap().len(), 1);
        let error = file.read_next().err().unwrap();
        assert_eq!(error.kind(), io::ErrorKind::Other);
        assert!(error.to_string().contains("injected source device"));
        assert!(!file.complete);
    }

    #[test]
    fn a_completed_file_keeps_its_permit_until_the_attempt_releases_it() {
        let (_temp, entries, _) = fixtures(&[1, 1, 1]);
        let pool = BufferPool::new(4096, 4);
        let mut pipeline = SourcePrefetcher::spawn(entries, pool, || false, |_| {}).unwrap();
        let mut first = pipeline.next_file().unwrap().unwrap();
        consume(&mut first);
        let mut second = pipeline.next_file().unwrap().unwrap();
        consume(&mut second);
        assert!(matches!(
            pipeline
                .files
                .as_ref()
                .unwrap()
                .recv_timeout(Duration::from_millis(75)),
            Err(RecvTimeoutError::Timeout)
        ));
        drop(first);
        let mut third = pipeline.next_file().unwrap().unwrap();
        assert_eq!(third.entry().rel_path, "file_2.bin");
        consume(&mut third);
        drop((second, third));
        assert!(pipeline.next_file().unwrap().is_none());
    }

    #[test]
    fn dropping_pipeline_cancels_pool_wait_with_chunks_still_held_by_consumer() {
        let (_temp, entries, _) = fixtures(&[65_536]);
        let pool = BufferPool::new(4096, 2);
        let mut pipeline =
            SourcePrefetcher::spawn(entries, pool.clone(), || false, |_| {}).unwrap();
        let mut file = pipeline.next_file().unwrap().unwrap();
        let first = file.read_next().unwrap().unwrap();
        let second = file.read_next().unwrap().unwrap();
        assert_eq!(pool.available_buffers(), 0);
        let (tx, rx) = bounded(1);
        let dropper = std::thread::spawn(move || {
            drop(pipeline);
            tx.send(()).unwrap();
        });
        rx.recv_timeout(Duration::from_secs(2)).unwrap();
        dropper.join().unwrap();
        assert_eq!(
            file.read_next().err().unwrap().kind(),
            io::ErrorKind::Interrupted
        );
        drop((file, first, second));
        assert_eq!(pool.available_buffers(), 2);
    }

    #[test]
    fn dropping_pipeline_cancels_full_file_queue_and_recycles_all_buffers() {
        let (_temp, entries, _) = fixtures(&[4096 * 64]);
        let pool = BufferPool::new(4096, 40);
        let (tx, rx) = bounded(1);
        let read = Arc::new(AtomicU64::new(0));
        let observed = read.clone();
        let mut pipeline = SourcePrefetcher::spawn(
            entries,
            pool.clone(),
            || false,
            move |n| {
                let total = observed.fetch_add(n as u64, Ordering::Relaxed) + n as u64;
                if total >= (CHUNK_COUNT * 4096) as u64 {
                    let _ = tx.try_send(());
                }
            },
        )
        .unwrap();
        let file = pipeline.next_file().unwrap().unwrap();
        rx.recv_timeout(Duration::from_secs(2)).unwrap();
        let (done_tx, done_rx) = bounded(1);
        let dropper = std::thread::spawn(move || {
            drop(pipeline);
            done_tx.send(()).unwrap();
        });
        done_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        dropper.join().unwrap();
        assert_eq!(read.load(Ordering::Relaxed), (CHUNK_COUNT * 4096) as u64);
        drop(file);
        assert_eq!(pool.available_buffers(), 40);
    }

    #[test]
    fn discarded_unread_file_does_not_block_the_next_file() {
        let (_temp, entries, payloads) = fixtures(&[65_536, 7]);
        let pool = BufferPool::new(4096, 2);
        let mut pipeline =
            SourcePrefetcher::spawn(entries, pool.clone(), || false, |_| {}).unwrap();
        drop(pipeline.next_file().unwrap().unwrap());
        let mut next = pipeline.next_file().unwrap().unwrap();
        assert_eq!(next.entry().rel_path, "file_1.bin");
        assert_eq!(consume(&mut next), payloads[1]);
        drop(next);
        assert!(pipeline.next_file().unwrap().is_none());
        drop(pipeline);
        assert_eq!(pool.available_buffers(), 2);
    }

    #[test]
    fn changed_or_missing_source_fails_before_delivering_a_file() {
        let (_temp, entries, _) = fixtures(&[3]);
        fs::write(&entries[0].abs_path, b"changed length").unwrap();
        let mut pipeline =
            SourcePrefetcher::spawn(entries.clone(), BufferPool::new(4096, 2), || false, |_| {})
                .unwrap();
        assert_eq!(
            pipeline.next_file().err().unwrap().kind(),
            io::ErrorKind::InvalidData
        );
        drop(pipeline);
        fs::remove_file(&entries[0].abs_path).unwrap();
        let mut pipeline =
            SourcePrefetcher::spawn(entries, BufferPool::new(4096, 2), || false, |_| {}).unwrap();
        assert_eq!(
            pipeline.next_file().err().unwrap().kind(),
            io::ErrorKind::NotFound
        );
    }

    #[test]
    fn external_cancellation_interrupts_both_file_and_stream_receivers() {
        let (_temp, entries, _) = fixtures(&[3, 3]);
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = stop.clone();
        let mut pipeline = SourcePrefetcher::spawn(
            entries,
            BufferPool::new(4096, 2),
            move || worker_stop.load(Ordering::Acquire),
            |_| {},
        )
        .unwrap();
        let mut file = pipeline.next_file().unwrap().unwrap();
        stop.store(true, Ordering::Release);
        assert_eq!(
            file.read_next().err().unwrap().kind(),
            io::ErrorKind::Interrupted
        );
        assert_eq!(
            pipeline.next_file().err().unwrap().kind(),
            io::ErrorKind::Interrupted
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_read_guard_prevents_source_writes_until_attempt_releases_file() {
        let (_temp, entries, _) = fixtures(&[3]);
        let path = entries[0].abs_path.clone();
        let mut pipeline =
            SourcePrefetcher::spawn(entries, BufferPool::new(4096, 2), || false, |_| {}).unwrap();
        let mut file = pipeline.next_file().unwrap().unwrap();
        consume(&mut file);
        assert!(OpenOptions::new().write(true).open(&path).is_err());
        assert!(pipeline.next_file().unwrap().is_none());
        drop(pipeline);
        assert!(OpenOptions::new().write(true).open(&path).is_err());
        drop(file);
        assert!(OpenOptions::new().write(true).open(&path).is_ok());
    }
}
