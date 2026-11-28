//! Document reconstruction at a transaction, and per-line history.
//!
//! Command semantics:
//!
//! - `Add` inserts one line at a position and shifts the rest down. The
//!   position has to land in the document, `0..=len`, where `len` appends
//! - `Del` removes lines from a position and shifts the rest up
//! - `Upd` rewrites part of one line, leaving every other line alone
//!
//! `Add` and `Upd` reject a `'\n'` in `text`. Both touch exactly one line,
//! Multi-line text needs one `Add` per line.
//!
//! `checkout` and `blame` share `Tale::replay`, which memoizes its result in
//! the owning tale's `CheckoutCache`.

use std::collections::{HashMap, VecDeque};
use std::ops::Deref;
use std::sync::Arc;

use crate::command::Command;
use crate::error::{Result, TaleError};
use crate::tale::Tale;
use crate::transaction::TransactionId;

/// A replayed document and its per-line origin history, where `origins[i]`
/// describes `document[i]`.
pub(crate) type ReplayData = (Vec<String>, Vec<Vec<TransactionId>>);

/// A shared handle on a `ReplayData`.
/// Cache hits are O(1).
pub(crate) type Replay = Arc<ReplayData>;

/// A bounded cache of replayed documents, keyed by transaction id.
///
/// Owned by a single `Tale`, with its capacity fixed at construction. The
/// default is small because one entry holds a whole document. A single slot
/// makes a chain of `add` and `checkout` calls cheap, and a few slots keep a
/// parent alive while edits branch off it.
pub(crate) struct CheckoutCache {
    entries: HashMap<TransactionId, Replay>,
    /// Insertion order, oldest first. Eviction is FIFO. With a
    /// handful of slots this decides whether a fan-out parent survives its
    /// children.
    order: VecDeque<TransactionId>,
    max_keys: usize,
}

impl CheckoutCache {
    pub(crate) fn new(max_keys: usize) -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            max_keys,
        }
    }

    /// Returns the cached replay for a transaction, as a cheap `Arc` clone.
    /// The entry stays, in case the same id is requested again.
    fn get(&self, id: TransactionId) -> Option<Replay> {
        self.entries.get(&id).cloned()
    }

    /// Removes the cached replay for a transaction and returns it.
    ///
    /// Only `Tale::add` uses this, to reclaim the `ReplayData` through
    /// `Arc::try_unwrap` instead of cloning it.
    pub(crate) fn take(&mut self, id: TransactionId) -> Option<Replay> {
        self.order.retain(|k| *k != id);
        self.entries.remove(&id)
    }

    /// Caches a replay for a transaction, evicting the oldest entry when the
    /// cache is full.
    pub(crate) fn insert(&mut self, id: TransactionId, replay: Replay) {
        if self.entries.insert(id, replay).is_some() {
            return;
        }
        self.order.push_back(id);
        if self.entries.len() > self.max_keys
            && let Some(victim) = self.order.pop_front()
        {
            self.entries.remove(&victim);
        }
    }
}

/// A read-only view of the document at one transaction, as returned by
/// [`Tale::checkout`].
///
/// A snapshot holding a refcount on replayed state.
/// It stays valid after the tale or reader is dropped.
/// Derefs to `[String]`; `to_vec` yields an owned copy.
///
/// # Examples
///
/// ```
/// use filetale::Tale;
///
/// let tale = Tale::from_text("hello\nworld", "");
/// let doc = tale.checkout(tale.root())?;
///
/// assert_eq!(doc.lines(), ["hello", "world"]);
/// assert_eq!(doc.blame(0).unwrap().created_by, tale.root());
///
/// // The deref makes slice methods work, and `to_vec` takes a copy.
/// assert_eq!(doc.first().unwrap(), "hello");
/// let owned: Vec<String> = doc.to_vec();
/// # Ok::<(), filetale::TaleError>(())
/// ```
///
/// A checkout held across an edit keeps the version it was taken at:
///
/// ```
/// # use filetale::{Command, Tale};
/// let mut tale = Tale::from_text("hello", "");
/// let before = tale.checkout(tale.root())?;
/// let next = tale.add(tale.root(), vec![Command::add(1, "world")], "")?;
/// assert_eq!(before.lines(), ["hello"]);
/// assert_eq!(tale.checkout(next)?.lines(), ["hello", "world"]);
/// # Ok::<(), filetale::TaleError>(())
/// ```
///
/// A write through one doesn't compile:
///
/// ```compile_fail
/// # use filetale::Tale;
/// let tale = Tale::from_text("hello", "");
/// let mut doc = tale.checkout(tale.root()).unwrap();
/// doc[0] = "goodbye".to_string();
/// ```
///
/// [`Tale::checkout`]: crate::Tale::checkout
pub struct Checkout {
    replay: Replay,
}

