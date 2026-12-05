//! The jobs of one process's build: one budget, shared by every step that
//! compiles.
//!
//! A build is given a job count (`gaia build --jobs N`). It bounds how many
//! steps run at once, and each of those steps starts a tool that runs jobs of
//! its own: a cargo, a make. Left to itself each tool runs as many jobs as
//! the machine has processors, so five components built at once on 32
//! processors ran up to 160 compilers under `--jobs 6`. Here the count is
//! the whole budget: one pool of `N` tokens, a job is a token held, and the
//! compilers running at once, over every step, are at most `N`.
//!
//! The pool is a GNU make jobserver: a fifo holding one byte per free job.
//! Make and cargo (and the rustc, cc and make they start) read it
//! themselves, when their environment names it (`MAKEFLAGS`; for a cargo
//! alone, `CARGO_MAKEFLAGS`), and take a token for each job they run beyond
//! their first. That first job needs none (a jobserver client's
//! implicit slot), so the step takes it from the pool on its tool's behalf:
//! [`Work::run`](crate::Work::run) holds one token while a tool of the pool
//! runs. With `k` such tools running, `k` tokens are held for their first
//! jobs and the other `N - k` go between them as they ask: one tool alone
//! runs `N` jobs, five run `N` between them, and a tool that ends gives its
//! tokens to the ones still running.
//!
//! A tool is given the pool as a [`Client`]: two descriptors of the fifo, of
//! its own, read and write, named to it in the form every make since 4.0
//! and every cargo reads (`--jobserver-auth=R,W`). They are its own because
//! a client may change its descriptors' mode (GNU make since 4.3 reads
//! without blocking), and a mode is shared by everything that has the same
//! open file: with descriptors of its own, a step's tool changes nothing for
//! the tool of the step beside it. A make this process starts directly, and
//! knows to be 4.4 or later, can be given the fifo by its name instead
//! ([`Pool::fifo`]).
//!
//! A tool that cannot read a jobserver (Go's compiler) is given a count
//! instead, and the step holds that many tokens while it runs
//! ([`Work::hold_jobs`](crate::Work::hold_jobs)): its first, waited for, and
//! of the rest what is free when it starts. So it runs with what the others
//! leave, and they with what it leaves.
//!
//! The process has one pool ([`set`], [`current`]). With none set, nothing
//! here does anything: a tool runs as it would alone.
//!
//! A token is lost when the tool holding it is killed. A build stops at its
//! first failed step and at a cancel, so a pool is not used after that.

use rustix::fs::{CWD, Mode, OFlags, mkfifoat};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

/// The pool of this process: set once, by the build.
static POOL: OnceLock<Result<Arc<Pool>, String>> = OnceLock::new();

/// How often a step waiting for a token looks again, and whether its run
/// was cut short.
const WAIT: Duration = Duration::from_millis(20);

/// Each fifo's own name while it has one, unique within the process.
static FIFOS: AtomicUsize = AtomicUsize::new(0);

/// A pool of jobs: a fifo with one byte for each free one.
#[derive(Debug)]
pub struct Pool {
    jobs: u32,
    /// The fifo, read and written without blocking, open across exec so
    /// every process this one starts has it at the same number.
    pipe: File,
}

/// The pool of this process, made for `jobs` jobs if there is none yet. A
/// process has one job count: a second call with another is an error.
pub fn set(jobs: u32) -> Result<Arc<Pool>, String> {
    let jobs = jobs.max(1);
    let pool = POOL.get_or_init(|| {
        Pool::new(jobs)
            .map(Arc::new)
            .map_err(|error| format!("the job pool: {error}"))
    });
    match pool {
        Ok(pool) if pool.jobs == jobs => Ok(Arc::clone(pool)),
        Ok(pool) => Err(format!(
            "the job pool has {} jobs and a build asks for {jobs}: one process has one job count",
            pool.jobs
        )),
        Err(why) => Err(why.clone()),
    }
}

/// The pool of this process, when one was set and could be made.
pub fn current() -> Option<Arc<Pool>> {
    POOL.get().and_then(|pool| pool.as_ref().ok()).cloned()
}

