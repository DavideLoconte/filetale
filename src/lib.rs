//! # Tale
//!
//! A version history tree with point-in-time checkouts.
//!
//! ## Quick Start
//!
//! ```
//! use filetale::{Command, Tale};
//!
//! // A transaction id is computed from its parent, message, and commands.
//! // `new` and `add` validate commands at construction.
//! let tale = Tale::new(vec![Command::add(0, "hello")], "seed the document")?;
//! assert_eq!(&*tale.message(tale.root())?, "seed the document");
//!
//! // A checkout is a snapshot, and copies nothing.
//! assert_eq!(tale.checkout(tale.root())?.lines(), ["hello"]);
//!
//! // A tale can also start from plain text or from nothing.
//! // Equal inputs produce the same id:
//! assert_eq!(Tale::from_text("hello", "seed the document").root(), tale.root());
//! assert!(Tale::empty("").checkout(Tale::empty("").root())?.is_empty());
//! # Ok::<(), filetale::TaleError>(())
//! ```
//!
//! Most edits start from the new text instead of commands.
//! [`Tale::commit`] diffs it against the parent for you:
//!
//! ```
//! # use filetale::{Tale, TransactionId};
//! let mut tale = Tale::from_text("hello\nworld", "");
//! let next = tale.commit(tale.root(), "hello\nthere\nworld", "")?;
//! assert_eq!(tale.checkout(next)?.lines(), ["hello", "there", "world"]);
//!
//! // Parse ids from text or bytes before passing them to the library.
//! let hex = next.to_string();
//! let parsed: TransactionId = hex.parse()?;
//! assert_eq!(tale.checkout(parsed)?.lines(), tale.checkout(next)?.lines());
//! # Ok::<(), filetale::TaleError>(())
//! ```
//!
//! - Transactions form a tree. Each has one parent, and the root has none
//! - Commands, `Add`, `Del` and `Upd`, transform the document
//! - A caller never builds or sees a `Transaction`. `new` and `add` take a
//!   command list and a message and return an id. The whole public surface
//!   is to create a tale with `new`, `from_text` or `empty`, record an edit
//!   with `add` or `commit`, drop a branch with `prune`, read a version back
//!   with `checkout`, walk the tree with `root`, `parent`, `children`,
//!   `heads`, `ids`, `commands` and `transaction_count`, and check for
//!   corruption with `verify`
//! - Every transaction carries a free-text message, much like a git commit
//!   message, given at construction and read back with `message`. Empty if
//!   none was given
//! - An id is a [`TransactionId`], the 256-bit BLAKE3 hash of a
//!   transaction's parent, message and commands, printed and parsed as 64
//!   lowercase hex characters. The full width lets an audit trail survive a
//!   deliberate search for a colliding input. Every id-taking method takes a
//!   [`TransactionId`]; parsing hex or bytes into one is the caller's job
//! - Committed data comes back as snapshots. [`Checkout`] and
//!   [`Commands`] deref to `[String]` and `[Command]`, share memory, and
//!   stay unchanged through later edits. [`LineHistory`] owns one line's ids
//! - Text is split into lines on `'\n'` alone. A `'\r'` and a trailing
//!   newline survive, and [`Checkout::text`] gives the text back
//! - `Tale` is an in-memory tree. A file is opened through [`TaleWriter`],
//!   which holds an exclusive lock and persists edits with `save` or
//!   `compact`, or through [`TaleReader`], which holds a shared one. Both
//!   deref to `Tale` for queries and keep their lock until dropped
//! - Everything that can fail returns [`TaleError`], which implements
//!   `std::error::Error`. It works with `anyhow`, `Box<dyn Error>` and
//!   any caller-defined error enum
//!
//! See [`architecture`] for the module map, data flows, file format, and
//! refactoring invariants.

#![deny(missing_docs)]

mod checkout;
mod command;
mod config;
mod deserialize;
mod diff;
mod error;
mod serialize;
mod source;
mod store;
mod tale;
mod transaction;

pub use checkout::{Checkout, LineHistory};
pub use command::{Command, Commands};
pub use config::{
    Config, DEFAULT_CACHED_COMMANDS, DEFAULT_CACHED_DOCUMENTS, DEFAULT_COMPRESSION_LEVEL,
};
pub use error::{Result, TaleError};
pub use store::{TaleReader, TaleWriter};
pub use tale::Tale;
pub use transaction::TransactionId;

/// Architecture and refactoring guide for the crate.
///
/// The full guide is maintained in `docs/ARCHITECTURE.md` and included here
/// so it is available in the generated Rust documentation.
#[doc = include_str!("../docs/ARCHITECTURE.md")]
pub mod architecture {}