impl Checkout {
    pub(crate) fn new(replay: Replay) -> Self {
        Self { replay }
    }

    /// Returns the document, one entry per line.
    ///
    /// # Examples
    ///
    /// ```
    /// use filetale::Tale;
    ///
    /// let tale = Tale::from_text("hello\nworld", "");
    /// let doc = tale.checkout(tale.root())?;
    ///
    /// assert_eq!(doc.lines(), ["hello", "world"]);
    /// // A checkout derefs to `[String]`, so slice methods work directly.
    /// assert_eq!(doc.len(), 2);
    /// # Ok::<(), filetale::TaleError>(())
    /// ```
    pub fn lines(&self) -> &[String] {
        &self.replay.0
    }

    /// Returns the document as text, its lines joined with `'\n'`.
    ///
    /// The inverse of how `Tale::from_text` and `Tale::commit` split text,
    /// so a document recorded from text comes back byte for byte.
    ///
    /// # Examples
    ///
    /// ```
    /// use filetale::Tale;
    ///
    /// let text = "hello\r\nworld\n";
    /// let tale = Tale::from_text(text, "");
    /// assert_eq!(tale.checkout(tale.root())?.text(), text);
    /// # Ok::<(), filetale::TaleError>(())
    /// ```
    pub fn text(&self) -> String {
        self.lines().join("\n")
    }

    /// Returns the history of a line, or `TaleError::LineNotFound` if the
    /// document has no such line.
    ///
    /// Owns its ids. A single line's history is small, and an untouched
    /// line's is empty, which allocates nothing.
    ///
    /// # Examples
    ///
    /// ```
    /// use filetale::{Command, Tale, TaleError};
    ///
    /// let mut tale = Tale::from_text("hello", "");
    /// let root = tale.root();
    /// let next = tale.add(root, vec![Command::upd(0, 0, 5, "howdy")], "")?;
    ///
    /// let doc = tale.checkout(next)?;
    /// let history = doc.blame(0)?;
    /// assert_eq!(history.created_by, root);
    /// assert_eq!(history.updated_by, [next]);
    ///
    /// // A line the document does not have.
    /// assert!(matches!(
    ///     doc.blame(99),
    ///     Err(TaleError::LineNotFound { line: 99, len: 1 })
    /// ));
    /// # Ok::<(), filetale::TaleError>(())
    /// ```
    pub fn blame(&self, line: usize) -> Result<LineHistory> {
        let origins = self.replay.1.get(line).ok_or(TaleError::LineNotFound {
            line,
            len: self.replay.1.len(),
        })?;
        // Every recorded line has at least one origin, its creator.
        let (created_by, updated_by) = origins.split_first().expect("line has no origin");
        Ok(LineHistory {
            created_by: *created_by,
            // One allocation per updated line. Borrow through an
            // Arc-owning handle if a line ever collects enough edits to
            // matter.
            updated_by: updated_by.to_vec(),
        })
    }
}

impl Deref for Checkout {
    type Target = [String];

    fn deref(&self) -> &[String] {
        self.lines()
    }
}

impl std::fmt::Debug for Checkout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.lines().fmt(f)
    }
}

