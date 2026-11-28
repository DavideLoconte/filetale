//! Tunable options for a `TaleReader` or `TaleWriter`.
//! A CLI flag or a config file can set them together.

use std::time::Duration;

/// Zstd compression level applied to transaction payloads on write.
pub const DEFAULT_COMPRESSION_LEVEL: i32 = 6;

/// Number of transactions whose decoded commands a `DiskCache` holds.
pub const DEFAULT_CACHED_COMMANDS: usize = 128;

/// Number of replayed documents a `CheckoutCache` holds.
pub const DEFAULT_CACHED_DOCUMENTS: usize = 4;

/// Controls how a `Tale` is written and cached.
///
/// Start from [`Config::default`] and override only what you need.
///
/// # Examples
///
/// ```no_run
/// use filetale::{Config, TaleWriter};
///
/// let config = Config {
///     compression_level: 1,
///     ..Config::default()
/// };
/// let writer = TaleWriter::open_with("doc.tale", config)?;
/// # Ok::<(), filetale::TaleError>(())
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Config {
    /// Zstd level for transaction payloads on write.
    pub compression_level: i32,
    /// Transactions whose decoded commands stay in memory.
    pub cached_commands: usize,
    /// Replayed documents that stay in memory. One entry is a whole
    /// document. The default value is small.
    pub cached_documents: usize,
    /// Opens a tale file even if it has more than one hard link. The lock
    /// is found by path.
    /// Handles through different links never exclude each other.
    /// Off by default. Only checked on Unix.
    pub allow_hardlinks: bool,
    /// How long an open waits for a conflicting lock to go away before it
    /// fails with `TaleError::Locked`. `None`, the default, fails at once.
    pub lock_timeout: Option<Duration>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            compression_level: DEFAULT_COMPRESSION_LEVEL,
            cached_commands: DEFAULT_CACHED_COMMANDS,
            cached_documents: DEFAULT_CACHED_DOCUMENTS,
            allow_hardlinks: false,
            lock_timeout: None,
        }
    }
}
