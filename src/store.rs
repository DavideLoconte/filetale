//! `TaleReader` and `TaleWriter`, the locked handles on a tale file.
//!
//! The lock is taken on a sidecar file, `<path>.lock`, never on the tale
//! file itself. `compact` renames a fresh file over the tale, which would
//! strand a lock held on the tale file on the replaced one, and Windows
//! locks are mandatory. They would also block the tale file's own reads.
//! The sidecar is never removed, since deleting it while another handle
//! waits on it would let two holders in.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use crate::checkout::CheckoutCache;
use crate::command::Command;
use crate::config::Config;
use crate::deserialize::load;
use crate::error::{Result, TaleError};
use crate::serialize::{append, relocate, replace};
use crate::source::DiskCache;
use crate::tale::Tale;
use crate::transaction::TransactionId;

/// A tale file opened for reading, under a shared lock held until drop.
///
/// Any number of readers can hold one file at once, in this process or
/// others, but never alongside a `TaleWriter`. Derefs to `Tale` for every
/// query.
///
/// The lock is a sidecar file, `<path>.lock`, created beside the tale file
/// on first open. It is never removed, even after every handle closes.
///
/// # Examples
///
/// ```no_run
/// use filetale::TaleReader;
///
/// let reader = TaleReader::open("doc.tale")?;
/// for head in reader.heads() {
///     println!("{head}: {:?}", reader.checkout(head)?.lines());
/// }
/// # Ok::<(), filetale::TaleError>(())
/// ```
pub struct TaleReader {
    tale: Tale,
    _lock: File,
}

impl TaleReader {
    /// Opens an existing tale file for reading.
    ///
    /// Fails with `TaleError::Locked` if a `TaleWriter` holds it.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_with(path, Config::default())
    }

    /// Opens an existing tale file for reading, with overridden cache sizes.
    /// A reader never writes.
    /// `compression_level` is ignored.
    pub fn open_with(path: impl AsRef<Path>, config: Config) -> Result<Self> {
        let path = resolve(path.as_ref())?;
        let lock = lock(&path, false, config.lock_timeout)?;
        check_links(&path, config)?;
        Ok(Self {
            tale: load(&path, config)?,
            _lock: lock,
        })
    }
}

impl Deref for TaleReader {
    type Target = Tale;

    fn deref(&self) -> &Tale {
        &self.tale
    }
}

/// A tale file opened for writing, under an exclusive lock held until drop.
///
/// While it is open, no other `TaleWriter` or `TaleReader` can open the
/// file, in this process or any other. Derefs to `Tale` for every query.
/// Edits go through its own `add`, `commit` and `prune`, and reach the file
/// on `save` or `compact`.
///
/// The lock is a sidecar file, `<path>.lock`, created beside the tale file
/// on first open. It is never removed, even after every handle closes.
///
/// # Examples
///
/// ```no_run
/// use filetale::{Tale, TaleWriter};
///
/// let mut writer = TaleWriter::create("doc.tale", Tale::from_text("hello", ""))?;
/// let next = writer.commit(writer.root(), "hello\nworld", "")?;
/// writer.save()?;
/// drop(writer); // releases the lock
///
/// let writer = TaleWriter::open("doc.tale")?;
/// assert_eq!(writer.checkout(next)?.lines(), ["hello", "world"]);
/// # Ok::<(), filetale::TaleError>(())
/// ```
pub struct TaleWriter {
    tale: Tale,
    path: PathBuf,
    compression_level: i32,
    _lock: File,
}

impl TaleWriter {
    /// Opens an existing tale file for writing.
    ///
    /// Fails with `TaleError::Locked` if any reader or writer holds it.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_with(path, Config::default())
    }

    /// Opens an existing tale file for writing, with overridden settings.
    pub fn open_with(path: impl AsRef<Path>, config: Config) -> Result<Self> {
        let path = resolve(path.as_ref())?;
        let lock = lock(&path, true, config.lock_timeout)?;
        check_links(&path, config)?;
        Ok(Self {
            tale: load(&path, config)?,
            path,
            compression_level: config.compression_level,
            _lock: lock,
        })
    }

    /// Writes `tale` to `path`, replacing any file already there, and opens
    /// the result for writing, carrying on with `tale` itself.
    ///
    /// The file is written in full beside `path` and renamed over it.
    /// A crash leaves either the old file or the new one.
    /// Nothing is read back.
    /// Fails with `TaleError::Locked` if any reader or writer holds `path`.
    pub fn create(path: impl AsRef<Path>, tale: Tale) -> Result<Self> {
        Self::create_with(path, tale, Config::default())
    }

    /// `create` with overridden settings.
    pub fn create_with(path: impl AsRef<Path>, mut tale: Tale, config: Config) -> Result<Self> {
        let path = resolve_new(path.as_ref())?;
        let lock = lock(&path, true, config.lock_timeout)?;
        check_links(&path, config)?;
        let relocations = replace(&path, &tale, config.compression_level)?;
        relocate(&mut tale, &path, relocations);
        // A tale built in memory has default cache sizes.
        // It takes the
        // config's here. The caches refill on demand.
        tale.disk_cache = Mutex::new(DiskCache::new(config.cached_commands));
        tale.checkout_cache = Mutex::new(CheckoutCache::new(config.cached_documents));
        Ok(Self {
            tale,
            path,
            compression_level: config.compression_level,
            _lock: lock,
        })
    }

    /// `Tale::add`, in memory until the next `save`.
    pub fn add(
        &mut self,
        parent: TransactionId,
        commands: Vec<Command>,
        message: impl Into<String>,
    ) -> Result<TransactionId> {
        self.tale.add(parent, commands, message)
    }

    /// `Tale::commit`, in memory until the next `save`.
    pub fn commit(
        &mut self,
        parent: TransactionId,
        text: &str,
        message: impl Into<String>,
    ) -> Result<TransactionId> {
        self.tale.commit(parent, text, message)
    }

    /// `Tale::prune`, in memory until the next `compact`. A `save` persists
    /// it too, but leaves the pruned records on disk.
    pub fn prune(&mut self, id: TransactionId) -> Result<()> {
        self.tale.prune(id)
    }

    /// Appends every transaction the file does not hold yet, without
    /// rewriting anything already there.
    ///
    /// Does not reclaim the space a `prune` left behind. Use `compact` for
    /// that.
    pub fn save(&mut self) -> Result<()> {
        append(&self.path, &mut self.tale, self.compression_level)
    }

    /// Rewrites the file from scratch, to reclaim the space a `prune` left
    /// behind.
    ///
    /// Written in full beside the file and renamed over it.
    /// A crash
    /// leaves either the old file or the new one.
    pub fn compact(&mut self) -> Result<()> {
        let relocations = replace(&self.path, &self.tale, self.compression_level)?;
        relocate(&mut self.tale, &self.path, relocations);
        Ok(())
    }
}

