//! Transactions and the ids that name them.
//!
//! `Transaction` is crate-internal.
//! A caller cannot build an id that disagrees with its contents.

use std::fmt;
use std::str::FromStr;
use std::sync::{Arc, Mutex};

use crate::command::{Command, write_blob};
use crate::error::{Result, TaleError};
use crate::source::{CommandSource, DiskCache};

/// A transaction id, the 256-bit BLAKE3 hash of its parent and commands.
///
/// The full width is deliberate. An audit trail relies on this id to prove
/// which edits produced a document.
/// It must resist a deliberate search for a colliding input.
///
/// A newtype instead of `blake3::Hash`.
/// The digest algorithm remains an implementation detail.
/// The ids are ordered.
///
/// # Examples
///
/// ```
/// use filetale::{Tale, TransactionId};
///
/// let id = Tale::from_text("hello", "").root();
///
/// // Printed and parsed as 64 lowercase hex characters.
/// let hex = id.to_string();
/// assert_eq!(hex.len(), TransactionId::LEN * 2);
/// assert_eq!(hex.parse::<TransactionId>()?, id);
/// # Ok::<(), filetale::TaleError>(())
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TransactionId([u8; TransactionId::LEN]);

impl TransactionId {
    /// Number of bytes in an id, and its on-disk field width.
    pub const LEN: usize = 32;

    /// Returns the raw digest bytes.
    ///
    /// # Examples
    ///
    /// ```
    /// use filetale::{Tale, TransactionId};
    ///
    /// let id = Tale::from_text("hello", "").root();
    /// let bytes: [u8; TransactionId::LEN] = *id.as_bytes();
    ///
    /// assert_eq!(TransactionId::from(bytes), id);
    /// ```
    pub const fn as_bytes(&self) -> &[u8; Self::LEN] {
        &self.0
    }

    pub(crate) const fn from_bytes(bytes: [u8; Self::LEN]) -> Self {
        Self(bytes)
    }
}

/// Creates an id from its exact digest bytes.
impl From<[u8; TransactionId::LEN]> for TransactionId {
    fn from(bytes: [u8; TransactionId::LEN]) -> Self {
        Self(bytes)
    }
}

/// Creates an id from a byte slice, which may be the wrong length.
impl TryFrom<&[u8]> for TransactionId {
    type Error = TaleError;

    fn try_from(bytes: &[u8]) -> Result<Self> {
        let bytes: [u8; Self::LEN] = bytes.try_into().map_err(|_| {
            TaleError::InvalidId(format!(
                "invalid transaction id: expected {} bytes, got {}",
                Self::LEN,
                bytes.len()
            ))
        })?;
        Ok(Self(bytes))
    }
}

impl AsRef<[u8]> for TransactionId {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

/// Formats the id as lowercase hex, the form the CLI prints and accepts.
impl fmt::Display for TransactionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut buf = [0u8; Self::LEN * 2];
        for (i, byte) in self.0.iter().enumerate() {
            buf[i * 2] = HEX[(byte >> 4) as usize];
            buf[i * 2 + 1] = HEX[(byte & 0xf) as usize];
        }
        // The buffer holds only ASCII hex digits.
        f.write_str(std::str::from_utf8(&buf).expect("hex digits are ASCII"))
    }
}

impl FromStr for TransactionId {
    type Err = TaleError;

    /// Parses two hex digits per byte of the digest.
    ///
    /// Reads the input as bytes, so a non-ASCII character is simply not a
    /// hex digit and needs no separate check.
    fn from_str(s: &str) -> Result<Self> {
        let hex = s.as_bytes();
        if hex.len() != Self::LEN * 2 {
            return Err(TaleError::InvalidId(format!(
                "invalid transaction id {s:?}: expected {} hex characters, got {}",
                Self::LEN * 2,
                s.chars().count()
            )));
        }
        let digit = |c: u8| {
            (c as char).to_digit(16).map(|d| d as u8).ok_or_else(|| {
                TaleError::InvalidId(format!("invalid transaction id {s:?}: not hex"))
            })
        };
        let mut bytes = [0u8; Self::LEN];
        for (i, byte) in bytes.iter_mut().enumerate() {
            *byte = (digit(hex[i * 2])? << 4) | digit(hex[i * 2 + 1])?;
        }
        Ok(Self(bytes))
    }
}

/// Tags for the two shapes of a parent field, so that a root never hashes
/// the same as a child whose parent id starts with the same bytes.
const TAG_NO_PARENT: u8 = 0;
const TAG_PARENT: u8 = 1;

