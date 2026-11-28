//! Persists a [`Tale`] to disk.
//!
//! ## File format
//!
//! Trailer-based, like a zip's central directory, with the file header
//! holding a pointer to the trailer. Records are only ever appended, and
//! the pointer is the last thing a write touches.
//!
//! ```text
//! [32 bytes] header: magic "TALE" + 4 reserved bytes + 8 unused bytes
//!            + trailer start (u64) + trailer length (u64)
//! [...]      data region: transaction records, back-to-back, each:
//!              [32 bytes] id: the full BLAKE3 hash
//!              [8 bytes]  payload length P (u64)
//!              [32 bytes] parent id, same shape, all-0xFF for "no parent"
//!              [P bytes]  payload: the transaction's message (length-
//!                         prefixed text) followed by its encoded commands,
//!                         compressed together as one zstd frame
//!            An append writes its records after everything already in
//!            the file, previous trailer included.
//!            A file can carry dead trailers until `compact`.
//! [M bytes]  trailer: zstd-compressed binary encoding of
//!            { transaction_offsets: [offset, ...] }
//!            (see `TaleMeta::encode`), where the header says
//! ```
//!
//! ## Durability
//!
//! An append never truncates and never overwrites a record. It appends
//! records and a new trailer, syncs them, then rewrites the header to point
//! at the new trailer and syncs again. A crash anywhere before the header
//! lands leaves the old header pointing at the old trailer, which is still
//! intact. The file reads back exactly as it was. The cost is one dead
//! trailer per append, reclaimed by `compact`. A full rewrite goes to a
//! file beside the tale and is renamed over it. A crash leaves either
//! the old file or the new one.
//!
//! There is no checksum field. The id is the hash of the payload, and
//! `CommandSource::OnDisk::get` rechecks it on decode. The root is the one
//! record with no parent, and there must be exactly one.
//!
//! Nothing here takes a lock. The caller is a `TaleWriter`, which holds the
//! file's exclusive lock for as long as it is open. The records under
//! its `OnDisk` offsets never move while it writes.
//!
//! Format constants, the codec and the write side live here. The read side
//! lives in `deserialize.rs`.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use crate::command::{read_u64, write_u64};
use crate::error::{Result, TaleError};
use crate::source::CommandSource;
use crate::store::with_suffix;
use crate::tale::Tale;
use crate::transaction::Transaction;
use crate::transaction::TransactionId;

pub(crate) const MAGIC: &[u8; 4] = b"TALE";
/// Bumped whenever the on-disk format changes in a way older code cannot
/// read. `Header::decode` rejects a mismatch with a clear message, rather
/// than an opaque decode error further in.
///
/// Bumped to 2 when a transaction's payload grew a length-prefixed message
/// ahead of its commands.
pub(crate) const FORMAT_VERSION: u8 = 2;
const RESERVED: [u8; 4] = [FORMAT_VERSION, 0, 0, 0];
/// magic(4) + reserved(4) + unused(8) + meta_start(8) + meta_len(8)
pub(crate) const HEADER_LEN: u64 = 4 + 4 + 8 + 8 + 8;

/// id(32) + payload_len(8) + parent_id(32)
pub(crate) const RECORD_HEADER_LEN: u64 = 32 + 8 + 32;

/// Sentinel id for a root's absent parent, since no real hash produces an
/// all-ones digest.
pub(crate) const NO_PARENT_ID: TransactionId =
    TransactionId::from_bytes([0xFF; TransactionId::LEN]);

/// The fixed-size file header.
///
/// `meta_start` and `meta_len` locate the trailer. A header whose
/// `meta_start` is zero is a placeholder from a write that never finished.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Header {
    pub(crate) meta_start: u64,
    pub(crate) meta_len: u64,
}

impl Header {
    fn encode(&self) -> [u8; HEADER_LEN as usize] {
        let mut out = [0u8; HEADER_LEN as usize];
        out[0..4].copy_from_slice(MAGIC);
        out[4..8].copy_from_slice(&RESERVED);
        out[16..24].copy_from_slice(&self.meta_start.to_le_bytes());
        out[24..32].copy_from_slice(&self.meta_len.to_le_bytes());
        out
    }

