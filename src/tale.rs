//! The main `Tale` API.
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use crate::checkout::{self, CheckoutCache};
use crate::command::{Command, Commands};
use crate::config::Config;
use crate::error::{Result, TaleError};
use crate::source::{CommandSource, DiskCache};
use crate::transaction::Transaction;
use crate::transaction::TransactionId;

/// The edit history of one document, much like a single-file git repository.
///
/// A tree of transactions, each an ordered list of commands.
/// History is immutable, and every edit creates a new transaction.
///
/// # Examples
///
/// ```
/// use filetale::Tale;
///
/// let mut tale = Tale::from_text("hello\nworld", "seed");
/// let root = tale.root();
///
/// // Every edit is a new transaction, and the old one still checks out.
/// let next = tale.commit(root, "hello\nthere\nworld", "insert a line")?;
/// assert_eq!(tale.checkout(next)?.lines(), ["hello", "there", "world"]);
/// assert_eq!(tale.checkout(root)?.lines(), ["hello", "world"]);
///
/// // Two edits on one parent make two branches.
/// let other = tale.commit(root, "goodbye\nworld", "say goodbye instead")?;
/// assert_eq!(tale.heads(), { let mut h = vec![next, other]; h.sort(); h });
/// # Ok::<(), filetale::TaleError>(())
/// ```
pub struct Tale {
    /// Every transaction in the tale.
    transactions: HashMap<TransactionId, Transaction>,

    /// Parent id to child ids.
    children: HashMap<TransactionId, Vec<TransactionId>>,

    /// The root transaction id.
    root: TransactionId,

    /// Bounded cache of decoded on-disk commands, one per tale.
    pub(crate) disk_cache: Mutex<DiskCache>,

    /// Bounded cache of replayed documents, one per tale.
    pub(crate) checkout_cache: Mutex<CheckoutCache>,
}

impl Tale {
    /// Creates a tale whose root transaction is built from `commands`, with
    /// `message` describing it, much like a git commit message.
    ///
    /// Replays the commands against an empty document.
    /// In-memory tales use the default cache sizes.
    /// `TaleReader` and `TaleWriter` accept a `Config`.
    ///
    /// # Examples
    ///
    /// ```
    /// use filetale::{Command, Tale};
    ///
    /// let tale = Tale::new(
    ///     vec![Command::add(0, "hello"), Command::add(1, "world")],
    ///     "seed the document",
    /// )?;
    /// assert_eq!(tale.checkout(tale.root())?.lines(), ["hello", "world"]);
    /// assert_eq!(&*tale.message(tale.root())?, "seed the document");
    ///
    /// // A command that does not apply fails at construction.
    /// assert!(Tale::new(vec![Command::del(0, 1)], "").is_err());
    /// # Ok::<(), filetale::TaleError>(())
    /// ```
    pub fn new(commands: Vec<Command>, message: impl Into<String>) -> Result<Self> {
        let config = Config::default();
        let message: String = message.into();
        let root = Transaction::new(None, message, commands);
        let root_id = root.id;
        let disk_cache = Mutex::new(DiskCache::new(config.cached_commands));

        {
            let root_commands = root
                .commands(&disk_cache)
                .expect("freshly built transaction's commands are always in memory");
            checkout::apply(&mut Vec::new(), &mut Vec::new(), &root_commands, root_id)?;
        }

        let mut transactions = HashMap::new();
        transactions.insert(root_id, root);

        let mut children = HashMap::new();
        children.insert(root_id, Vec::new());

        Ok(Self {
            transactions,
            children,
            root: root_id,
            disk_cache,
            checkout_cache: Mutex::new(CheckoutCache::new(config.cached_documents)),
        })
    }

    /// Creates a tale whose root holds `text`, one `Add` per line, with
    /// `message` describing it.
    ///
    /// Lines split only on `'\n'`.
    /// A `'\r'` stays in its line, and a trailing newline leaves an empty last line.
    /// `Checkout::text` reconstructs the original text.
    /// Empty text creates an empty document.
    ///
    /// # Examples
    ///
    /// ```
    /// use filetale::Tale;
    ///
    /// let tale = Tale::from_text("hello\nworld", "seed");
    /// assert_eq!(tale.checkout(tale.root())?.lines(), ["hello", "world"]);
    ///
    /// // Line endings survive.
    /// let crlf = Tale::from_text("hello\r\nworld\n", "");
    /// assert_eq!(crlf.checkout(crlf.root())?.lines(), ["hello\r", "world", ""]);
    /// assert_eq!(crlf.checkout(crlf.root())?.text(), "hello\r\nworld\n");
    /// # Ok::<(), filetale::TaleError>(())
    /// ```
    pub fn from_text(text: &str, message: impl Into<String>) -> Self {
        Self::new(
            split_lines(text)
                .into_iter()
                .enumerate()
                .map(|(position, text)| Command::add(position, text))
                .collect(),
            message,
        )
        .expect("one sequential Add per line always applies to an empty document")
    }

