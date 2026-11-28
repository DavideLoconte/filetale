//! Python bindings through PyO3, built by maturin into the `filetale` module.
//!
//! A thin mirror of the public Rust API, with the same method names and
//! shapes, translated only where Rust has no Python equivalent.

use std::path::PathBuf;
use std::time::Duration;

use pyo3::create_exception;
use pyo3::exceptions::{PyException, PyValueError};
use pyo3::prelude::*;

// Both the Rust enum and the Python exception want the name `TaleError`.
// The Rust one is aliased.
// The traceback keeps the familiar name.
use tale::TaleError as Error;
use tale::{Command, Config, LineHistory, Tale, TaleReader, TaleWriter, TransactionId};

/// Converts a Python string into a transaction id.
///
/// Ids are lowercase hex strings, the form printed by the CLI.
fn to_id(id: &str) -> PyResult<TransactionId> {
    to_py(id.parse())
}

create_exception!(filetale, TaleError, PyException);
create_exception!(filetale, TaleNotFound, TaleError);
create_exception!(filetale, TaleCorrupt, TaleError);
create_exception!(filetale, TaleLocked, TaleError);

/// Converts a `TaleError` into the matching Python exception.
///
/// The failures a caller branches on get their own class. Each subclasses
/// `TaleError`. `except filetale.TaleError` still catches everything.
fn to_py<T>(r: Result<T, Error>) -> PyResult<T> {
    r.map_err(|e| {
        let message = e.to_string();
        match e {
            Error::NotFound(_) => TaleNotFound::new_err(message),
            Error::Corrupt(_) => TaleCorrupt::new_err(message),
            Error::Locked(_) => TaleLocked::new_err(message),
            _ => TaleError::new_err(message),
        }
    })
}

/// Builds a `Config` from Python keyword arguments.
/// Omitted arguments keep their defaults.
fn config(
    compression_level: Option<i32>,
    cached_commands: Option<usize>,
    cached_documents: Option<usize>,
    allow_hardlinks: Option<bool>,
    wait: Option<f64>,
) -> PyResult<Config> {
    let default = Config::default();
    let lock_timeout = wait
        .map(Duration::try_from_secs_f64)
        .transpose()
        .map_err(|e| PyValueError::new_err(format!("invalid wait: {e}")))?;
    Ok(Config {
        compression_level: compression_level.unwrap_or(default.compression_level),
        cached_commands: cached_commands.unwrap_or(default.cached_commands),
        cached_documents: cached_documents.unwrap_or(default.cached_documents),
        allow_hardlinks: allow_hardlinks.unwrap_or(default.allow_hardlinks),
        lock_timeout,
    })
}

/// Copies a tale through the public API.
/// `TaleWriter::create` takes ownership of the written tale.
fn copy_tale(tale: &Tale) -> Result<Tale, Error> {
    let root = tale.root();
    let mut copy = Tale::new(tale.commands(root)?.to_vec(), &*tale.message(root)?)?;
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        for &child in tale.children(id)? {
            copy.add(id, tale.commands(child)?.to_vec(), &*tale.message(child)?)?;
            stack.push(child);
        }
    }
    Ok(copy)
}

/// Mirrors the `Command` enum as one class with a static constructor per
/// variant. It is one Rust enum.
#[pyclass(name = "Command", module = "filetale")]
#[derive(Clone)]
struct PyCommand(Command);

#[pymethods]
impl PyCommand {
    #[staticmethod]
    fn add(position: usize, text: String) -> Self {
        PyCommand(Command::add(position, text))
    }

    /// Named `delete`, since `del` is a Python keyword.
    #[staticmethod]
    fn delete(position: usize, count: usize) -> Self {
        PyCommand(Command::del(position, count))
    }

    /// Creates an `Upd` of characters `[start..end)` on the line at
    /// `position`.
    ///
    /// The offsets count characters, the same indices as slicing the `str`.
    #[staticmethod]
    fn upd(position: usize, start: usize, end: usize, text: String) -> Self {
        PyCommand(Command::upd(position, start, end, text))
    }