    /// Decodes a header, validating its magic bytes and version.
    pub(crate) fn decode(bytes: &[u8; HEADER_LEN as usize]) -> Result<Self> {
        if &bytes[0..4] != MAGIC {
            return Err(TaleError::corrupt("not a tale file: bad magic bytes"));
        }
        let version = bytes[4];
        if version != FORMAT_VERSION {
            return Err(TaleError::corrupt(format!(
                "unsupported tale file format version {version} (this build supports version {FORMAT_VERSION})"
            )));
        }
        let field = |at: usize| u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap());
        let header = Self {
            meta_start: field(16),
            meta_len: field(24),
        };
        if header.meta_start < HEADER_LEN {
            return Err(TaleError::corrupt(
                "tale has no trailer, its first write never finished",
            ));
        }
        Ok(header)
    }
}

/// The trailer's decoded contents, enough to find every record without a
/// second copy of the records.
pub(crate) struct TaleMeta {
    /// Absolute byte offset of each transaction record's header.
    pub(crate) transaction_offsets: Vec<u64>,
}

/// The origin of a record's payload bytes on write.
enum BlobSource {
    /// Bytes already in memory, a freshly encoded payload.
    Bytes(Vec<u8>),
    /// A byte range in an existing file.
    /// The bytes are streamed instead of buffered as one block.
    File {
        path: PathBuf,
        offset: u64,
        len: u64,
    },
}

/// Writes a whole tale to a file beside `path`, then renames it over
/// `path`.
///
/// A crash before the rename leaves `path` as it was, and one after leaves
/// the complete new file. Returns where every record landed, for a caller
/// that keeps using `tale` to `relocate` it. The caller holds the exclusive
/// lock, which also keeps the temporary name its own.
pub(crate) fn replace(path: &Path, tale: &Tale, level: i32) -> Result<Vec<Relocation>> {
    let tmp = with_suffix(path, ".tmp");
    let relocations = match write_new(&tmp, tale, level) {
        Ok(relocations) => relocations,
        Err(e) => {
            // Best effort, since if the cleanup fails too, the write error
            // is the one worth reporting.
            let _ = fs::remove_file(&tmp);
            return Err(e);
        }
    };
    fs::rename(&tmp, path).map_err(TaleError::io(format!(
        "failed to replace {}",
        path.display()
    )))?;
    sync_parent(path)?;
    Ok(relocations)
}

/// Writes a tale to a brand-new file at `path`, one record at a time.
fn write_new(path: &Path, tale: &Tale, level: i32) -> Result<Vec<Relocation>> {
    let file = File::create(path).map_err(TaleError::io(format!(
        "failed to create {}",
        path.display()
    )))?;
    let mut writer = BufWriter::new(file);

    // A placeholder until the trailer's position is known. `Header::decode`
    // rejects it, so that an unfinished file never reads as an empty tale.
    let placeholder = Header {
        meta_start: 0,
        meta_len: 0,
    };
    writer
        .write_all(&placeholder.encode())
        .map_err(TaleError::io("failed to write tale header"))?;
    let (relocations, meta_start, meta_len) =
        write_tale(tale, &mut writer, false, HEADER_LEN, level)?;
    commit_header(
        &mut writer,
        Header {
            meta_start,
            meta_len,
        },
        path,
    )?;
    Ok(relocations)
}

/// Adds a tale's new transactions to the existing file at `path`, without
/// rewriting anything already there.
///
/// A writer's tale points into its own file.
/// Existing `OnDisk` transactions keep their offsets.
/// New transactions are appended and receive new offsets.
/// A new trailer covers all transactions.
pub(crate) fn append(path: &Path, tale: &mut Tale, level: i32) -> Result<()> {
    let file = OpenOptions::new()
        .write(true)
        .open(path)
        .map_err(TaleError::io(format!(
            "failed to open {} for writing",
            path.display()
        )))?;
    // Everything already in the file stays, including the old trailer and any
    // torn tail. New records go after it and cannot damage the current header.
    let data_start = file
        .metadata()
        .map_err(TaleError::io(format!("failed to stat {}", path.display())))?
        .len();
    let mut writer = BufWriter::new(file);
    writer
        .seek(SeekFrom::Start(data_start))
        .map_err(TaleError::io(format!("failed to seek {}", path.display())))?;

    let (relocations, meta_start, meta_len) =
        write_tale(tale, &mut writer, true, data_start, level)?;
    commit_header(
        &mut writer,
        Header {
            meta_start,
            meta_len,
        },
        path,
    )?;

    relocate(tale, path, relocations);
    Ok(())
}