    /// Creates a tale whose root has no commands, an empty document, with
    /// `message` describing it.
    ///
    /// # Examples
    ///
    /// ```
    /// use filetale::Tale;
    ///
    /// let tale = Tale::empty("");
    /// assert!(tale.checkout(tale.root())?.is_empty());
    /// # Ok::<(), filetale::TaleError>(())
    /// ```
    pub fn empty(message: impl Into<String>) -> Self {
        Self::new(Vec::new(), message).expect("a root with no commands is always valid")
    }

    /// Adds a transaction built from `commands` under `parent`, with
    /// `message` describing it, and returns its id. A repeat call with the
    /// same parent, commands and message returns the existing id.
    ///
    /// Replays up to the parent first.
    /// A command which does not
    /// apply there is rejected by this call, and a rejected transaction is
    /// never inserted. See `commit` to start from the new text.
    ///
    /// # Examples
    ///
    /// ```
    /// use filetale::{Command, Tale};
    ///
    /// let mut tale = Tale::from_text("hello", "");
    /// let root = tale.root();
    ///
    /// let next = tale.add(root, vec![Command::add(1, "world")], "add world")?;
    /// assert_eq!(tale.checkout(next)?.lines(), ["hello", "world"]);
    /// assert_eq!(&*tale.message(next)?, "add world");
    ///
    /// // The same edit and message twice is one transaction.
    /// assert_eq!(tale.add(root, vec![Command::add(1, "world")], "add world")?, next);
    /// # Ok::<(), filetale::TaleError>(())
    /// ```
    pub fn add(
        &mut self,
        parent: TransactionId,
        commands: Vec<Command>,
        message: impl Into<String>,
    ) -> Result<TransactionId> {
        if !self.transactions.contains_key(&parent) {
            return Err(TaleError::NotFound(parent));
        }

        let message: String = message.into();
        let transaction = Transaction::new(Some(parent), message, commands);
        let id = transaction.id;
        checkout::ensure_not_empty(&transaction.commands(&self.disk_cache)?, id)?;
        if self.transactions.contains_key(&id) {
            return Ok(id);
        }

        // Taking the cache entry beats cloning it, but a failed `apply`
        // cannot put it back. `Add` is the cheapest command to check and the
        // common case, so it takes the entry and accepts what a rejection
        // costs, a lost memo and one extra replay. Only for a leaf, though.
        // A parent that already has children is being branched from, and
        // taking its memo would force every sibling to replay from the root.
        // Everything else goes through the clone-preserving `replay` path.
        let commands_are_add_only = transaction
            .commands(&self.disk_cache)
            .expect("freshly built transaction's commands are always in memory")
            .iter()
            .all(|c| matches!(c, Command::Add { .. }));
        let parent_is_leaf = self.children.get(&parent).is_some_and(Vec::is_empty);

        let replay = if commands_are_add_only && parent_is_leaf {
            // Bound in its own statement so that the guard drops here. A
            // direct match would hold the lock across `self.replay`, which
            // locks the same mutex, and deadlock.
            let taken = self.checkout_cache.lock().unwrap().take(parent);
            match taken {
                Some(state) => state,
                None => self.replay(parent)?,
            }
        } else {
            self.replay(parent)?
        };
        // A replay that came from `take` is uniquely owned, so it unwraps
        // without a copy. The clone runs only for a freshly built one.
        let (mut document, mut origins) =
            Arc::try_unwrap(replay).unwrap_or_else(|shared| (*shared).clone());
        {
            let commands = transaction
                .commands(&self.disk_cache)
                .expect("freshly built transaction's commands are always in memory");
            checkout::apply(&mut document, &mut origins, &commands, id)?;
        }

        self.children.entry(parent).or_default().push(id);
        self.children.insert(id, Vec::new());
        self.transactions.insert(id, transaction);

        // Seed the cache with the state at the new transaction, so that a
        // sequential `add` hits it instead of replaying from the root.
        self.checkout_cache
            .lock()
            .unwrap()
            .insert(id, Arc::new((document, origins)));

        Ok(id)
    }

