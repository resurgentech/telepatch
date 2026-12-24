//! The record of the names a run brought up, and taking them down on every
//! exit.
//!
//! A [`Cleanup`] records a name before it calls the provider's `up` with it,
//! so a failed `up` still gets its `down`. [`Cleanup::release`] takes one
//! name down now; [`Cleanup::finish`] takes down every name still recorded and
//! says which `down` failed, naming the machine. Dropping a `Cleanup`, as a
//! panic does, finishes it.
//!
//! On SIGINT or SIGTERM, a thread of the harness takes down every name of
//! every live `Cleanup` in the process, the records in the order they were
//! made, then exits with 128 plus the signal's number. A runner has two: one
//! for its cases' machines, finished when each case ends, and one for the
//! run's Docker daemon, finished when the run ends. An `up` that is still
//! running gets the same signal and is waited for; a `down` that is running
//! is left to finish. A second signal kills a running `up` and does not stop
//! the cleanup. Once a signal has come, a thread that calls into a `Cleanup`
//! waits there for the exit.
//!
//! The record is in memory only: nothing is written to disk and no lock is
//! taken. A process killed with SIGKILL leaves its machines up.

use std::fmt;
use std::io::{self, Read};
use std::os::fd::IntoRawFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Once, PoisonError, Weak};
use std::thread;

use crate::provider::{
    DockerEndpoint, DockerProvider, Machine, MachineProvider, ProviderError, ProviderKind, Running,
    lock,
};

/// The signal the process is stopping on, or 0.
static STOPPING: AtomicI32 = AtomicI32::new(0);
/// Every live record, for the signal path.
static RECORDS: Mutex<Vec<Weak<Inner>>> = Mutex::new(Vec::new());
static HANDLERS: Once = Once::new();

/// The names a run brought up, each taken down when it is released, when the
/// record is finished or dropped, or on SIGINT or SIGTERM.
pub struct Cleanup {
    inner: Arc<Inner>,
}

#[derive(Default)]
struct Inner {
    entries: Mutex<Vec<Entry>>,
    /// Signalled whenever a provider call for an entry ends.
    changed: Condvar,
}

struct Entry {
    name: String,
    provider: Provider,
    /// The `--out` of its `up`, where its `down` logs too.
    log_dir: PathBuf,
    call: Call,
}

#[derive(Clone)]
enum Provider {
    Machine(MachineProvider),
    Docker(DockerProvider),
}

impl Provider {
    fn kind(&self) -> ProviderKind {
        match self {
            Provider::Machine(_) => ProviderKind::Machine,
            Provider::Docker(_) => ProviderKind::Docker,
        }
    }

    fn down(&self, name: &str, log_dir: &Path) -> Result<(), ProviderError> {
        match self {
            Provider::Machine(p) => p.down(name, log_dir),
            Provider::Docker(p) => p.down(name, log_dir),
        }
    }
}

/// The provider call running for an entry.
enum Call {
    None,
    Up(Arc<Running>),
    Down,
}

/// A `down` that failed: the machine or Docker endpoint it was for, and why.
#[derive(Debug)]
pub struct DownError {
    pub name: String,
    pub provider: ProviderKind,
    pub error: Box<ProviderError>,
}

impl fmt::Display for DownError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let what = match self.provider {
            ProviderKind::Machine => "machine",
            ProviderKind::Docker => "docker endpoint",
        };
        write!(f, "{what} {} was not taken down: {}", self.name, self.error)
    }
}

impl std::error::Error for DownError {}

/// Every `down` that failed when a record was finished, one line each.
#[derive(Debug)]
pub struct DownErrors(pub Vec<DownError>);

impl fmt::Display for DownErrors {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, e) in self.0.iter().enumerate() {
            if i > 0 {
                writeln!(f)?;
            }
            write!(f, "{e}")?;
        }
        Ok(())
    }
}

impl std::error::Error for DownErrors {}

impl Default for Cleanup {
    fn default() -> Cleanup {
        Cleanup::new()
    }
}

impl Cleanup {
    /// An empty record. The first one made in a process sets up the handling
    /// of SIGINT and SIGTERM.
    pub fn new() -> Cleanup {
        install_handlers();
        let inner = Arc::new(Inner::default());
        let mut records = lock(&RECORDS);
        records.retain(|w| w.strong_count() > 0);
        records.push(Arc::downgrade(&inner));
        Cleanup { inner }
    }

    /// Records `name`, then calls the machine provider's `up --name <name>
    /// --memory-gib <n> [--disk-gib <n>] --out <out>`. The name stays
    /// recorded whether or not `up` succeeds. A name, memory or disk the
    /// provider would be refused is not recorded, and nor is a name already
    /// recorded here.
    pub fn machine_up(
        &self,
        provider: &MachineProvider,
        name: &str,
        memory_gib: u32,
        disk_gib: Option<u32>,
        out: &Path,
    ) -> Result<Machine, ProviderError> {
        MachineProvider::check_request(name, memory_gib, disk_gib)?;
        let running = self.record(name, Provider::Machine(provider.clone()), out)?;
        let r = provider.up(name, memory_gib, disk_gib, out, &running);
        self.inner.up_ended(name);
        r
    }