    #[getter]
    fn kind(&self) -> &'static str {
        match &self.0 {
            Command::Add { .. } => "add",
            Command::Del { .. } => "del",
            Command::Upd { .. } => "upd",
        }
    }

    #[getter]
    fn position(&self) -> usize {
        match &self.0 {
            Command::Add { position, .. }
            | Command::Del { position, .. }
            | Command::Upd { position, .. } => *position,
        }
    }

    #[getter]
    fn text(&self) -> Option<String> {
        match &self.0 {
            Command::Add { text, .. } | Command::Upd { text, .. } => Some(text.clone()),
            Command::Del { .. } => None,
        }
    }

    #[getter]
    fn count(&self) -> Option<usize> {
        match &self.0 {
            Command::Del { count, .. } => Some(*count),
            _ => None,
        }
    }

    #[getter]
    fn start(&self) -> Option<usize> {
        match &self.0 {
            Command::Upd { start, .. } => Some(*start),
            _ => None,
        }
    }

    #[getter]
    fn end(&self) -> Option<usize> {
        match &self.0 {
            Command::Upd { end, .. } => Some(*end),
            _ => None,
        }
    }

    fn __repr__(&self) -> String {
        format!("{:?}", self.0)
    }
}

impl From<PyCommand> for Command {
    fn from(c: PyCommand) -> Command {
        c.0
    }
}

impl From<Command> for PyCommand {
    fn from(c: Command) -> PyCommand {
        PyCommand(c)
    }
}

#[pyclass(name = "LineHistory", module = "filetale", get_all)]
#[derive(Clone)]
struct PyLineHistory {
    created_by: String,
    updated_by: Vec<String>,
}

impl From<LineHistory> for PyLineHistory {
    fn from(h: LineHistory) -> Self {
        PyLineHistory {
            created_by: h.created_by.to_string(),
            updated_by: h.updated_by.iter().map(|id| id.to_string()).collect(),
        }
    }
}

/// Defines a class's Python methods: its own, then every read-only query,
/// each through the class's `tale()` accessor.
///
/// PyO3 takes one `#[pymethods]` block per class.
/// The queries that
/// `Tale`, `TaleReader` and `TaleWriter` share are spliced into each.
macro_rules! tale_methods {
    ($class:ident { $($own:tt)* }) => {
        #[pymethods]
        impl $class {
            $($own)*

            fn parent(&self, id: &str) -> PyResult<Option<String>> {
                let id = to_id(id)?;
                to_py(self.tale()?.parent(id).map(|p| p.map(|id| id.to_string())))
            }

            /// Returns the commands a transaction was built from.
            ///
            /// Clones each command into a `PyCommand`, since PyO3 needs
            /// owned Python objects. The one unavoidable copy in this layer.
            fn commands(&self, id: &str) -> PyResult<Vec<PyCommand>> {
                let id = to_id(id)?;
                to_py(
                    self.tale()?
                        .commands(id)
                        .map(|r| r.iter().cloned().map(PyCommand::from).collect()),
                )
            }

            /// Returns the message a transaction was recorded with, like a
            /// git commit message. Empty if none was given.
            fn message(&self, id: &str) -> PyResult<String> {
                let id = to_id(id)?;
                to_py(self.tale()?.message(id).map(|m| m.to_string()))
            }

            fn children(&self, id: &str) -> PyResult<Vec<String>> {
                let id = to_id(id)?;
                to_py(
                    self.tale()?
                        .children(id)
                        .map(|kids| kids.iter().map(|id| id.to_string()).collect()),
                )
            }

            fn root(&self) -> PyResult<String> {
                Ok(self.tale()?.root().to_string())
            }

            fn heads(&self) -> PyResult<Vec<String>> {
                Ok(self.tale()?.heads().iter().map(|id| id.to_string()).collect())
            }

            /// Returns every transaction id, lowest first.
            fn ids(&self) -> PyResult<Vec<String>> {
                Ok(self.tale()?.ids().iter().map(|id| id.to_string()).collect())
            }

            /// Returns an `(id, error)` pair for every transaction whose
            /// stored commands do not match its own id, which means on-disk
            /// corruption.
            fn verify(&self) -> PyResult<Vec<(String, String)>> {
                Ok(self
                    .tale()?
                    .verify()
                    .into_iter()
                    .map(|(id, error)| (id.to_string(), error.to_string()))
                    .collect())
            }

            /// Returns the document at a transaction.
            ///
            /// Rust hands back a borrow of the replayed document, while
            /// Python needs owned objects.
            /// The copy happens here, at the boundary.
            fn checkout(&self, id: &str) -> PyResult<Vec<String>> {
                let id = to_id(id)?;
                Ok(to_py(self.tale()?.checkout(id))?.lines().to_vec())
            }

            fn blame(&self, id: &str, line: usize) -> PyResult<PyLineHistory> {
                let id = to_id(id)?;
                let checkout = to_py(self.tale()?.checkout(id))?;
                let history = to_py(checkout.blame(line))?;
                Ok(PyLineHistory::from(history))
            }

            fn __len__(&self) -> PyResult<usize> {
                Ok(self.tale()?.transaction_count())
            }
        }
    };
}