    /// Records the edit that turns the document at `parent` into `text`,
    /// with `message` describing it, and returns the id of the new
    /// transaction.
    ///
    /// Checks out the parent, diffs it against the text, and adds the commands.
    /// Identical text returns the parent unchanged and discards `message`.
    /// Text is split as in `from_text`; changed line endings are edits.
    ///
    /// # Examples
    ///
    /// ```
    /// use filetale::Tale;
    ///
    /// let mut tale = Tale::from_text("hello\nworld", "");
    /// let next = tale.commit(tale.root(), "hello\nthere\nworld", "insert a line")?;
    /// assert_eq!(tale.checkout(next)?.lines(), ["hello", "there", "world"]);
    /// assert_eq!(&*tale.message(next)?, "insert a line");
    ///
    /// // Identical text is not an edit.
    /// assert_eq!(tale.commit(next, "hello\nthere\nworld", "no-op")?, next);
    /// # Ok::<(), filetale::TaleError>(())
    /// ```
    pub fn commit(
        &mut self,
        parent: TransactionId,
        text: &str,
        message: impl Into<String>,
    ) -> Result<TransactionId> {
        // The checkout ends before `add`, so that `add` can reclaim the
        // cached replay it shares without copying it.
        let commands = {
            let old = self.checkout(parent)?;
            crate::diff::to_commands(old.lines(), &split_lines(text))
        };
        if commands.is_empty() {
            return Ok(parent);
        }
        self.add(parent, commands, message)
    }

    /// Returns the parent of a transaction, or `Ok(None)` for the root.
    ///
    /// Fails if the tale holds no such transaction.
    ///
    /// # Examples
    ///
    /// ```
    /// use filetale::{Command, Tale};
    ///
    /// let mut tale = Tale::from_text("hello", "");
    /// let root = tale.root();
    /// let next = tale.add(root, vec![Command::add(1, "world")], "")?;
    ///
    /// assert_eq!(tale.parent(root)?, None);
    /// assert_eq!(tale.parent(next)?, Some(root));
    /// # Ok::<(), filetale::TaleError>(())
    /// ```
    pub fn parent(&self, id: TransactionId) -> Result<Option<TransactionId>> {
        self.transactions
            .get(&id)
            .map(|t| t.parent)
            .ok_or(TaleError::NotFound(id))
    }

    /// Returns the commands a transaction was built from, in order.
    ///
    /// Fails if the tale holds no such transaction.
    ///
    /// # Examples
    ///
    /// ```
    /// use filetale::{Command, Tale};
    ///
    /// let tale = Tale::new(vec![Command::add(0, "hello")], "")?;
    /// let commands = tale.commands(tale.root())?;
    ///
    /// assert_eq!(commands.len(), 1);
    /// assert_eq!(commands[0], Command::add(0, "hello"));
    /// # Ok::<(), filetale::TaleError>(())
    /// ```
    pub fn commands(&self, id: TransactionId) -> Result<Commands> {
        let transaction = self.transactions.get(&id).ok_or(TaleError::NotFound(id))?;
        Ok(Commands::new(transaction.commands(&self.disk_cache)?))
    }

    /// Returns the message a transaction was recorded with, much like a git
    /// commit message. Empty if none was given.
    ///
    /// Fails if the tale holds no such transaction.
    ///
    /// # Examples
    ///
    /// ```
    /// use filetale::Tale;
    ///
    /// let tale = Tale::from_text("hello", "seed the document");
    /// assert_eq!(&*tale.message(tale.root())?, "seed the document");
    /// # Ok::<(), filetale::TaleError>(())
    /// ```
    pub fn message(&self, id: TransactionId) -> Result<Arc<str>> {
        let transaction = self.transactions.get(&id).ok_or(TaleError::NotFound(id))?;
        transaction.message(&self.disk_cache)
    }

    /// Returns the number of transactions in the tale, always at least one,
    /// since a tale has a root.
    ///
    /// # Examples
    ///
    /// ```
    /// use filetale::{Command, Tale};
    ///
    /// let mut tale = Tale::from_text("hello", "");
    /// assert_eq!(tale.transaction_count(), 1);
    ///
    /// tale.add(tale.root(), vec![Command::add(1, "world")], "")?;
    /// assert_eq!(tale.transaction_count(), 2);
    /// # Ok::<(), filetale::TaleError>(())
    /// ```
    pub fn transaction_count(&self) -> usize {
        self.transactions.len()
    }