    /// Records `name`, then calls the Docker provider's `up --name <name>
    /// --out <out>`, as [`Cleanup::machine_up`] does.
    pub fn docker_up(
        &self,
        provider: &DockerProvider,
        name: &str,
        out: &Path,
    ) -> Result<DockerEndpoint, ProviderError> {
        DockerProvider::check_request(name)?;
        let running = self.record(name, Provider::Docker(provider.clone()), out)?;
        let r = provider.up(name, out, &running);
        self.inner.up_ended(name);
        r
    }

    /// Takes `name` down now. On success it is no longer recorded, and is not
    /// taken down again; on failure it stays recorded, and finishing tries it
    /// once more. A name not recorded here is nothing to do.
    pub fn release(&self, name: &str) -> Result<(), DownError> {
        self.inner.take_down(name, Keep::Failed, false)
    }

    /// Takes down every name still recorded, in the order they were
    /// recorded, and forgets each one. Every `down` that failed is in the
    /// error.
    pub fn finish(&self) -> Result<(), DownErrors> {
        let errors = self.inner.take_all_down(false);
        if errors.is_empty() {
            Ok(())
        } else {
            Err(DownErrors(errors))
        }
    }

    /// The names recorded now, in the order they were recorded.
    pub fn recorded(&self) -> Vec<String> {
        self.inner
            .lock_unless_stopping()
            .iter()
            .map(|e| e.name.clone())
            .collect()
    }

    fn record(
        &self,
        name: &str,
        provider: Provider,
        out: &Path,
    ) -> Result<Arc<Running>, ProviderError> {
        let mut entries = self.inner.lock_unless_stopping();
        if entries.iter().any(|e| e.name == name) {
            return Err(ProviderError::Request {
                provider: provider.kind(),
                why: format!("{name} is already up in this run"),
            });
        }
        let running = Arc::new(Running::default());
        entries.push(Entry {
            name: name.to_string(),
            provider,
            log_dir: out.to_path_buf(),
            call: Call::Up(Arc::clone(&running)),
        });
        Ok(running)
    }
}

impl Drop for Cleanup {
    /// Finishes the record. A failed `down` is printed, and panics unless the
    /// thread is already panicking.
    fn drop(&mut self) {
        let r = self.finish();
        lock(&RECORDS).retain(|w| w.strong_count() > 0 && !w.ptr_eq(&Arc::downgrade(&self.inner)));
        if let Err(e) = r {
            if thread::panicking() {
                eprintln!("{e}");
            } else {
                panic!("{e}");
            }
        }
    }
}

/// What becomes of a name whose `down` failed.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Keep {
    /// It stays recorded, to be tried again.
    Failed,
    /// It is forgotten.
    Nothing,
}

impl Inner {
    /// The entries, unless the process is stopping on a signal: then this
    /// thread waits for the signal's cleanup to end the process.
    fn lock_unless_stopping(&self) -> MutexGuard<'_, Vec<Entry>> {
        let entries = lock(&self.entries);
        if stopping().is_some() {
            drop(entries);
            wait_for_exit();
        }
        entries
    }

    fn up_ended(&self, name: &str) {
        let mut entries = lock(&self.entries);
        if let Some(e) = entries.iter_mut().find(|e| e.name == name) {
            e.call = Call::None;
        }
        self.changed.notify_all();
        drop(entries);
        if stopping().is_some() {
            wait_for_exit();
        }
    }

    /// Calls `down` for `name` once no other call for it is running.
    /// `on_signal` is the signal path's own call, which goes on while the
    /// process is stopping.
    fn take_down(&self, name: &str, keep: Keep, on_signal: bool) -> Result<(), DownError> {
        let mut entries = if on_signal {
            lock(&self.entries)
        } else {
            self.lock_unless_stopping()
        };
        let (provider, log_dir) = loop {
            let Some(e) = entries.iter_mut().find(|e| e.name == name) else {
                return Ok(());
            };
            if matches!(e.call, Call::None) {
                e.call = Call::Down;
                break (e.provider.clone(), e.log_dir.clone());
            }
            entries = self
                .changed
                .wait(entries)
                .unwrap_or_else(PoisonError::into_inner);
            if !on_signal && stopping().is_some() {
                drop(entries);
                wait_for_exit();
            }
        };
        drop(entries);
        let r = provider.down(name, &log_dir);
        let mut entries = lock(&self.entries);
        let at = entries.iter().position(|e| e.name == name);
        let r = match r {
            Ok(()) => {
                if let Some(i) = at {
                    entries.remove(i);
                }
                Ok(())
            }
            Err(error) => {
                if let Some(i) = at {
                    match keep {
                        Keep::Failed => entries[i].call = Call::None,
                        Keep::Nothing => {
                            entries.remove(i);
                        }
                    }
                }
                Err(DownError {
                    name: name.to_string(),
                    provider: provider.kind(),
                    error: Box::new(error),
                })
            }
        };
        self.changed.notify_all();
        drop(entries);
        if !on_signal && stopping().is_some() {
            // the signal path will not see this one again: say it here
            if let Err(e) = &r {
                eprintln!("{e}");
            }
            wait_for_exit();
        }
        r
    }

    fn take_all_down(&self, on_signal: bool) -> Vec<DownError> {
        let names: Vec<String> = if on_signal {
            lock(&self.entries)
        } else {
            self.lock_unless_stopping()
        }
        .iter()
        .map(|e| e.name.clone())
        .collect();
        names
            .iter()
            .filter_map(|n| self.take_down(n, Keep::Nothing, on_signal).err())
            .collect()
    }

    /// Sends `sig` to every `up` still running.
    fn signal_ups(&self, sig: i32) {
        for e in lock(&self.entries).iter() {
            if let Call::Up(running) = &e.call {
                running.signal(sig);
            }
        }
    }
}

