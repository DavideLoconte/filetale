//! Reads a [`Tale`] back from a file written by `serialize.rs`.
//!
//! `load` reads the file header, seeks to the trailer it points at, then
//! reads one fixed-size header per transaction and no payload bytes.
//! Commands stay on-disk references, decoded lazily by `checkout`.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use crate::config::Config;
use crate::error::{Result, TaleError};
use crate::serialize::{
    HEADER_LEN, Header, RECORD_HEADER_LEN, TaleMeta, decode_id, decode_parent_id,
};
use crate::source::{CommandSource, decompress};
use crate::tale::Tale;
use crate::transaction::Transaction;
use crate::transaction::TransactionId;

/// The header fields of one transaction record, with its payload not yet
/// read. `load` turns each into a `CommandSource::OnDisk` reference.
struct RecordInfo {
    id: TransactionId,
    parent: Option<TransactionId>,
    payload_offset: u64,
    payload_len: u64,
}

/// Reads a tale from the file at `path`.
///
/// Only the trailer and the fixed-size headers reach memory, while commands
/// stay on disk. The caller holds the file's lock.
pub(crate) fn load(path: &Path, config: Config) -> Result<Tale> {
    let mut file =
        File::open(path).map_err(TaleError::io(format!("failed to open {}", path.display())))?;
    // Only `Corrupt` needs the path folded in, since `Io` already names its
    // file. A blanket rewrap would flatten the variant.
    let records = read_records(&mut file).map_err(|e| match e {
        TaleError::Corrupt(message) => TaleError::corrupt(format!("{}: {message}", path.display())),
        other => other,
    })?;

    let mut transactions = Vec::with_capacity(records.len());
    for record in records {
        transactions.push(Transaction {
            id: record.id,
            parent: record.parent,
            payload: CommandSource::on_disk(
                path.to_path_buf(),
                record.payload_offset,
                record.payload_len,
                record.id,
                record.parent,
            ),
        });
    }

    let root = find_root(&transactions)?;
    Tale::from_transactions(root, transactions, config)
}

/// Locates every transaction record in a tale file, through the trailer. No
/// payload bytes are read here.
fn read_records(file: &mut File) -> Result<Vec<RecordInfo>> {
    let (meta, meta_start) = locate_trailer(file)?;

    let mut records = Vec::with_capacity(meta.transaction_offsets.len());
    for record_offset in meta.transaction_offsets {
        records.push(read_record(file, record_offset, meta_start)?);
    }
    Ok(records)
}

/// Reads the header, seeks to the trailer it points at and decodes it.
///
/// Returns the metadata and the trailer's start offset, which callers need
/// No record can extend into this area.
fn locate_trailer(file: &mut File) -> Result<(TaleMeta, u64)> {
    let mut bytes = [0u8; HEADER_LEN as usize];
    file.read_exact(&mut bytes)
        .map_err(TaleError::io("failed to read tale header"))?;
    let header = Header::decode(&bytes)?;

    let total_len = file
        .seek(SeekFrom::End(0))
        .map_err(TaleError::io("failed to seek"))?;
    // Both fields come from the file.
    // Check the addition for overflow.
    if header
        .meta_start
        .checked_add(header.meta_len)
        .is_none_or(|end| end > total_len)
    {
        return Err(TaleError::corrupt(
            "tale header points past the end of the file",
        ));
    }

    file.seek(SeekFrom::Start(header.meta_start))
        .map_err(TaleError::io("failed to seek"))?;
    let mut meta_bytes = vec![0u8; header.meta_len as usize];
    file.read_exact(&mut meta_bytes)
        .map_err(TaleError::io("failed to read metadata"))?;
    let meta = decode_meta(&meta_bytes)?;

    Ok((meta, header.meta_start))
}

/// Reads the record header at `record_offset`, and checks that neither it
/// nor its payload spills into the trailer at `meta_start`.
fn read_record(file: &mut File, record_offset: u64, meta_start: u64) -> Result<RecordInfo> {
    // `record_offset` and `payload_len` both come from the file.
    // Check every addition for overflow.
    let payload_offset = record_offset.checked_add(RECORD_HEADER_LEN);
    if payload_offset.is_none_or(|end| end > meta_start) {
        return Err(TaleError::corrupt(
            "transaction record extends past the end of the tale",
        ));
    }
    let payload_offset = payload_offset.unwrap();
    file.seek(SeekFrom::Start(record_offset))
        .map_err(TaleError::io("failed to seek"))?;
    let mut record_header = [0u8; RECORD_HEADER_LEN as usize];
    file.read_exact(&mut record_header)
        .map_err(TaleError::io("failed to read transaction record"))?;
    let (id, payload_len, parent) = read_record_header(&record_header);

    if payload_offset
        .checked_add(payload_len)
        .is_none_or(|end| end > meta_start)
    {
        return Err(TaleError::corrupt(format!(
            "transaction {id} payload extends past the end of the tale"
        )));
    }
    Ok(RecordInfo {
        id,
        parent,
        payload_offset,
        payload_len,
    })
}

/// Decodes a record's fixed-size header, exactly `RECORD_HEADER_LEN` bytes.
fn read_record_header(header: &[u8]) -> (TransactionId, u64, Option<TransactionId>) {
    const ID: usize = TransactionId::LEN;
    let id = decode_id(&header[0..ID]);
    let payload_len = u64::from_le_bytes(header[ID..ID + 8].try_into().unwrap());
    let parent = decode_parent_id(&header[ID + 8..ID + 8 + ID]);
    (id, payload_len, parent)
}

/// Returns the single transaction with no parent. Fails on none, or on more
/// than one.
fn find_root(transactions: &[Transaction]) -> Result<TransactionId> {
    let mut roots = transactions.iter().filter(|t| t.parent.is_none());
    let root = roots.next().ok_or_else(|| {
        TaleError::corrupt("tale file has no root transaction (none with a null parent)")
    })?;
    if roots.next().is_some() {
        return Err(TaleError::corrupt(
            "tale file has more than one root transaction (more than one with a null parent)",
        ));
    }
    Ok(root.id)
}

/// Decompresses and decodes the trailer's metadata block.
fn decode_meta(compressed: &[u8]) -> Result<TaleMeta> {
    TaleMeta::decode(&decompress(compressed)?)
}