/// Repoints every freshly written transaction to `CommandSource::OnDisk` at
/// its location in the file at `path`.
pub(crate) fn relocate(tale: &mut Tale, path: &Path, relocations: Vec<Relocation>) {
    for r in relocations {
        tale.relocate(
            r.id,
            CommandSource::on_disk(path.to_path_buf(), r.offset, r.len, r.id, r.parent),
        );
    }
}

/// Makes what was written reachable, by syncing the data, rewriting the
/// header to point at the new trailer, then syncing that.
///
/// Two syncs, because the order matters. The pointer must never reach the
/// disk before the bytes it points at.
fn commit_header(writer: &mut BufWriter<File>, header: Header, path: &Path) -> Result<()> {
    let sync = |writer: &mut BufWriter<File>| -> Result<()> {
        writer
            .flush()
            .map_err(TaleError::io(format!("failed to flush {}", path.display())))?;
        writer
            .get_ref()
            .sync_all()
            .map_err(TaleError::io(format!("failed to sync {}", path.display())))
    };
    sync(writer)?;
    writer
        .seek(SeekFrom::Start(0))
        .map_err(TaleError::io(format!("failed to seek {}", path.display())))?;
    writer
        .write_all(&header.encode())
        .map_err(TaleError::io("failed to write tale header"))?;
    sync(writer)
}

/// Makes a rename durable, by syncing the directory that records it.
#[cfg(unix)]
fn sync_parent(path: &Path) -> Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    File::open(dir)
        .and_then(|dir| dir.sync_all())
        .map_err(TaleError::io(format!("failed to sync {}", dir.display())))
}

/// Windows cannot open a directory as a `File`, so there is nothing to sync.
#[cfg(not(unix))]
fn sync_parent(_: &Path) -> Result<()> {
    Ok(())
}

/// Where a freshly written record ended up, so that its `CommandSource` can
/// be repointed there.
///
/// Only for records actually written, since a reused one is already
/// `OnDisk`.
pub(crate) struct Relocation {
    id: TransactionId,
    parent: Option<TransactionId>,
    offset: u64,
    len: u64,
}

/// Writes every transaction's record from `cursor`, then the trailer
/// describing where they all are. With `reuse`, an `OnDisk` transaction is
/// already in the file being written, so only its offset goes in the
/// trailer.
///
/// Returns where every fresh record landed, plus the trailer's start and
/// length for the header.
fn write_tale(
    tale: &Tale,
    writer: &mut BufWriter<File>,
    reuse: bool,
    mut cursor: u64,
    level: i32,
) -> Result<(Vec<Relocation>, u64, u64)> {
    let mut transaction_offsets = Vec::new();
    let mut relocations = Vec::new();

    for transaction in topological_order(tale) {
        let (record_offset, relocation) =
            write_record(writer, transaction, reuse, &mut cursor, level)?;
        transaction_offsets.push(record_offset);
        if let Some(relocation) = relocation {
            relocations.push(relocation);
        }
    }

    let meta_start = cursor;
    let meta_len = write_trailer(writer, transaction_offsets)?;
    Ok((relocations, meta_start, meta_len))
}

/// Writes one transaction's record, or with `reuse` reports the offset of
/// one already in the file.
///
/// Returns the record's byte offset, and advances `cursor` past anything
/// newly written.
fn write_record(
    writer: &mut BufWriter<File>,
    transaction: &Transaction,
    reuse: bool,
    cursor: &mut u64,
    level: i32,
) -> Result<(u64, Option<Relocation>)> {
    let (source, payload_len) = match &transaction.payload {
        CommandSource::OnDisk { offset, .. } if reuse => {
            let start = offset
                .checked_sub(RECORD_HEADER_LEN)
                .expect("on-disk offsets always follow a record header");
            return Ok((start, None));
        }
        // Copied raw, at its original compression.
        CommandSource::OnDisk {
            path, offset, len, ..
        } => (
            BlobSource::File {
                path: path.clone(),
                offset: *offset,
                len: *len,
            },
            *len,
        ),
        CommandSource::Loaded(_) => {
            let bytes = transaction.payload.encode(level)?;
            let payload_len = bytes.len() as u64;
            (BlobSource::Bytes(bytes), payload_len)
        }
    };

    let record_start = *cursor;
    write_record_header(writer, transaction.id, payload_len, &transaction.parent)?;
    *cursor += RECORD_HEADER_LEN;
    let payload_offset = *cursor;
    write_blob(writer, cursor, source)?;

    Ok((
        record_start,
        Some(Relocation {
            id: transaction.id,
            parent: transaction.parent,
            offset: payload_offset,
            len: payload_len,
        }),
    ))
}