/// The signal the process is stopping on, if one came.
pub(crate) fn stopping() -> Option<i32> {
    match STOPPING.load(Ordering::SeqCst) {
        0 => None,
        sig => Some(sig),
    }
}

/// Waits for the signal's cleanup to end the process.
pub(crate) fn wait_for_exit() -> ! {
    loop {
        thread::park();
    }
}

/// `SIGINT`, `SIGTERM`, or the number.
pub(crate) fn signal_name(sig: i32) -> String {
    match sig {
        libc::SIGINT => "SIGINT".to_string(),
        libc::SIGTERM => "SIGTERM".to_string(),
        libc::SIGKILL => "SIGKILL".to_string(),
        n => format!("signal {n}"),
    }
}

fn live_records() -> Vec<Arc<Inner>> {
    lock(&RECORDS).iter().filter_map(Weak::upgrade).collect()
}

/// Sets up the handling of SIGINT and SIGTERM, once per process. The handler
/// writes the signal's number to a socket; a thread reads it and does the
/// work, outside the handler.
fn install_handlers() {
    HANDLERS.call_once(|| {
        if let Err(e) = try_install_handlers() {
            panic!("cannot set up the handling of SIGINT and SIGTERM: {e}");
        }
    });
}

fn try_install_handlers() -> io::Result<()> {
    let (reader, writer) = UnixStream::pair()?;
    writer.set_nonblocking(true)?;
    // kept open for the life of the process: the handler writes to it
    let fd = writer.into_raw_fd();
    thread::Builder::new()
        .name("harness-signals".into())
        .spawn(move || watch(reader))?;
    for sig in [libc::SIGINT, libc::SIGTERM] {
        let byte = sig as u8;
        let action = move || {
            // SAFETY: write(2) is async-signal-safe; the buffer is a local
            // byte and the fd is never closed. A full socket drops the byte,
            // which only loses a repeat of a signal already queued.
            unsafe {
                libc::write(fd, (&raw const byte).cast(), 1);
            }
        };
        // SAFETY: the action only calls write(2), which is async-signal-safe,
        // and takes no lock and allocates nothing.
        unsafe { signal_hook_registry::register(sig, action) }?;
    }
    Ok(())
}

/// Reads signal numbers from the handler. The first starts the cleanup on a
/// thread of its own; each one after it is said, and kills any `up` still
/// running.
fn watch(mut reader: UnixStream) {
    let mut byte = [0u8; 1];
    loop {
        match reader.read(&mut byte) {
            Ok(1) => {}
            Ok(_) => return,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return,
        }
        let sig = i32::from(byte[0]);
        let first = STOPPING
            .compare_exchange(0, sig, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok();
        if first {
            eprintln!(
                "stopping on {}: taking down every machine this run brought up",
                signal_name(sig)
            );
            for r in live_records() {
                r.signal_ups(sig);
            }
            thread::spawn(move || {
                let mut failed = false;
                for r in live_records() {
                    for e in r.take_all_down(true) {
                        eprintln!("{e}");
                        failed = true;
                    }
                }
                if failed {
                    eprintln!("a machine of this run may still be up: see above");
                }
                std::process::exit(128 + sig);
            });
        } else {
            eprintln!(
                "{} again: still taking down this run's machines; a SIGKILL now leaves them up",
                signal_name(sig)
            );
            for r in live_records() {
                r.signal_ups(libc::SIGKILL);
            }
        }
    }
}