impl Deref for TaleWriter {
    type Target = Tale;

    fn deref(&self) -> &Tale {
        &self.tale
    }
}

/// Takes a shared or exclusive lock on the sidecar lock file of `path`, and
/// returns the handle that holds it.
///
/// Without a timeout it fails at once. With one it retries until the
/// timeout runs out, then fails. Either way a second open on the same
/// thread reports `Locked` instead of deadlocking.
fn lock(path: &Path, exclusive: bool, timeout: Option<Duration>) -> Result<File> {
    let lock_path = with_suffix(path, ".lock");
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(TaleError::io(format!(
            "failed to open {}",
            lock_path.display()
        )))?;
    // This lock polls instead of queueing.
    // It is not fair, and a steady
    // stream of readers can still keep a waiting writer out. A lock queue is
    // the upgrade if that shows up.
    // `Some(None)` is a timeout too long to add to now, which waits forever.
    let deadline = timeout.map(|t| Instant::now().checked_add(t));
    let mut pause = Duration::from_millis(1);
    loop {
        let taken = if exclusive {
            file.try_lock()
        } else {
            file.try_lock_shared()
        };
        match taken {
            Ok(()) => return Ok(file),
            Err(TryLockError::WouldBlock) => {
                let remaining = match deadline {
                    None => None,
                    Some(None) => Some(MAX_LOCK_PAUSE),
                    Some(Some(deadline)) => deadline
                        .checked_duration_since(Instant::now())
                        .filter(|left| !left.is_zero()),
                };
                let Some(remaining) = remaining else {
                    return Err(TaleError::Locked(path.to_path_buf()));
                };
                thread::sleep(pause.min(remaining));
                pause = (pause * 2).min(MAX_LOCK_PAUSE);
            }
            Err(TryLockError::Error(e)) => {
                return Err(TaleError::io(format!(
                    "failed to lock {}",
                    lock_path.display()
                ))(e));
            }
        }
    }
}

/// The longest sleep between two attempts at a lock.
const MAX_LOCK_PAUSE: Duration = Duration::from_millis(50);

/// Refuses a tale file with more than one hard link, unless `config` allows
/// it.
///
/// Each name for the file gets its own lock file.
/// Writers through two
/// links would both get in. A path with nothing there yet, as for `create`,
/// has no links to count.
#[cfg(unix)]
fn check_links(path: &Path, config: Config) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    if config.allow_hardlinks {
        return Ok(());
    }
    match fs::metadata(path) {
        Ok(meta) if meta.nlink() > 1 => Err(TaleError::HardLinked(path.to_path_buf())),
        _ => Ok(()),
    }
}

// The standard library cannot count links on Windows yet.
// Hardlinks go unchecked there until `number_of_links` stabilises.
#[cfg(not(unix))]
fn check_links(_: &Path, _: Config) -> Result<()> {
    Ok(())
}

/// Returns `path` with `suffix` appended to its file name.
/// `doc.tale`
/// and `.lock` give `doc.tale.lock`.
pub(crate) fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

/// Resolves an existing file's path through any symlinks.
/// Every
/// path to one file shares one lock file.
fn resolve(path: &Path) -> Result<PathBuf> {
    fs::canonicalize(path).map_err(TaleError::io(format!("failed to open {}", path.display())))
}

/// `resolve` for a file that may not exist yet, through its directory.
fn resolve_new(path: &Path) -> Result<PathBuf> {
    if path.exists() {
        return resolve(path);
    }
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(TaleError::io(format!(
            "failed to create {}",
            path.display()
        ))(io::ErrorKind::InvalidInput.into()));
    };
    let dir = if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    };
    Ok(resolve(dir)?.join(name))
}
