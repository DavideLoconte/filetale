//! The error type every fallible `tale` call returns.

use std::fmt;
use std::io;
use std::path::PathBuf;

use crate::transaction::TransactionId;

/// The result of any fallible `tale` operation.
pub type Result<T> = std::result::Result<T, TaleError>;

/// Every failure `tale` can report.
///
/// # Examples
///
/// ```
/// use filetale::{Tale, TaleError, TransactionId};
///
/// let tale = Tale::from_text("hello", "");
///
/// // Each failure has its own variant to match on.
/// let missing: TransactionId = "de".repeat(32).parse()?;
/// assert!(matches!(tale.checkout(missing), Err(TaleError::NotFound(_))));
/// assert!(matches!(
///     "not an id".parse::<TransactionId>(),
///     Err(TaleError::InvalidId(_))
/// ));
/// # Ok::<(), TaleError>(())
/// ```
#[derive(Debug)]
pub enum TaleError {
    /// A filesystem operation failed.
    Io {
        /// Names the operation that failed.
        context: String,
        /// The underlying I/O error.
        source: io::Error,
    },

    /// The tale holds no transaction with this id.
    NotFound(TransactionId),

    /// A checkout was asked to blame a line past the end of the document.
    LineNotFound {
        /// The requested line.
        line: usize,
        /// The number of lines in the document.
        len: usize,
    },

    /// A string that should have named a transaction was not an id.
    InvalidId(String),

    /// The caller's commands do not apply to the document at their parent.
    /// A caller mistake.
    Inconsistent {
        /// The transaction whose commands do not apply.
        id: TransactionId,
        /// Why the commands do not apply.
        reason: String,
    },

    /// A tale file is malformed. A data fault.
    Corrupt(String),

    /// Another `TaleReader` or `TaleWriter` holds a conflicting lock on this
    /// file, in this process or another.
    Locked(PathBuf),

    /// The tale file has more than one hard link, so a handle through
    /// another link would take a different lock. `Config::allow_hardlinks`
    /// opens it anyway.
    HardLinked(PathBuf),

    /// `prune` was called on the root, which would empty the tale.
    PruneRoot,
}

impl TaleError {
    /// Returns a `map_err` closure that tags an `io::Error` with the
    /// operation that failed.
    pub(crate) fn io(context: impl Into<String>) -> impl FnOnce(io::Error) -> Self {
        let context = context.into();
        move |source| TaleError::Io { context, source }
    }

    /// Creates a `Corrupt` from a message.
    pub(crate) fn corrupt(message: impl Into<String>) -> Self {
        TaleError::Corrupt(message.into())
    }
}

impl fmt::Display for TaleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TaleError::Io { context, source } => write!(f, "{context}: {source}"),
            TaleError::NotFound(id) => write!(f, "transaction {id} not found"),
            TaleError::LineNotFound { line, len } => {
                write!(f, "line {line} out of bounds, the document has {len} lines")
            }
            TaleError::InvalidId(message) => write!(f, "{message}"),
            TaleError::Inconsistent { id, reason } => {
                write!(f, "transaction {id} is inconsistent: {reason}")
            }
            TaleError::Corrupt(message) => write!(f, "{message}"),
            TaleError::Locked(path) => write!(
                f,
                "{} is locked by another reader or writer",
                path.display()
            ),
            TaleError::HardLinked(path) => write!(
                f,
                "{} has more than one hard link, and a handle through another link would not share its lock (allow_hardlinks overrides this)",
                path.display()
            ),
            TaleError::PruneRoot => write!(f, "cannot prune the root transaction"),
        }
    }
}

impl std::error::Error for TaleError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            TaleError::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}