    /// Returns the direct children of a transaction.
    ///
    /// Fails if the tale holds no such transaction.
    ///
    /// # Examples
    ///
    /// ```
    /// use filetale::{Command, Tale};
    ///
    /// let mut tale = Tale::from_text("hello", "");
    /// let root = tale.root();
    /// let next = tale.add(root, vec![Command::add(1, "world")], "")?;
    ///
    /// assert_eq!(tale.children(root)?, [next]);
    /// assert!(tale.children(next)?.is_empty());
    /// # Ok::<(), filetale::TaleError>(())
    /// ```
    pub fn children(&self, id: TransactionId) -> Result<&[TransactionId]> {
        self.children
            .get(&id)
            .map(|v| v.as_slice())
            .ok_or(TaleError::NotFound(id))
    }

    /// Returns the root transaction id.
    ///
    /// # Examples
    ///
    /// ```
    /// use filetale::Tale;
    ///
    /// let tale = Tale::from_text("hello", "");
    /// assert_eq!(tale.checkout(tale.root())?.lines(), ["hello"]);
    /// # Ok::<(), filetale::TaleError>(())
    /// ```
    pub fn root(&self) -> TransactionId {
        self.root
    }

    /// Returns the transactions with no children, lowest id first.
    ///
    /// Computed on every call, and sorted so that the order never depends on
    /// the map's.
    ///
    /// # Examples
    ///
    /// ```
    /// use filetale::{Command, Tale};
    ///
    /// let mut tale = Tale::from_text("hello", "");
    /// let root = tale.root();
    /// assert_eq!(tale.heads(), [root]);
    ///
    /// // The new transaction is the only tip, the root is no longer one.
    /// let next = tale.add(root, vec![Command::add(1, "world")], "")?;
    /// assert_eq!(tale.heads(), [next]);
    /// # Ok::<(), filetale::TaleError>(())
    /// ```
    pub fn heads(&self) -> Vec<TransactionId> {
        let mut heads: Vec<TransactionId> = self
            .transactions
            .keys()
            .copied()
            .filter(|id| self.children(*id).is_ok_and(|kids| kids.is_empty()))
            .collect();
        heads.sort_unstable();
        heads
    }

    /// Returns every transaction id in the tale, lowest first.
    ///
    /// # Examples
    ///
    /// ```
    /// use filetale::{Command, Tale};
    ///
    /// let mut tale = Tale::from_text("hello", "");
    /// let next = tale.add(tale.root(), vec![Command::add(1, "world")], "")?;
    ///
    /// let mut expected = vec![tale.root(), next];
    /// expected.sort();
    /// assert_eq!(tale.ids(), expected);
    /// # Ok::<(), filetale::TaleError>(())
    /// ```
    pub fn ids(&self) -> Vec<TransactionId> {
        let mut ids: Vec<TransactionId> = self.transactions.keys().copied().collect();
        ids.sort_unstable();
        ids
    }

    /// Checks every transaction's stored commands against its own id, and
    /// returns the id and error of each failure.
    ///
    /// An id is the hash of its own commands, so this catches on-disk
    /// corruption. Costs time proportional to the tale's whole edit volume.
    ///
    /// # Examples
    ///
    /// ```
    /// use filetale::Tale;
    ///
    /// let tale = Tale::from_text("hello", "");
    /// assert!(tale.verify().is_empty());
    /// ```
    pub fn verify(&self) -> Vec<(TransactionId, TaleError)> {
        let mut failures = Vec::new();
        for t in self.transactions.values() {
            if let Err(e) = t.commands(&self.disk_cache) {
                failures.push((t.id(), e));
            }
        }
        failures.sort_unstable_by_key(|(id, _)| *id);
        failures
    }