/// Writes the metadata trailer, the compressed record offsets, and returns
/// its length for the header.
fn write_trailer(writer: &mut BufWriter<File>, transaction_offsets: Vec<u64>) -> Result<u64> {
    let meta = TaleMeta {
        transaction_offsets,
    };
    let encoded = meta.encode();
    let meta_bytes = zstd::stream::encode_all(&encoded[..], 0)
        .map_err(TaleError::io("failed to compress tale metadata"))?;

    writer
        .write_all(&meta_bytes)
        .map_err(TaleError::io("failed to write tale metadata"))?;
    Ok(meta_bytes.len() as u64)
}

/// Writes one transaction record's fixed-size header.
fn write_record_header(
    writer: &mut impl Write,
    id: TransactionId,
    payload_len: u64,
    parent: &Option<TransactionId>,
) -> Result<()> {
    let mut header = Vec::with_capacity(RECORD_HEADER_LEN as usize);
    header.extend_from_slice(&encode_id(id));
    write_u64(&mut header, payload_len);
    header.extend_from_slice(&encode_parent_id(parent));
    writer
        .write_all(&header)
        .map_err(TaleError::io("failed to write transaction record"))
}

/// Encodes a transaction id as its raw digest bytes.
fn encode_id(id: TransactionId) -> [u8; TransactionId::LEN] {
    *id.as_bytes()
}

/// Encodes a parent id, as `NO_PARENT_ID` for the root's `None`.
fn encode_parent_id(parent: &Option<TransactionId>) -> [u8; TransactionId::LEN] {
    encode_id(parent.unwrap_or(NO_PARENT_ID))
}

/// Decodes a transaction id from its raw digest bytes.
pub(crate) fn decode_id(bytes: &[u8]) -> TransactionId {
    TransactionId::from_bytes(bytes[0..TransactionId::LEN].try_into().unwrap())
}

/// Decodes a parent id, turning `NO_PARENT_ID` back into `None`.
pub(crate) fn decode_parent_id(bytes: &[u8]) -> Option<TransactionId> {
    let id = decode_id(bytes);
    if id == NO_PARENT_ID { None } else { Some(id) }
}

/// Writes `source`'s bytes at `cursor`, and advances `cursor` past them.
///
/// An on-disk source is streamed across rather than buffered whole.
fn write_blob(writer: &mut impl Write, cursor: &mut u64, source: BlobSource) -> Result<u64> {
    match source {
        BlobSource::Bytes(bytes) => {
            let len = bytes.len() as u64;
            writer
                .write_all(&bytes)
                .map_err(TaleError::io("failed to write blob"))?;
            *cursor += len;
            Ok(len)
        }
        BlobSource::File { path, offset, len } => {
            let mut file = File::open(&path)
                .map_err(TaleError::io(format!("failed to open {}", path.display())))?;
            file.seek(SeekFrom::Start(offset))
                .map_err(TaleError::io(format!("failed to seek {}", path.display())))?;
            io::copy(&mut file.take(len), writer).map_err(TaleError::io(format!(
                "failed to copy from {}",
                path.display()
            )))?;
            *cursor += len;
            Ok(len)
        }
    }
}

/// Returns every transaction parent-first, so that a child's record follows
/// an already-written parent.
fn topological_order(tale: &Tale) -> Vec<&Transaction> {
    let mut order = Vec::with_capacity(tale.transaction_count());
    let mut stack = vec![tale.root()];
    while let Some(id) = stack.pop() {
        if let Some(transaction) = tale.get(id) {
            order.push(transaction);
        }
        if let Ok(children) = tale.children(id) {
            stack.extend(children.iter().cloned());
        }
    }
    order
}

impl TaleMeta {
    fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        write_u64(&mut out, self.transaction_offsets.len() as u64);
        for offset in &self.transaction_offsets {
            write_u64(&mut out, *offset);
        }
        out
    }

    pub(crate) fn decode(buf: &[u8]) -> Result<Self> {
        let mut pos = 0;
        let tx_count = read_u64(buf, &mut pos)? as usize;
        // `tx_count` comes from a possibly untrusted trailer, so the `Vec`
        // grows as offsets decode rather than preallocating for it.
        let mut transaction_offsets = Vec::new();
        for _ in 0..tx_count {
            transaction_offsets.push(read_u64(buf, &mut pos)?);
        }
        Ok(TaleMeta {
            transaction_offsets,
        })
    }
}
