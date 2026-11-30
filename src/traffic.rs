use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::error::AppError;

pub(crate) const MAX_REQUESTS: usize = 5;
pub(crate) const MIN_INTERVAL_MS: u64 = 2000;
pub(crate) const WINDOW_MS: u64 = 60000;

pub(crate) trait Clock {
    fn now_ms(&self) -> Result<u64, AppError>;
    fn sleep(&self, milliseconds: u64);
}

pub(crate) struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> Result<u64, AppError> {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|value| u64::try_from(value.as_millis()).ok())
            .ok_or_else(invalid_state)
    }

    fn sleep(&self, milliseconds: u64) {
        std::thread::sleep(Duration::from_millis(milliseconds));
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct State {
    version: u8,
    starts: Vec<u64>,
}

struct Lock {
    file: Option<File>,
    path: PathBuf,
    /// Owner marker this guard wrote. The pathname alone is not proof, because
    /// the same user can rename or replace the file.
    marker: Option<String>,
    /// Exclusive guard that does not depend on the `live.lock` pathname.
    /// Renaming or replacing `live.lock` therefore cannot admit a second guard.
    exclusive: Option<Exclusive>,
}

fn busy() -> AppError {
    AppError::new(
        "live_probe_busy",
        "A live-probe lock exists or cannot be acquired.",
        "Only one probe may run. Do not automatically take over or remove a residual lock.",
    )
}

/// Kernel-held exclusivity that does not depend on the `live.lock` pathname.
///
/// The guard is an OS-level lock on a separate file handle. The lock belongs to
/// the open handle, not to the path, so renaming, unlinking or replacing
/// `live.lock` cannot admit a second live guard: the next acquisition still has
/// to take this kernel lock.
///
/// `live.guard` itself is persistent: no guard ever unlinks it. Another run may
/// already have opened that same file and locked it the moment this guard
/// unlocked, so unlinking the pathname afterwards would let a third run create
/// and lock a second inode while the second still holds the first (#58). Every
/// acquisition therefore contends for the one file. A released lock leaves an
/// empty file behind, which is not a takeover: the next run locks the same file
/// and proceeds.
struct Exclusive {
    file: File,
}

impl Exclusive {
    fn acquire(root: &Path) -> Result<Self, AppError> {
        let path = root.join("live.guard");
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(&path).map_err(|_| busy())?;
        match file.try_lock() {
            Ok(()) => Ok(Self { file }),
            Err(_) => {
                let _ = file.unlock();
                Err(busy())
            }
        }
    }
}

impl Drop for Exclusive {
    fn drop(&mut self) {
        // Release only. The pathname is never removed, so no later acquisition
        // can lock a different inode while another guard holds this one.
        let _ = self.file.unlock();
    }
}

impl Lock {
    /// True only when the pathname still contains the exact marker this guard
    /// wrote. A renamed, replaced or rewritten lock belongs to someone else.
    fn still_owned(&self) -> bool {
        let Some(marker) = self.marker.as_deref() else {
            return false;
        };
        std::fs::read_to_string(&self.path).is_ok_and(|text| text == marker)
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        // Never remove a lock this guard no longer owns. A renamed, replaced or
        // rewritten pathname belongs to someone else; leave it in place so the
        // next invocation fails closed instead of running concurrently.
        if self.still_owned() {
            let _ = std::fs::remove_file(&self.path);
        }
        drop(self.file.take());
        // Release the pathname-independent guard after the sentinel is removed.
        drop(self.exclusive.take());
    }
}

pub(crate) struct TrafficGuard<C: Clock> {
    _lock: Lock,
    root: PathBuf,
    starts: Vec<u64>,
    requests: usize,
    clock: C,
}

/// One unpredictable per-guard nonce. It is not a secret and is only used to
/// prove a pathname still contains the marker this guard wrote.
fn nonce() -> Result<String, AppError> {
    let mut bytes = [0u8; 16];
    let source = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| invalid_state())?
        .as_nanos();
    bytes.copy_from_slice(&source.to_le_bytes()[..16]);
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn invalid_state() -> AppError {
    AppError::new(
        "traffic_state_invalid",
        "Traffic state is unreadable, invalid, or the clock moved backward.",
        "Stop. Do not delete state, switch its directory, or automatically remove a lock to continue testing.",
    )
}

fn exhausted(retry_after_seconds: Option<u64>) -> AppError {
    let mut error = AppError::new(
        "traffic_budget_exhausted",
        "The bounded live-probe request budget is exhausted; this operation is incomplete.",
        "Stop this probe. Do not rerun in a loop, rotate accounts, or increase the limits to complete it.",
    );
    error.retry_after_seconds = retry_after_seconds;
    error
}

impl<C: Clock> TrafficGuard<C> {
    pub fn acquire(root: &Path, clock: C) -> Result<Self, AppError> {
        std::fs::create_dir_all(root).map_err(|_| invalid_state())?;
        // Take the pathname-independent guard before creating the sentinel, so a
        // failed acquisition never leaves a `live.lock` this guard did not take.
        let exclusive = Exclusive::acquire(root)?;
        let path = root.join("live.lock");
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let file = options.open(&path).map_err(|_| busy())?;
        // The owner marker carries an unpredictable nonce, so a replacement
        // file cannot coincidentally match and be deleted by this guard.
        let marker = format!("{} {}", std::process::id(), nonce()?);
        let mut lock = Lock {
            file: Some(file),
            path,
            marker: None,
            exclusive: Some(exclusive),
        };
        lock.file
            .as_mut()
            .unwrap()
            .write_all(marker.as_bytes())
            .and_then(|()| lock.file.as_mut().unwrap().write_all(b"\n"))
            .and_then(|()| lock.file.as_mut().unwrap().flush())
            .map_err(|_| invalid_state())?;
        lock.marker = Some(format!("{marker}\n"));

        let now = clock.now_ms()?;
        let state_path = root.join("traffic.json");
        let mut starts = match File::open(&state_path) {
            Ok(file) => {
                let mut bytes = Vec::new();
                file.take(8193)
                    .read_to_end(&mut bytes)
                    .map_err(|_| invalid_state())?;
                if bytes.len() > 8192 {
                    return Err(invalid_state());
                }
                let state: State = serde_json::from_slice(&bytes).map_err(|_| invalid_state())?;
                if state.version != 1
                    || state.starts.len() > MAX_REQUESTS
                    || state.starts.iter().any(|&start| start == 0 || start > now)
                    || state.starts.windows(2).any(|pair| pair[0] > pair[1])
                {
                    return Err(invalid_state());
                }
                state.starts
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(_) => return Err(invalid_state()),
        };
        starts.retain(|start| now - start < WINDOW_MS);
        if starts.len() >= MAX_REQUESTS {
            return Err(exhausted(Some(
                (WINDOW_MS - (now - starts[0])).div_ceil(1000),
            )));
        }
        Ok(Self {
            _lock: lock,
            root: root.to_path_buf(),
            starts,
            requests: 0,
            clock,
        })
    }

    /// Mutable ownership serializes every request. Persist the reservation before
    /// sending so failed attempts and interrupted requests also consume budget.
    pub fn reserve(&mut self) -> Result<(), AppError> {
        let mut now = self.clock.now_ms()?;
        if self.starts.last().is_some_and(|start| *start > now) {
            return Err(invalid_state());
        }
        self.starts.retain(|start| now - start < WINDOW_MS);
        if self.requests >= MAX_REQUESTS || self.starts.len() >= MAX_REQUESTS {
            return Err(exhausted(None));
        }
        if let Some(&last) = self.starts.last() {
            let deadline = last
                .checked_add(MIN_INTERVAL_MS)
                .ok_or_else(invalid_state)?;
            if now < deadline {
                self.clock.sleep(deadline - now);
                now = self.clock.now_ms()?;
                if now < deadline {
                    return Err(invalid_state());
                }
            }
        }
        self.starts.retain(|start| now - start < WINDOW_MS);
        self.starts.push(now);
        let mut temporary =
            tempfile::NamedTempFile::new_in(&self.root).map_err(|_| invalid_state())?;
        serde_json::to_writer(
            &mut temporary,
            &State {
                version: 1,
                starts: self.starts.clone(),
            },
        )
        .map_err(|_| invalid_state())?;
        temporary.flush().map_err(|_| invalid_state())?;
        temporary
            .as_file()
            .sync_all()
            .map_err(|_| invalid_state())?;
        temporary
            .persist(self.root.join("traffic.json"))
            .map_err(|_| invalid_state())?;
        self.requests += 1;
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use super::*;

    #[derive(Clone)]
    pub(crate) struct FakeClock(pub Rc<Cell<u64>>);

    impl Default for FakeClock {
        fn default() -> Self {
            Self(Rc::new(Cell::new(100000)))
        }
    }

    impl Clock for FakeClock {
        fn now_ms(&self) -> Result<u64, AppError> {
            Ok(self.0.get())
        }
        fn sleep(&self, milliseconds: u64) {
            self.0.set(self.0.get() + milliseconds);
        }
    }

    #[test]
    fn spaces_requests_and_enforces_per_run_and_cross_run_budget() {
        let root = tempfile::tempdir().unwrap();
        let clock = FakeClock::default();
        let mut guard = TrafficGuard::acquire(root.path(), clock.clone()).unwrap();
        for _ in 0..MAX_REQUESTS {
            guard.reserve().unwrap();
        }
        assert_eq!(clock.0.get(), 108000);
        assert_eq!(
            guard.reserve().unwrap_err().code,
            "traffic_budget_exhausted"
        );
        let state: State =
            serde_json::from_slice(&std::fs::read(root.path().join("traffic.json")).unwrap())
                .unwrap();
        assert!(
            state
                .starts
                .windows(2)
                .all(|pair| pair[1] - pair[0] >= MIN_INTERVAL_MS)
        );
        drop(guard);
        assert!(
            matches!(TrafficGuard::acquire(root.path(), clock.clone()), Err(error) if error.code == "traffic_budget_exhausted")
        );
        clock.0.set(161000);
        assert!(TrafficGuard::acquire(root.path(), clock).is_ok());
    }

    #[test]
    fn cannot_reset_per_run_limit_by_waiting_out_the_window() {
        let root = tempfile::tempdir().unwrap();
        let clock = FakeClock::default();
        let mut guard = TrafficGuard::acquire(root.path(), clock.clone()).unwrap();
        for _ in 0..MAX_REQUESTS {
            guard.reserve().unwrap();
            clock.0.set(clock.0.get() + WINDOW_MS);
        }
        assert_eq!(
            guard.reserve().unwrap_err().code,
            "traffic_budget_exhausted"
        );
    }

    #[test]
    fn lock_excludes_other_processes_and_is_not_taken_over() {
        let root = tempfile::tempdir().unwrap();
        let guard = TrafficGuard::acquire(root.path(), FakeClock::default()).unwrap();
        let before = std::fs::read(root.path().join("live.lock")).unwrap();
        assert!(
            matches!(TrafficGuard::acquire(root.path(), FakeClock::default()), Err(error) if error.code == "live_probe_busy")
        );
        assert_eq!(
            std::fs::read(root.path().join("live.lock")).unwrap(),
            before
        );
        drop(guard);
        assert!(!root.path().join("live.lock").exists());
    }

    #[test]
    fn a_replaced_lock_path_never_allows_concurrency_or_deletes_the_replacement() {
        let root = tempfile::tempdir().unwrap();
        let first = TrafficGuard::acquire(root.path(), FakeClock::default()).unwrap();
        let held = root.path().join("live.lock");
        // The same user renames the held pathname. On Windows the OS-level lock
        // makes that rename itself fail closed; on Unix it succeeds, and the
        // next acquisition must still not run concurrently.
        let renamed = std::fs::rename(&held, root.path().join("old.lock"));
        match renamed {
            Ok(()) => {
                let second = TrafficGuard::acquire(root.path(), FakeClock::default());
                assert!(
                    matches!(second, Err(ref error) if error.code == "live_probe_busy"),
                    "a renamed held lock must not be replaceable"
                );
                drop(second);
                let replacement = root.path().join("live.lock");
                std::fs::write(&replacement, "replacement").unwrap();
                drop(first);
                assert_eq!(
                    std::fs::read_to_string(&replacement).unwrap(),
                    "replacement",
                    "an old guard never deletes a replacement lock"
                );
            }
            Err(_) => {
                // Windows: the held handle cannot be renamed while locked. The
                // lock stays exclusive and the guard still owns the pathname.
                assert!(held.exists());
                assert!(
                    matches!(TrafficGuard::acquire(root.path(), FakeClock::default()), Err(error) if error.code == "live_probe_busy")
                );
                drop(first);
                assert!(!held.exists(), "the owning guard cleans up its own lock");
            }
        }
    }

    #[test]
    fn an_old_guard_never_removes_a_lock_it_no_longer_owns() {
        // Synthesize the replacement case without relying on rename semantics:
        // a lock whose recorded identity no longer matches the pathname must
        // not be deleted on drop, so the next invocation stays blocked.
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("live.lock");
        let exclusive = Exclusive::acquire(root.path()).unwrap();
        std::fs::write(&path, "1").unwrap();
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        let lock = Lock {
            file: Some(file),
            path: path.clone(),
            marker: Some("synthetic-owner\n".to_owned()),
            exclusive: Some(exclusive),
        };
        std::fs::write(&path, "2").unwrap();
        drop(lock);
        assert!(
            path.exists(),
            "a replaced lock is not the old guard's to delete"
        );

        // An unchanged pathname is still cleaned up.
        std::fs::write(
            &path,
            "synthetic-owner
",
        )
        .unwrap();
        let exclusive = Exclusive::acquire(root.path()).unwrap();
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        let lock = Lock {
            file: Some(file),
            path: path.clone(),
            marker: Some("synthetic-owner\n".to_owned()),
            exclusive: Some(exclusive),
        };
        drop(lock);
        assert!(!path.exists());
    }

    #[test]
    fn corrupt_future_and_oversized_state_fail_without_reset() {
        for bytes in [
            b"not-json".to_vec(),
            br#"{"version":1,"starts":[200000]}"#.to_vec(),
            vec![b' '; 8193],
        ] {
            let root = tempfile::tempdir().unwrap();
            std::fs::write(root.path().join("traffic.json"), &bytes).unwrap();
            assert!(
                matches!(TrafficGuard::acquire(root.path(), FakeClock::default()), Err(error) if error.code == "traffic_state_invalid")
            );
            assert_eq!(
                std::fs::read(root.path().join("traffic.json")).unwrap(),
                bytes
            );
            assert!(!root.path().join("live.lock").exists());
        }
    }

    #[test]
    fn backward_clock_stops_before_new_reservation() {
        let root = tempfile::tempdir().unwrap();
        let clock = FakeClock::default();
        let mut guard = TrafficGuard::acquire(root.path(), clock.clone()).unwrap();
        guard.reserve().unwrap();
        clock.0.set(99999);
        assert_eq!(guard.reserve().unwrap_err().code, "traffic_state_invalid");
    }

    #[test]
    fn separate_invocations_share_minimum_spacing() {
        let root = tempfile::tempdir().unwrap();
        let clock = FakeClock::default();
        {
            let mut guard = TrafficGuard::acquire(root.path(), clock.clone()).unwrap();
            guard.reserve().unwrap();
        }
        let mut guard = TrafficGuard::acquire(root.path(), clock.clone()).unwrap();
        guard.reserve().unwrap();
        assert_eq!(clock.0.get(), 102000);
    }

    #[test]
    fn guard_teardown_never_admits_a_second_guard() {
        // #58 (b): the old drop unlocked and then unlinked `live.guard`. A run
        // that locked the file between those steps was joined by a third run
        // locking a new inode. Emulate that window step by step.
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("live.guard");
        let old = Exclusive::acquire(root.path()).unwrap();
        old.file.unlock().unwrap(); // the moment a departing guard unlocks
        let next = Exclusive::acquire(root.path()).unwrap();
        drop(old); // the rest of the teardown
        assert!(
            path.exists(),
            "a departing guard must not unlink live.guard"
        );
        assert!(
            matches!(Exclusive::acquire(root.path()), Err(error) if error.code == "live_probe_busy"),
            "a third run must contend for the file the second run holds"
        );
        drop(next);
        assert!(path.exists());
        let later = Exclusive::acquire(root.path()).unwrap();
        drop(later);
    }

    #[test]
    fn ordinary_acquire_and_drop_cycles_never_overlap() {
        // #58 (a): four contenders cycling for a while never observe two live
        // guards at once.
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let root = Arc::new(tempfile::tempdir().unwrap());
        let overlaps = Arc::new(AtomicUsize::new(0));
        let acquired = Arc::new(AtomicUsize::new(0));
        let mut handles = Vec::new();
        for _ in 0..4 {
            let root = Arc::clone(&root);
            let overlaps = Arc::clone(&overlaps);
            let acquired = Arc::clone(&acquired);
            handles.push(std::thread::spawn(move || {
                let marker = root.path().join("in-use");
                let deadline = std::time::Instant::now() + std::time::Duration::from_millis(1500);
                while std::time::Instant::now() < deadline {
                    let Ok(guard) = Exclusive::acquire(root.path()) else {
                        continue;
                    };
                    acquired.fetch_add(1, Ordering::SeqCst);
                    // Finding the marker already present means a second guard.
                    if OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(&marker)
                        .is_err()
                    {
                        overlaps.fetch_add(1, Ordering::SeqCst);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(1));
                    let _ = std::fs::remove_file(&marker);
                    drop(guard);
                }
            }));
        }
        for handle in handles {
            handle.join().unwrap();
        }
        assert!(acquired.load(Ordering::SeqCst) > 0);
        assert_eq!(
            overlaps.load(Ordering::SeqCst),
            0,
            "two live guards overlapped"
        );
    }
}
