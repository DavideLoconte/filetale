//! Edit commands and their binary encoding.
//!
//! One tag byte picks the variant, then the fields as fixed-width
//! little-endian integers, then `text` as a 4-byte length prefix and that
//! many raw UTF-8 bytes. Nothing is compressed here. `source.rs` compresses
//! a whole transaction's payload as one frame.

use std::ops::Deref;
use std::sync::Arc;

use crate::error::{Result, TaleError};

/// A read-only view of one transaction's commands, as returned by
/// [`Tale::commands`].
///
/// Holds a refcount on the stored commands.
/// Nothing is copied, and the view stays valid after the tale or reader is dropped.
/// Derefs to `[Command]`. `to_vec` yields an owned copy.
///
/// # Examples
///
/// ```
/// use filetale::{Command, Tale};
///
/// let tale = Tale::new(vec![Command::add(0, "hello")], "")?;
/// let commands = tale.commands(tale.root())?;
///
/// assert_eq!(commands[0], Command::add(0, "hello"));
/// let owned: Vec<Command> = commands.to_vec();
/// # Ok::<(), filetale::TaleError>(())
/// ```
///
/// A write through the view does not compile:
///
/// ```compile_fail
/// # use filetale::Tale;
/// let tale = Tale::from_text("hello", "");
/// let mut commands = tale.commands(tale.root()).unwrap();
/// commands[0] = filetale::Command::add(0, "goodbye");
/// ```
///
/// [`Tale::commands`]: crate::Tale::commands
pub struct Commands {
    inner: Arc<[Command]>,
}

impl Commands {
    pub(crate) fn new(inner: Arc<[Command]>) -> Self {
        Self { inner }
    }
}

impl Deref for Commands {
    type Target = [Command];

    fn deref(&self) -> &[Command] {
        &self.inner
    }
}

impl std::fmt::Debug for Commands {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.inner.fmt(f)
    }
}

/// An atomic edit to a document.
///
/// # Examples
///
/// ```
/// use filetale::{Command, Tale};
///
/// let mut tale = Tale::from_text("hello\nworld", "");
/// let id = tale.add(
///     tale.root(),
///     vec![
///         Command::add(2, "again"),          // insert a line
///         Command::upd(0, 0, 5, "howdy"),    // rewrite part of a line
///         Command::del(1, 1),                // drop a line
///     ],
///     "rewrite the document",
/// )?;
///
/// assert_eq!(tale.checkout(id)?.lines(), ["howdy", "again"]);
/// # Ok::<(), filetale::TaleError>(())
/// ```
#[derive(Debug, Clone, PartialEq, Hash)]
pub enum Command {
    /// Inserts a line at `position`, 0-indexed, shifting later lines down.
    ///
    /// `position` must fall within the document, `0..=len`, where `len`
    /// appends. `text` must not contain `'\n'`.
    /// A multi-line string needs one `Add` per line. A `'\r'` is ordinary text.
    Add {
        /// 0-indexed insertion point. `len` (the document's length) appends.
        position: usize,
        /// The new line's text. Must not contain `'\n'`.
        text: String,
    },

    /// Removes `count` lines from `position`, shifting later lines up.
    Del {
        /// 0-indexed start of the removed range.
        position: usize,
        /// Number of lines removed, starting at `position`.
        count: usize,
    },

    /// Replaces characters `[start..end)` of the line at `position`.
    ///
    /// Every other line is left untouched. The offsets count Unicode
    /// characters (code points), as Python's `str` indexing does, not
    /// bytes, and `end` may be at most the line's character count. `text`
    /// must not contain `'\n'`.
    Upd {
        /// 0-indexed line to modify.
        position: usize,
        /// Start of the replaced character range, inclusive.
        start: usize,
        /// End of the replaced character range, exclusive.
        end: usize,
        /// Replacement text for `[start..end)`. Must not contain `'\n'`.
        text: String,
    },
}

const TAG_ADD: u8 = 0;
const TAG_DEL: u8 = 1;
const TAG_UPD: u8 = 2;