    /// Removes a transaction and its entire subtree from the tale.
    ///
    /// Acts in memory only. Persist with `TaleWriter::compact` to shrink the
    /// file too, since `save` appends and would leave the pruned records on
    /// disk. Fails if the id names the root or is not in the tale.
    ///
    /// # Examples
    ///
    /// ```
    /// use filetale::{Command, Tale};
    ///
    /// let mut tale = Tale::from_text("hello", "");
    /// let root = tale.root();
    /// let branch = tale.add(root, vec![Command::add(1, "world")], "")?;
    ///
    /// tale.prune(branch)?;
    /// assert_eq!(tale.transaction_count(), 1);
    /// assert!(tale.checkout(branch).is_err());
    ///
    /// // The root cannot be pruned, since that would empty the tale.
    /// assert!(tale.prune(root).is_err());
    /// # Ok::<(), filetale::TaleError>(())
    /// ```
    pub fn prune(&mut self, id: TransactionId) -> Result<()> {
        if id == self.root {
            return Err(TaleError::PruneRoot);
        }
        let parent = self
            .transactions
            .get(&id)
            .ok_or(TaleError::NotFound(id))?
            .parent;

        let mut stack = vec![id];

        while let Some(current) = stack.pop() {
            if let Some(kids) = self.children.remove(&current) {
                stack.extend(kids);
            }
            self.transactions.remove(&current);
        }

        if let Some(parent_id) = parent {
            self.children
                .get_mut(&parent_id)
                .expect("parent of a transaction must have a children entry")
                .retain(|child| *child != id);
        }

        // The checkout cache needs no cleanup. `replay` checks the tale
        // before the cache, so a pruned id's entry is unreachable.

        Ok(())
    }

    // Crate public ============================================================

    /// Returns a transaction by id.
    pub(crate) fn get(&self, id: TransactionId) -> Option<&Transaction> {
        self.transactions.get(&id)
    }

    /// Rebuilds a tale from a flat list of transactions, as after a load.
    ///
    /// Rejects anything that is not a well-formed tree rooted at `root`,
    /// namely a cycle, a dangling parent or a disconnected subtree. The
    /// transactions may come from an untrusted or corrupt file.
    pub(crate) fn from_transactions(
        root: TransactionId,
        transactions: Vec<Transaction>,
        config: Config,
    ) -> Result<Self> {
        let mut tx_map = HashMap::new();
        let mut children: HashMap<TransactionId, Vec<TransactionId>> = HashMap::new();

        for transaction in transactions {
            children.entry(transaction.id).or_default();
            if let Some(ref parent) = transaction.parent {
                children.entry(*parent).or_default().push(transaction.id);
            }
            tx_map.insert(transaction.id, transaction);
        }

        if !tx_map.contains_key(&root) {
            return Err(TaleError::corrupt(format!(
                "root transaction {} not found among {} loaded transactions",
                root,
                tx_map.len()
            )));
        }

        check_reachable(root, &tx_map, &children)?;

        Ok(Self {
            transactions: tx_map,
            children,
            root,
            disk_cache: Mutex::new(DiskCache::new(config.cached_commands)),
            checkout_cache: Mutex::new(CheckoutCache::new(config.cached_documents)),
        })
    }

    /// Repoints a transaction's payload at `source`, recording where its
    /// content lives after a write. Does nothing if the id is not in the
    /// tale.
    ///
    /// The source must decode to the same message and commands the id was
    /// computed from.
    pub(crate) fn relocate(&mut self, id: TransactionId, source: CommandSource) {
        if let Some(t) = self.transactions.get_mut(&id) {
            t.payload = source;
        }
    }
}

/// Splits text into lines on `'\n'` alone, so that joining them with `'\n'`
/// gives back the exact text.
///
/// A `'\r'` stays in its line, and a trailing newline leaves an empty last
/// line. Empty text has no lines, the one input a join could not tell from
/// a single empty line.
pub(crate) fn split_lines(text: &str) -> Vec<&str> {
    if text.is_empty() {
        Vec::new()
    } else {
        text.split('\n').collect()
    }
}

/// Checks that every transaction is reachable from the root.
///
/// Each transaction has at most one parent and the root has none, so a
/// cycle, a dangling parent and a disconnected subtree all leave some
/// transaction unreachable, and one reachability count catches all three.
/// `visited` still guards the walk itself, as a backstop.
fn check_reachable(
    root: TransactionId,
    transactions: &HashMap<TransactionId, Transaction>,
    children: &HashMap<TransactionId, Vec<TransactionId>>,
) -> Result<()> {
    let mut visited = HashSet::with_capacity(transactions.len());
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        if visited.insert(id)
            && let Some(kids) = children.get(&id)
        {
            stack.extend(kids.iter().copied());
        }
    }

    if visited.len() != transactions.len() {
        let mut unreachable: Vec<TransactionId> = transactions
            .keys()
            .filter(|id| !visited.contains(id))
            .copied()
            .collect();
        unreachable.sort_unstable();
        return Err(TaleError::corrupt(format!(
            "{} of {} transactions are not reachable from root {} (cycle, dangling parent reference, or disconnected subtree): {:?}",
            unreachable.len(),
            transactions.len(),
            root,
            unreachable
        )));
    }

    Ok(())
}