#[pyclass(name = "Tale", module = "filetale")]
struct PyTale(Tale);

impl PyTale {
    fn tale(&self) -> PyResult<&Tale> {
        Ok(&self.0)
    }
}

tale_methods!(PyTale {
    #[new]
    #[pyo3(signature = (commands, message=""))]
    fn new(commands: Vec<PyCommand>, message: &str) -> PyResult<Self> {
        to_py(
            Tale::new(commands.into_iter().map(Command::from).collect(), message)
                .map(PyTale),
        )
    }

    /// Builds a tale from plain text: one `Add` per line, split on `\n`.
    #[staticmethod]
    #[pyo3(signature = (text, message=""))]
    fn from_text(text: &str, message: &str) -> Self {
        PyTale(Tale::from_text(text, message))
    }

    /// Builds a tale with a single empty root transaction.
    #[staticmethod]
    #[pyo3(signature = (message=""))]
    fn empty(message: &str) -> Self {
        PyTale(Tale::empty(message))
    }

    /// Records the edit that turns the document at `parent` into `text`, and
    /// returns the parent unchanged if the text is identical.
    #[pyo3(signature = (parent, text, message=""))]
    fn commit(&mut self, parent: &str, text: &str, message: &str) -> PyResult<String> {
        let parent = to_id(parent)?;
        to_py(self.0.commit(parent, text, message).map(|id| id.to_string()))
    }

    #[pyo3(signature = (parent, commands, message=""))]
    fn add(&mut self, parent: &str, commands: Vec<PyCommand>, message: &str) -> PyResult<String> {
        let parent = to_id(parent)?;
        to_py(
            self.0
                .add(
                    parent,
                    commands.into_iter().map(Command::from).collect(),
                    message,
                )
                .map(|id| id.to_string()),
        )
    }

    /// Removes a transaction and its subtree, in memory only.
    fn prune(&mut self, id: &str) -> PyResult<()> {
        to_py(self.0.prune(to_id(id)?))
    }
});

/// A tale file opened for reading, under a shared lock.
///
/// The lock is released by `close`, at the end of a `with` block, or when
/// the object is collected. Every method fails once it is closed.
#[pyclass(name = "TaleReader", module = "filetale")]
struct PyTaleReader(Option<TaleReader>);

impl PyTaleReader {
    fn tale(&self) -> PyResult<&Tale> {
        self.0
            .as_deref()
            .ok_or_else(|| TaleError::new_err("this TaleReader is closed"))
    }
}

tale_methods!(PyTaleReader {
    #[staticmethod]
    #[pyo3(signature = (
        path,
        cached_commands=None,
        cached_documents=None,
        allow_hardlinks=None,
        wait=None
    ))]
    fn open(
        path: PathBuf,
        cached_commands: Option<usize>,
        cached_documents: Option<usize>,
        allow_hardlinks: Option<bool>,
        wait: Option<f64>,
    ) -> PyResult<Self> {
        let config = config(None, cached_commands, cached_documents, allow_hardlinks, wait)?;
        to_py(TaleReader::open_with(path, config).map(|r| PyTaleReader(Some(r))))
    }

    fn close(&mut self) {
        self.0 = None;
    }

    fn __enter__(slf: Bound<'_, Self>) -> Bound<'_, Self> {
        slf
    }

    fn __exit__(
        &mut self,
        _exc_type: &Bound<'_, PyAny>,
        _exc_value: &Bound<'_, PyAny>,
        _traceback: &Bound<'_, PyAny>,
    ) {
        self.0 = None;
    }
});

/// A tale file opened for writing, under an exclusive lock.
///
/// The lock is released by `close`, at the end of a `with` block, or when
/// the object is collected. Every method fails once it is closed.
#[pyclass(name = "TaleWriter", module = "filetale")]
struct PyTaleWriter(Option<TaleWriter>);