impl Command {
    /// Creates an `Add` of `text` at `position`.
    ///
    /// # Examples
    ///
    /// ```
    /// use filetale::{Command, Tale};
    ///
    /// let mut tale = Tale::from_text("hello", "");
    /// let id = tale.add(tale.root(), vec![Command::add(1, "world")], "")?;
    ///
    /// assert_eq!(tale.checkout(id)?.lines(), ["hello", "world"]);
    /// # Ok::<(), filetale::TaleError>(())
    /// ```
    pub fn add(position: usize, text: impl Into<String>) -> Self {
        Command::Add {
            position,
            text: text.into(),
        }
    }

    /// Creates a `Del` of `count` lines from `position`.
    ///
    /// A `count` of zero changes nothing and is rejected when added.
    ///
    /// # Examples
    ///
    /// ```
    /// use filetale::{Command, Tale};
    ///
    /// let mut tale = Tale::from_text("a\nb\nc", "");
    /// let id = tale.add(tale.root(), vec![Command::del(1, 2)], "")?;
    ///
    /// assert_eq!(tale.checkout(id)?.lines(), ["a"]);
    /// # Ok::<(), filetale::TaleError>(())
    /// ```
    pub fn del(position: usize, count: usize) -> Self {
        Command::Del { position, count }
    }

    /// Creates an `Upd` of characters `[start..end)` on the line at
    /// `position`.
    ///
    /// The offsets count characters, not bytes.
    ///
    /// # Examples
    ///
    /// ```
    /// use filetale::{Command, Tale};
    ///
    /// let mut tale = Tale::from_text("hello", "");
    /// let id = tale.add(tale.root(), vec![Command::upd(0, 0, 5, "howdy")], "")?;
    /// assert_eq!(tale.checkout(id)?.lines(), ["howdy"]);
    ///
    /// // Offsets count characters, so "è" is one of them.
    /// let mut tale = Tale::from_text("caff\u{e8}", "");
    /// let id = tale.add(tale.root(), vec![Command::upd(0, 4, 5, "e")], "")?;
    /// assert_eq!(tale.checkout(id)?.lines(), ["caffe"]);
    ///
    /// // A replacement that leaves the line unchanged is rejected too.
    /// assert!(tale.add(tale.root(), vec![Command::upd(0, 4, 5, "\u{e8}")], "").is_err());
    ///
    /// // A range past the end of the line is rejected.
    /// assert!(tale.add(tale.root(), vec![Command::upd(0, 4, 6, "e")], "").is_err());
    /// # Ok::<(), filetale::TaleError>(())
    /// ```
    pub fn upd(position: usize, start: usize, end: usize, text: impl Into<String>) -> Self {
        Command::Upd {
            position,
            start,
            end,
            text: text.into(),
        }
    }

    /// Appends the binary encoding of this command to `out`.
    pub(crate) fn encode(&self, out: &mut Vec<u8>) {
        match self {
            Command::Add { position, text } => {
                out.push(TAG_ADD);
                write_u64(out, *position as u64);
                write_blob(out, text);
            }
            Command::Del { position, count } => {
                out.push(TAG_DEL);
                write_u64(out, *position as u64);
                write_u64(out, *count as u64);
            }
            Command::Upd {
                position,
                start,
                end,
                text,
            } => {
                out.push(TAG_UPD);
                write_u64(out, *position as u64);
                write_u64(out, *start as u64);
                write_u64(out, *end as u64);
                write_blob(out, text);
            }
        }
    }

    /// Decodes one command at `*pos`, advancing `*pos` past it.
    pub(crate) fn decode(buf: &[u8], pos: &mut usize) -> Result<Command> {
        let tag = read_u8(buf, pos)?;
        match tag {
            TAG_ADD => {
                let position = read_usize(buf, pos)?;
                let text = read_blob(buf, pos)?;
                Ok(Command::Add { position, text })
            }
            TAG_DEL => {
                let position = read_usize(buf, pos)?;
                let count = read_usize(buf, pos)?;
                Ok(Command::Del { position, count })
            }
            TAG_UPD => {
                let position = read_usize(buf, pos)?;
                let start = read_usize(buf, pos)?;
                let end = read_usize(buf, pos)?;
                let text = read_blob(buf, pos)?;
                Ok(Command::Upd {
                    position,
                    start,
                    end,
                    text,
                })
            }
            other => Err(TaleError::corrupt(format!("unknown command tag {other}"))),
        }
    }
}