impl Pool {
    /// A pool of `jobs` jobs (at least one), all free.
    pub fn new(jobs: u32) -> io::Result<Self> {
        let jobs = jobs.max(1);
        let index = FIFOS.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("gaia-jobs-{}-{index}", std::process::id()));
        mkfifoat(CWD, &path, Mode::from_raw_mode(0o600)).map_err(io::Error::from)?;
        let opened = OpenOptions::new().read(true).write(true).open(&path);
        // The name goes now: the pipe lives as long as this process holds
        // it, and leaves nothing behind. A failure to remove it leaves an
        // empty fifo, so it is not an error of its own.
        let _ = std::fs::remove_file(&path);
        let mut pipe = opened?;
        pipe.write_all(&vec![b'+'; jobs as usize])?;
        rustix::fs::fcntl_setfl(&pipe, OFlags::NONBLOCK).map_err(io::Error::from)?;
        rustix::io::fcntl_setfd(&pipe, rustix::io::FdFlags::empty()).map_err(io::Error::from)?;
        Ok(Self { jobs, pipe })
    }

    /// The job count the pool was made for.
    pub fn jobs(&self) -> u32 {
        self.jobs
    }

    /// The jobs free now.
    pub fn free(&self) -> u32 {
        rustix::io::ioctl_fionread(&self.pipe)
            .ok()
            .and_then(|bytes| u32::try_from(bytes).ok())
            .unwrap_or(0)
    }

    /// The fifo by a name a process this one starts can open: its own
    /// `/proc/self` entry of the descriptor it inherits (GNU make 4.4 and
    /// later, as `--jobserver-auth=fifo:<this>`). Not this process's
    /// `/proc/<pid>` entry: a tool in a user namespace of its own may not
    /// open another process's descriptors.
    pub fn fifo(&self) -> String {
        format!("/proc/self/fd/{}", self.pipe.as_raw_fd())
    }

    /// A copy of the pool's descriptor, for reading how many jobs are free
    /// over time.
    pub fn descriptor(&self) -> io::Result<File> {
        self.pipe.try_clone()
    }

    /// One token now, if one is free.
    fn token(&self) -> bool {
        let mut byte = [0u8; 1];
        matches!((&self.pipe).read(&mut byte), Ok(1))
    }

    /// Gives `tokens` tokens back.
    fn give(&self, tokens: u32) {
        // The fifo never holds more than the pool's count, far below a
        // pipe's size, so the write takes them all.
        let _ = (&self.pipe).write_all(&vec![b'+'; tokens as usize]);
    }

    /// Waits for one token and takes it. `None` when `cancelled` says the
    /// run was cut short first.
    pub fn take(self: &Arc<Self>, cancelled: &dyn Fn() -> bool) -> Option<Held> {
        loop {
            if cancelled() {
                return None;
            }
            if self.token() {
                return Some(Held {
                    pool: Arc::clone(self),
                    tokens: 1,
                });
            }
            std::thread::sleep(WAIT);
        }
    }

    /// Descriptors of the fifo for one tool, and the pool they are of.
    pub fn client(self: &Arc<Self>) -> io::Result<Client> {
        let own = format!("/proc/self/fd/{}", self.pipe.as_raw_fd());
        // The fifo has this process's descriptor at both ends, so neither
        // open waits.
        let read = OpenOptions::new().read(true).open(&own)?;
        let write = OpenOptions::new().write(true).open(&own)?;
        for end in [&read, &write] {
            rustix::io::fcntl_setfd(end, rustix::io::FdFlags::empty()).map_err(io::Error::from)?;
        }
        Ok(Client {
            pool: Arc::clone(self),
            read,
            write,
        })
    }
}

/// Tokens taken from a pool, given back when dropped.
#[derive(Debug)]
pub struct Held {
    pool: Arc<Pool>,
    tokens: u32,
}

impl Held {
    /// How many tokens are held.
    pub fn count(&self) -> u32 {
        self.tokens
    }

    /// Takes the tokens free now, until `most` are held. Never waits.
    pub fn more(&mut self, most: u32) {
        while self.tokens < most && self.pool.token() {
            self.tokens += 1;
        }
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        self.pool.give(self.tokens);
    }
}

/// A pool as one tool is given it: the fifo's two ends, descriptors of its
/// own that the tool inherits, held until the tool that has them is done
/// with.
#[derive(Debug)]
pub struct Client {
    pool: Arc<Pool>,
    read: File,
    write: File,
}

impl Client {
    /// The jobserver as a make gives it to the makes it starts: the value
    /// of `MAKEFLAGS` for a make that is to run its jobs from the pool, and
    /// of `CARGO_MAKEFLAGS` for a cargo (which reads either).
    pub fn makeflags(&self) -> String {
        let (read, write) = (self.read.as_raw_fd(), self.write.as_raw_fd());
        format!("-j --jobserver-fds={read},{write} --jobserver-auth={read},{write}")
    }

    /// The pool the descriptors are of.
    pub fn pool(&self) -> &Arc<Pool> {
        &self.pool
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pool_gives_each_token_once_and_takes_it_back() {
        let pool = Arc::new(Pool::new(3).expect("a pool"));
        assert_eq!((pool.jobs(), pool.free()), (3, 3));
        let mut held = pool.take(&|| false).expect("a token");
        assert_eq!((held.count(), pool.free()), (1, 2));
        // What is free, up to the count asked for; then no more than is.
        held.more(2);
        assert_eq!((held.count(), pool.free()), (2, 1));
        held.more(8);
        assert_eq!((held.count(), pool.free()), (3, 0));
        // None is free: a wait ends when the run is cut short.
        let asked = std::cell::Cell::new(0);
        let cut = || {
            asked.set(asked.get() + 1);
            asked.get() > 2
        };
        assert!(pool.take(&cut).is_none());
        drop(held);
        assert_eq!(pool.free(), 3);
    }

    #[test]
    fn a_pool_of_no_jobs_has_one() {
        assert_eq!(Pool::new(0).expect("a pool").jobs(), 1);
    }

    /// A client's descriptors are the pool's fifo, and its own: a token it
    /// takes is gone from the pool, and its mode is not the pool's.
    #[test]
    fn a_client_reads_and_writes_the_pools_fifo() {
        let pool = Arc::new(Pool::new(2).expect("a pool"));
        let client = pool.client().expect("a client");
        let flags = client.makeflags();
        let (read, write) = (client.read.as_raw_fd(), client.write.as_raw_fd());
        assert_eq!(
            flags,
            format!("-j --jobserver-fds={read},{write} --jobserver-auth={read},{write}")
        );
        let mut byte = [0u8; 1];
        (&client.read).read_exact(&mut byte).expect("a token");
        assert_eq!(pool.free(), 1);
        (&client.write).write_all(&byte).expect("given back");
        assert_eq!(pool.free(), 2);
        // The tool inherits them; the pool's own stays non-blocking.
        for end in [&client.read, &client.write] {
            let flags = rustix::io::fcntl_getfd(end).expect("flags");
            assert!(!flags.contains(rustix::io::FdFlags::CLOEXEC));
        }
        let mode = rustix::fs::fcntl_getfl(&client.read).expect("mode");
        assert!(!mode.contains(OFlags::NONBLOCK));
        let mode = rustix::fs::fcntl_getfl(&pool.pipe).expect("mode");
        assert!(mode.contains(OFlags::NONBLOCK));
    }
}