// These tests need `pub(crate)` access, to build malformed transactions or
// to inspect `CommandSource::OnDisk`. Tests that only need the public API
// live in `tests/tale.rs`, compiled as its own crate like a real consumer.
#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::*;
    use crate::config::Config;
    use crate::source::CommandSource;
    use crate::store::with_suffix;
    use crate::transaction::Transaction;
    use crate::transaction::TransactionId;

    // Hand-built ids, for transaction lists `Transaction::new` would never
    // produce, such as a cycle or a dangling parent.
    fn id(byte: u8) -> TransactionId {
        TransactionId::from_bytes([byte; 32])
    }

    fn loaded(id: TransactionId, parent: Option<TransactionId>) -> Transaction {
        Transaction {
            id,
            parent,
            payload: CommandSource::loaded("", Vec::new()),
        }
    }

    /// A per-test file under the temp dir, clear of any earlier run.
    fn temp_path(name: &str) -> PathBuf {
        let path =
            std::env::temp_dir().join(format!("tale_test_{name}_{}.tale", std::process::id()));
        cleanup(&path);
        path
    }

    /// Removes a tale file and the lock file beside it, if present.
    fn cleanup(path: &Path) {
        let _ = std::fs::remove_file(path);
        let _ = std::fs::remove_file(with_suffix(path, ".lock"));
    }

    /// The payload offset of a transaction, which must be on disk.
    fn offset(tale: &Tale, id: TransactionId) -> u64 {
        match tale.get(id).unwrap().payload {
            CommandSource::OnDisk { offset, .. } => offset,
            _ => panic!("expected transaction {id} to be on disk"),
        }
    }

    #[test]
    fn test_from_transactions_rejects_cycle() {
        // A cycle between 1 and 2, disconnected from the root. Rejected at
        // load, before it can hang a later walk.
        let transactions = vec![
            loaded(id(0), None),
            loaded(id(1), Some(id(2))),
            loaded(id(2), Some(id(1))),
        ];
        assert!(Tale::from_transactions(id(0), transactions, Config::default()).is_err());
    }

    #[test]
    fn test_from_transactions_rejects_dangling_parent() {
        // The parent of the second transaction was never loaded.
        let transactions = vec![loaded(id(0), None), loaded(id(1), Some(id(99)))];
        assert!(Tale::from_transactions(id(0), transactions, Config::default()).is_err());
    }

    #[test]
    fn test_from_transactions_rejects_disconnected_subtree() {
        // A valid chain from 1 to 2, hanging off no root.
        let transactions = vec![
            loaded(id(0), None),
            loaded(id(1), None),
            loaded(id(2), Some(id(1))),
        ];
        assert!(Tale::from_transactions(id(0), transactions, Config::default()).is_err());
    }

    #[test]
    fn test_open_keeps_commands_on_disk() {
        // Opening reads only the metadata block.
        // Commands stay on-disk references. `CommandSource` has no public accessor.
        // only checkable from inside the crate.
        let mut tale = Tale::new(vec![Command::add(0, "line1")], "").unwrap();
        let root_id = tale.root();
        let tx2_id = tale
            .add(root_id, vec![Command::add(1, "line2")], "")
            .unwrap();

        let path = temp_path("ondisk");
        drop(TaleWriter::create(&path, tale).unwrap());

        let reader = TaleReader::open(&path).unwrap();
        offset(&reader, root_id);
        offset(&reader, tx2_id);

        drop(reader);
        cleanup(&path);
    }

    #[test]
    fn test_save_leaves_existing_records_where_they_are() {
        let tale = Tale::new(vec![Command::add(0, "line1")], "").unwrap();
        let root_id = tale.root();

        let path = temp_path("append");
        let mut writer = TaleWriter::create(&path, tale).unwrap();
        let root_offset = offset(&writer, root_id);

        writer
            .add(root_id, vec![Command::add(1, "line2")], "")
            .unwrap();
        writer.save().unwrap();
        drop(writer);

        let reader = TaleReader::open(&path).unwrap();
        assert_eq!(offset(&reader, root_id), root_offset);

        drop(reader);
        cleanup(&path);
    }

    #[test]
    fn test_save_relocates_new_transactions_so_the_next_save_skips_them() {
        let tale = Tale::new(vec![Command::add(0, "line1")], "").unwrap();
        let root_id = tale.root();

        let path = temp_path("relocate");
        let mut writer = TaleWriter::create(&path, tale).unwrap();

        let tx2_id = writer
            .add(root_id, vec![Command::add(1, "line2")], "")
            .unwrap();
        writer.save().unwrap();
        let first = offset(&writer, tx2_id);

        writer
            .add(tx2_id, vec![Command::add(2, "line3")], "")
            .unwrap();
        writer.save().unwrap();
        assert_eq!(offset(&writer, tx2_id), first);

        drop(writer);
        cleanup(&path);
    }

    #[test]
    fn test_create_leaves_every_transaction_on_disk_in_the_new_file() {
        let mut tale = Tale::from_text("line1", "");
        let root_id = tale.root();
        let tx2_id = tale
            .add(root_id, vec![Command::add(1, "line2")], "")
            .unwrap();

        let path = temp_path("create_by_value");
        let writer = TaleWriter::create(&path, tale).unwrap();
        offset(&writer, root_id);
        offset(&writer, tx2_id);
        assert!(writer.verify().is_empty());
        assert_eq!(writer.checkout(tx2_id).unwrap().text(), "line1\nline2");

        drop(writer);
        cleanup(&path);
    }
}