/// Computes the id of a transaction from its parent, message and commands.
///
/// Hashes the message behind its length prefix, then the encoding produced
/// by `Command::encode`, whose fields are all self-delimiting, so that no
/// two (message, command list) pairs yield the same bytes. A
/// collision-resistant hash is worthless over an ambiguous encoding.
pub(crate) fn compute_id(
    parent_id: &Option<TransactionId>,
    message: &str,
    commands: &[Command],
) -> TransactionId {
    let mut hasher = blake3::Hasher::new();
    match parent_id {
        Some(parent) => {
            hasher.update(&[TAG_PARENT]);
            hasher.update(parent.as_bytes());
        }
        None => {
            hasher.update(&[TAG_NO_PARENT]);
        }
    }
    let mut encoded = Vec::new();
    write_blob(&mut encoded, message);
    for command in commands {
        command.encode(&mut encoded);
    }
    hasher.update(&encoded);
    TransactionId::from_bytes(*hasher.finalize().as_bytes())
}

/// A versioned checkpoint, an ordered list of commands over its parent, with
/// a free-text message describing it, much like a git commit message.
///
/// All three fields, plus the message baked into `payload`, are fixed at
/// construction.
#[derive(Debug)]
pub(crate) struct Transaction {
    pub(crate) id: TransactionId,
    pub(crate) parent: Option<TransactionId>,
    pub(crate) payload: CommandSource,
}

impl Transaction {
    /// Creates a transaction, computing its id from parent, message and
    /// commands.
    pub(crate) fn new(
        parent: Option<TransactionId>,
        message: impl Into<Arc<str>>,
        commands: Vec<Command>,
    ) -> Self {
        let message = message.into();
        let id = compute_id(&parent, &message, &commands);
        Self {
            id,
            parent,
            payload: CommandSource::loaded(message, commands),
        }
    }

    /// Returns the transaction id.
    pub(crate) fn id(&self) -> TransactionId {
        self.id
    }

    /// Returns the parent id, or `None` for the root.
    pub(crate) fn parent(&self) -> Option<TransactionId> {
        self.parent
    }

    /// Returns the transaction commands, reading them from disk on first
    /// access. `cache` belongs to the owning tale.
    pub(crate) fn commands(&self, cache: &Mutex<DiskCache>) -> Result<Arc<[Command]>> {
        Ok(self.payload.get(cache)?.commands)
    }

    /// Returns the transaction's message, reading it from disk on first
    /// access. `cache` belongs to the owning tale.
    pub(crate) fn message(&self, cache: &Mutex<DiskCache>) -> Result<Arc<str>> {
        Ok(self.payload.get(cache)?.message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_round_trips_and_rejects_malformed_input() {
        let id = TransactionId::from_bytes([0xab; TransactionId::LEN]);
        let text = id.to_string();
        assert_eq!(text.len(), 64);
        assert_eq!(text.parse::<TransactionId>().unwrap(), id);

        assert!("abc".parse::<TransactionId>().is_err(), "too short");
        assert!("zz".repeat(32).parse::<TransactionId>().is_err(), "not hex");
        // 64 bytes but only 22 characters.
        let multibyte = format!("{}a", "\u{20ac}".repeat(21));
        assert_eq!(multibyte.len(), 64);
        assert!(multibyte.parse::<TransactionId>().is_err(), "not ascii");
        // Uppercase is the same digest.
        assert_eq!(text.to_uppercase().parse::<TransactionId>().unwrap(), id);
    }

    #[test]
    fn parent_is_distinguished_from_no_parent() {
        let commands = vec![Command::add(0, "hi")];
        let root = compute_id(&None, "", &commands);
        let child = compute_id(&Some(root), "", &commands);
        assert_ne!(root, child);
        // Same inputs, same id.
        assert_eq!(child, compute_id(&Some(root), "", &commands));
    }

    #[test]
    fn message_is_part_of_the_id() {
        let commands = vec![Command::add(0, "hi")];
        let a = compute_id(&None, "message a", &commands);
        let b = compute_id(&None, "message b", &commands);
        assert_ne!(a, b);
        assert_eq!(a, compute_id(&None, "message a", &commands));
    }

    #[test]
    fn id_matches_content_and_commands_round_trip() {
        let commands = vec![Command::add(0, "hi")];
        let tx = Transaction::new(None, "hello there", commands.clone());
        assert_eq!(tx.id(), compute_id(&None, "hello there", &commands));
        let cache = Mutex::new(DiskCache::new(1));
        assert_eq!(&*tx.commands(&cache).unwrap(), commands.as_slice());
        assert_eq!(&*tx.message(&cache).unwrap(), "hello there");
    }
}