/// The transactions responsible for one document line, as returned by
/// [`Checkout::blame`].
///
/// Owns its ids and has no lifetime.
/// It can outlive, be stored, or be sent independently of the checkout.
///
/// # Examples
///
/// ```
/// use filetale::{LineHistory, Tale};
///
/// let tale = Tale::from_text("hello", "");
/// // The history outlives the checkout it came from.
/// let history: LineHistory = tale.checkout(tale.root())?.blame(0).unwrap();
///
/// assert_eq!(history.created_by, tale.root());
/// assert!(history.updated_by.is_empty());
/// # Ok::<(), filetale::TaleError>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineHistory {
    /// The transaction whose `Add` placed this line in the document.
    pub created_by: TransactionId,
    /// Every transaction that has since modified this line with `Upd`, oldest
    /// first. A transaction appears at most once.
    pub updated_by: Vec<TransactionId>,
}

impl Tale {
    /// Returns the document at a transaction, replayed from the root.
    ///
    /// The returned [`Checkout`] is a snapshot.
    /// It stays unchanged through later edits.
    /// `blame` uses the same replay as the document text.
    ///
    /// # Examples
    ///
    /// ```
    /// use filetale::Tale;
    ///
    /// let mut tale = Tale::from_text("hello", "");
    /// let next = tale.commit(tale.root(), "hello\nworld", "")?;
    ///
    /// assert_eq!(tale.checkout(next)?.lines(), ["hello", "world"]);
    /// assert_eq!(tale.checkout(tale.root())?.lines(), ["hello"]);
    /// # Ok::<(), filetale::TaleError>(())
    /// ```
    pub fn checkout(&self, id: TransactionId) -> Result<Checkout> {
        Ok(Checkout::new(self.replay(id)?))
    }

    /// Replays every command from the root to a transaction, in order, and
    /// returns the document with its per-line origins.
    ///
    /// Checks the checkout cache first. A hit skips the walk, which is what
    /// keeps a chain of `add` calls from re-walking the full history.
    pub(crate) fn replay(&self, transaction_id: TransactionId) -> Result<Replay> {
        if self.get(transaction_id).is_none() {
            return Err(TaleError::NotFound(transaction_id));
        }

        if let Some(hit) = self.checkout_cache.lock().unwrap().get(transaction_id) {
            return Ok(hit);
        }

        // Collect the transactions to replay, root last. A missing parent
        // means a broken graph, which `Tale::from_transactions` rejects at
        // load, so the two lookups below are a backstop.
        let mut pending = Vec::new();
        let mut current = Some(transaction_id);
        while let Some(id) = current {
            let transaction = self.get(id).ok_or_else(|| {
                TaleError::corrupt(format!(
                    "transaction {id} referenced as a parent but missing"
                ))
            })?;
            pending.push(id);
            current = transaction.parent();
        }

        let mut document = Vec::new();
        let mut origins: Vec<Vec<TransactionId>> = Vec::new();
        for id in pending.into_iter().rev() {
            let transaction = self.get(id).ok_or_else(|| {
                TaleError::corrupt(format!(
                    "transaction {id} referenced as a parent but missing"
                ))
            })?;
            let commands = transaction.commands(&self.disk_cache)?;
            if transaction.parent().is_some() {
                ensure_not_empty(&commands, id)?;
            }
            apply(&mut document, &mut origins, &commands, id)?;
        }

        let replay: Replay = Arc::new((document, origins));
        self.checkout_cache
            .lock()
            .unwrap()
            .insert(transaction_id, replay.clone());
        Ok(replay)
    }
}

/// Rejects a non-root transaction without commands, which edits nothing.
pub(crate) fn ensure_not_empty(commands: &[Command], id: TransactionId) -> Result<()> {
    if commands.is_empty() {
        return Err(TaleError::Inconsistent {
            id,
            reason: "transaction has no commands".to_string(),
        });
    }
    Ok(())
}

/// Replays every command of one transaction against a document and its
/// origins.
///
/// Only this level knows the transaction id, so it turns the bare reason
/// from `execute` into a `TaleError::Inconsistent`.
pub(crate) fn apply(
    document: &mut Vec<String>,
    origins: &mut Vec<Vec<TransactionId>>,
    commands: &[Command],
    transaction_id: TransactionId,
) -> Result<()> {
    for command in commands {
        execute(document, origins, command, transaction_id).map_err(|reason| {
            TaleError::Inconsistent {
                id: transaction_id,
                reason,
            }
        })?;
    }
    Ok(())
}