/// Appends a little-endian `u64` field.
pub(crate) fn write_u64(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(&value.to_le_bytes());
}

/// Appends a text field behind a 4-byte length prefix.
pub(crate) fn write_blob(out: &mut Vec<u8>, text: &str) {
    out.extend_from_slice(&(text.len() as u32).to_le_bytes());
    out.extend_from_slice(text.as_bytes());
}

/// Reads the tag byte at `*pos`, advancing `*pos` past it.
fn read_u8(buf: &[u8], pos: &mut usize) -> Result<u8> {
    let byte = *buf
        .get(*pos)
        .ok_or_else(|| TaleError::corrupt("unexpected end of command buffer"))?;
    *pos += 1;
    Ok(byte)
}

/// Reads a little-endian `u64` field at `*pos`, advancing `*pos` past it.
pub(crate) fn read_u64(buf: &[u8], pos: &mut usize) -> Result<u64> {
    let bytes = buf
        .get(*pos..*pos + 8)
        .ok_or_else(|| TaleError::corrupt("unexpected end of buffer"))?;
    *pos += 8;
    Ok(u64::from_le_bytes(bytes.try_into().unwrap()))
}

/// Reads a `u64` field at `*pos` as a `usize`, advancing `*pos` past it.
///
/// Rejects a value that doesn't fit in `usize` as corrupt, rather than
/// truncating it on a 32-bit target.
fn read_usize(buf: &[u8], pos: &mut usize) -> Result<usize> {
    let value = read_u64(buf, pos)?;
    usize::try_from(value)
        .map_err(|_| TaleError::corrupt(format!("value {value} does not fit in usize here")))
}

/// Reads a length-prefixed text field at `*pos`, advancing `*pos` past it.
pub(crate) fn read_blob(buf: &[u8], pos: &mut usize) -> Result<String> {
    let len_bytes = buf
        .get(*pos..*pos + 4)
        .ok_or_else(|| TaleError::corrupt("unexpected end of command buffer"))?;
    *pos += 4;
    let len = u32::from_le_bytes(len_bytes.try_into().unwrap()) as usize;
    let end = pos
        .checked_add(len)
        .ok_or_else(|| TaleError::corrupt("command blob length overflows"))?;
    let bytes = buf
        .get(*pos..end)
        .ok_or_else(|| TaleError::corrupt("unexpected end of command buffer"))?;
    *pos = end;
    String::from_utf8(bytes.to_vec())
        .map_err(|e| TaleError::corrupt(format!("invalid utf8 in command text: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_rejects_invalid_utf8_in_a_text_field() {
        // A `String` in memory is always valid UTF-8, so a file is the only
        // way invalid bytes reach `decode`.
        let mut buf = Vec::new();
        Command::add(0, "ok").encode(&mut buf);
        // Overwrite the two payload bytes with a lone continuation byte.
        let text_start = buf.len() - 2;
        buf[text_start..].copy_from_slice(&[0xff, 0xfe]);

        let err = Command::decode(&buf, &mut 0).unwrap_err();
        assert!(
            matches!(err, TaleError::Corrupt(ref m) if m.contains("utf8")),
            "expected a Corrupt error naming utf8, got: {err}"
        );
    }

    #[test]
    fn decode_rejects_a_truncated_text_field() {
        let mut buf = Vec::new();
        Command::add(0, "hello").encode(&mut buf);
        buf.truncate(buf.len() - 3);

        assert!(matches!(
            Command::decode(&buf, &mut 0),
            Err(TaleError::Corrupt(_))
        ));
    }
}