impl PyTaleWriter {
    fn tale(&self) -> PyResult<&Tale> {
        self.0
            .as_deref()
            .ok_or_else(|| TaleError::new_err("this TaleWriter is closed"))
    }

    fn writer(&mut self) -> PyResult<&mut TaleWriter> {
        self.0
            .as_mut()
            .ok_or_else(|| TaleError::new_err("this TaleWriter is closed"))
    }
}

tale_methods!(PyTaleWriter {
    #[staticmethod]
    #[pyo3(signature = (
        path,
        compression_level=None,
        cached_commands=None,
        cached_documents=None,
        allow_hardlinks=None,
        wait=None
    ))]
    fn open(
        path: PathBuf,
        compression_level: Option<i32>,
        cached_commands: Option<usize>,
        cached_documents: Option<usize>,
        allow_hardlinks: Option<bool>,
        wait: Option<f64>,
    ) -> PyResult<Self> {
        let config = config(
            compression_level,
            cached_commands,
            cached_documents,
            allow_hardlinks,
            wait,
        )?;
        to_py(TaleWriter::open_with(path, config).map(|w| PyTaleWriter(Some(w))))
    }

    /// Writes `tale` to `path`, replacing any file already there, and opens
    /// the result for writing. `tale` itself is left as it was.
    #[staticmethod]
    #[pyo3(signature = (
        path,
        tale,
        compression_level=None,
        cached_commands=None,
        cached_documents=None,
        allow_hardlinks=None,
        wait=None
    ))]
    fn create(
        path: PathBuf,
        tale: &PyTale,
        compression_level: Option<i32>,
        cached_commands: Option<usize>,
        cached_documents: Option<usize>,
        allow_hardlinks: Option<bool>,
        wait: Option<f64>,
    ) -> PyResult<Self> {
        let config = config(
            compression_level,
            cached_commands,
            cached_documents,
            allow_hardlinks,
            wait,
        )?;
        let tale = to_py(copy_tale(&tale.0))?;
        to_py(TaleWriter::create_with(path, tale, config).map(|w| PyTaleWriter(Some(w))))
    }

    #[pyo3(signature = (parent, text, message=""))]
    fn commit(&mut self, parent: &str, text: &str, message: &str) -> PyResult<String> {
        let parent = to_id(parent)?;
        to_py(
            self.writer()?
                .commit(parent, text, message)
                .map(|id| id.to_string()),
        )
    }

    #[pyo3(signature = (parent, commands, message=""))]
    fn add(&mut self, parent: &str, commands: Vec<PyCommand>, message: &str) -> PyResult<String> {
        let parent = to_id(parent)?;
        to_py(
            self.writer()?
                .add(
                    parent,
                    commands.into_iter().map(Command::from).collect(),
                    message,
                )
                .map(|id| id.to_string()),
        )
    }

    /// Removes a transaction and its subtree. Call `compact` to shrink the
    /// file too.
    fn prune(&mut self, id: &str) -> PyResult<()> {
        let id = to_id(id)?;
        to_py(self.writer()?.prune(id))
    }

    fn save(&mut self) -> PyResult<()> {
        to_py(self.writer()?.save())
    }

    fn compact(&mut self) -> PyResult<()> {
        to_py(self.writer()?.compact())
    }

    fn close(&mut self) {
        self.0 = None;
    }

    fn __enter__(slf: Bound<'_, Self>) -> Bound<'_, Self> {
        slf
    }

    fn __exit__(
        &mut self,
        _exc_type: &Bound<'_, PyAny>,
        _exc_value: &Bound<'_, PyAny>,
        _traceback: &Bound<'_, PyAny>,
    ) {
        self.0 = None;
    }
});

#[pymodule]
fn filetale(py: Python<'_>, m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyTale>()?;
    m.add_class::<PyTaleReader>()?;
    m.add_class::<PyTaleWriter>()?;
    m.add_class::<PyCommand>()?;
    m.add_class::<PyLineHistory>()?;
    m.add("TaleError", py.get_type::<TaleError>())?;
    m.add("TaleNotFound", py.get_type::<TaleNotFound>())?;
    m.add("TaleCorrupt", py.get_type::<TaleCorrupt>())?;
    m.add("TaleLocked", py.get_type::<TaleLocked>())?;
    Ok(())
}