/// Largest text a command can carry, bounded by the 4-byte length prefix of
/// the on-disk field.
///
/// Checked here, the point every command passes before it can be inserted,
/// so that an accepted transaction always encodes as the bytes its id was
/// hashed from.
const MAX_TEXT_LEN: usize = u32::MAX as usize;

/// Replays one command against a document, keeping its origins in lockstep.
///
/// `transaction_id` names the transaction the command belongs to. The error
/// is a bare reason, to which `apply` attaches the id.
fn execute(
    document: &mut Vec<String>,
    origins: &mut Vec<Vec<TransactionId>>,
    command: &Command,
    transaction_id: TransactionId,
) -> std::result::Result<(), String> {
    match command {
        Command::Add { position, text } => {
            if text.len() > MAX_TEXT_LEN {
                return Err(format!(
                    "Add: text is {} bytes, the format stores at most {MAX_TEXT_LEN}",
                    text.len()
                ));
            }
            if text.contains('\n') {
                return Err(format!(
                    "Add: text must not contain embedded newlines — each Command::Add inserts exactly one line, so a multi-line string needs one Add per line: {:?}",
                    text
                ));
            }
            if *position > document.len() {
                return Err(format!(
                    "Add: cannot insert at position {} (document has {} lines, valid positions are 0..={})",
                    position,
                    document.len(),
                    document.len()
                ));
            }
            document.insert(*position, text.clone());
            origins.insert(*position, vec![transaction_id]);
        }
        Command::Del { position, count } => {
            if *count == 0 {
                return Err(format!(
                    "Del: deleting 0 lines at position {position} changes nothing"
                ));
            }
            let end = position.checked_add(*count);
            if end.is_none_or(|end| end > document.len()) {
                return Err(format!(
                    "Del: cannot delete {} lines starting at position {} (document only has {} lines)",
                    count,
                    position,
                    document.len()
                ));
            }
            // Shifts the tail once for the whole range.
            document.drain(*position..*position + count);
            origins.drain(*position..*position + count);
        }
        Command::Upd {
            position,
            start,
            end,
            text,
        } => {
            if text.len() > MAX_TEXT_LEN {
                return Err(format!(
                    "Upd: text is {} bytes, the format stores at most {MAX_TEXT_LEN}",
                    text.len()
                ));
            }
            if text.contains('\n') {
                return Err(format!(
                    "Upd: replacement text must not contain embedded newlines — Upd only modifies text within a single line: {:?}",
                    text
                ));
            }
            if *position >= document.len() {
                return Err(format!(
                    "Upd: position {} is out of bounds (document has {} lines, valid positions are 0..{})",
                    position,
                    document.len(),
                    document.len()
                ));
            }
            let line = &mut document[*position];
            // Offsets count characters, so they become byte offsets here.
            // Every character's start, plus the line's end, is a valid cut.
            let byte = |n: usize| {
                line.char_indices()
                    .map(|(i, _)| i)
                    .chain(std::iter::once(line.len()))
                    .nth(n)
            };
            let range = if start <= end {
                byte(*start).zip(byte(*end))
            } else {
                None
            };
            let Some((start_byte, end_byte)) = range else {
                let chars = line.chars().count();
                return Err(format!(
                    "Upd: character range [{start}..{end}) invalid for line {position} (line has {chars} characters, expected start <= end <= {chars})"
                ));
            };
            if line[start_byte..end_byte] == **text {
                return Err(format!(
                    "Upd: replacing characters [{start}..{end}) of line {position} with identical text changes nothing"
                ));
            }
            line.replace_range(start_byte..end_byte, text);

            let history = &mut origins[*position];
            if history.last() != Some(&transaction_id) {
                history.push(transaction_id);
            }
        }
    }
    Ok(())
}
