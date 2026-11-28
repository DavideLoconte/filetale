//! Where a transaction's commands live, in memory or on disk.
//!
//! Commands stay off the heap until something replays them, then live in a
//! small bounded `DiskCache`. One cache per `Tale`, so a valid entry in one
//! tale can never mask a corrupt file in another.

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::command::{Command, read_blob, write_blob};
use crate::error::{Result, TaleError};
use crate::transaction::TransactionId;

/// A transaction's message and commands, decoded together since both come
/// from the same payload blob. Cheap to clone: both fields are refcounted.
#[derive(Debug, Clone)]
pub(crate) struct Payload {
    pub(crate) message: Arc<str>,
    pub(crate) commands: Arc<[Command]>,
}

/// A bounded cache of decoded payloads, keyed by transaction id.
///
/// Owned by a single `Tale`, with its capacity fixed at construction.
pub(crate) struct DiskCache {
    entries: HashMap<TransactionId, Payload>,
    max_keys: usize,
}

impl DiskCache {
    pub(crate) fn new(max_keys: usize) -> Self {
        Self {
            entries: HashMap::new(),
            max_keys,
        }
    }

    fn get(&self, id: TransactionId) -> Option<Payload> {
        self.entries.get(&id).cloned()
    }

    /// Caches the payload of a transaction, evicting an arbitrary entry
    /// when the cache is full.
    fn insert(&mut self, id: TransactionId, payload: Payload) {
        if !self.entries.contains_key(&id)
            && self.entries.len() >= self.max_keys
            && let Some(&victim) = self.entries.keys().next()
        {
            self.entries.remove(&victim);
        }
        self.entries.insert(id, payload);
    }
}

/// The origin of a transaction's commands.
///
/// `get` returns an owned `Arc<[Command]>` rather than a borrow of `&self`,
/// which is what keeps `CommandSource`, `Transaction` and `Tale` all `Sync`.
#[derive(Debug)]
pub(crate) enum CommandSource {
    /// Already in memory, and immutable once built.
    Loaded(Payload),
    /// A byte range in a file, read and checked on first access.
    ///
    /// `id` and `parent` belong to the owning transaction.
    OnDisk {
        path: PathBuf,
        offset: u64,
        len: u64,
        id: TransactionId,
        parent: Option<TransactionId>,
    },
}

impl CommandSource {
    pub(crate) fn loaded(message: impl Into<Arc<str>>, commands: Vec<Command>) -> Self {
        Self::Loaded(Payload {
            message: message.into(),
            commands: Arc::from(commands),
        })
    }

    pub(crate) fn on_disk(
        path: PathBuf,
        offset: u64,
        len: u64,
        id: TransactionId,
        parent: Option<TransactionId>,
    ) -> Self {
        Self::OnDisk {
            path,
            offset,
            len,
            id,
            parent,
        }
    }

    /// Returns the message and commands, filling the cache on the first read
    /// from disk.
    pub(crate) fn get(&self, cache: &Mutex<DiskCache>) -> Result<Payload> {
        match self {
            CommandSource::Loaded(payload) => Ok(payload.clone()),
            CommandSource::OnDisk {
                path,
                offset,
                len,
                id,
                parent,
            } => {
                if let Some(payload) = cache.lock().unwrap().get(*id) {
                    return Ok(payload);
                }
                // Decoding happens outside the lock. A concurrent first
                // access decodes twice, which is harmless since both
                // results match.
                let payload = read_range(path, *offset, *len)
                    .and_then(|bytes| decompress(&bytes))
                    .and_then(|raw| decode(&raw))
                    .and_then(|(message, commands)| {
                        if crate::transaction::compute_id(parent, &message, &commands) == *id {
                            Ok(Payload {
                                message: Arc::from(message),
                                commands: Arc::from(commands),
                            })
                        } else {
                            Err(TaleError::corrupt(format!(
                                "transaction {id} failed integrity check"
                            )))
                        }
                    })?;
                cache.lock().unwrap().insert(*id, payload.clone());
                Ok(payload)
            }
        }
    }

    /// Returns the bytes to write to storage, as one compressed frame.
    ///
    /// An on-disk source is copied raw, keeping its original compression.
    pub(crate) fn encode(&self, level: i32) -> Result<Vec<u8>> {
        match self {
            CommandSource::OnDisk {
                path, offset, len, ..
            } => read_range(path, *offset, *len),
            CommandSource::Loaded(payload) => {
                let mut raw = Vec::new();
                write_blob(&mut raw, &payload.message);
                raw.extend_from_slice(&(payload.commands.len() as u32).to_le_bytes());
                for command in payload.commands.iter() {
                    command.encode(&mut raw);
                }
                zstd::stream::encode_all(&raw[..], level)
                    .map_err(TaleError::io("failed to compress transaction payload"))
            }
        }
    }
}

/// Decompresses one zstd frame under a ceiling on the output size.
///
/// A frame's compressed size is bounded by the file, its decompressed size
/// is not, and 256 MiB of zeros is an 8 KB frame. Reads one byte past the
/// ceiling, so that hitting the limit is distinguishable from landing on it.
/// The ceiling is 256x the frame, floor 16 MiB. Raise it if real text
/// ever compresses harder than that.
pub(crate) fn decompress(compressed: &[u8]) -> Result<Vec<u8>> {
    let limit = (compressed.len() as u64).saturating_mul(256).max(16 << 20);
    let mut out = Vec::new();
    zstd::stream::Decoder::new(compressed)
        .and_then(|decoder| decoder.take(limit + 1).read_to_end(&mut out))
        .map_err(|e| TaleError::corrupt(format!("failed to decompress: {e}")))?;
    if out.len() as u64 > limit {
        return Err(TaleError::corrupt(format!(
            "a {}-byte frame decompresses past {limit} bytes, refusing to trust it",
            compressed.len()
        )));
    }
    Ok(out)
}

/// Decodes a payload's message, then its commands.
fn decode(encoded: &[u8]) -> Result<(String, Vec<Command>)> {
    let mut pos = 0;
    let message = read_blob(encoded, &mut pos)?;
    let count_bytes = encoded
        .get(pos..pos + 4)
        .ok_or_else(|| TaleError::corrupt("commands buffer too short for count prefix"))?;
    let count = u32::from_le_bytes(count_bytes.try_into().unwrap()) as usize;
    pos += 4;
    // `count` comes from a possibly-untrusted file, so let the `Vec`
    // grow as commands decode rather than preallocate for it.
    let mut commands = Vec::new();
    for _ in 0..count {
        commands.push(Command::decode(encoded, &mut pos)?);
    }
    Ok((message, commands))
}

/// Reads an exact byte range out of a file.
fn read_range(path: &Path, offset: u64, len: u64) -> Result<Vec<u8>> {
    let mut file =
        File::open(path).map_err(TaleError::io(format!("failed to open {}", path.display())))?;
    file.seek(SeekFrom::Start(offset))
        .map_err(TaleError::io(format!("failed to seek {}", path.display())))?;
    let mut bytes = vec![0u8; len as usize];
    file.read_exact(&mut bytes)
        .map_err(TaleError::io(format!("failed to read {}", path.display())))?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The cache must never grow past its capacity.
    #[test]
    fn disk_cache_stays_bounded() {
        const MAX_KEYS: usize = 4;
        let mut cache = DiskCache::new(MAX_KEYS);
        for byte in 0..(MAX_KEYS as u8 * 3) {
            let id = TransactionId::from_bytes([byte; 32]);
            let payload = Payload {
                message: Arc::from(""),
                commands: Arc::from(Vec::<Command>::new()),
            };
            cache.insert(id, payload);
            assert!(cache.entries.len() <= MAX_KEYS);
        }
        assert_eq!(cache.entries.len(), MAX_KEYS);
    }

    #[test]
    fn decompress_refuses_a_bomb_and_passes_real_data() {
        let bomb = zstd::stream::encode_all(&vec![0u8; 64 << 20][..], 3).unwrap();
        assert!(bomb.len() < 100_000, "{} bytes", bomb.len());
        assert!(matches!(decompress(&bomb), Err(TaleError::Corrupt(_))));

        let text: Vec<u8> = (0..100_000u32).flat_map(|i| i.to_le_bytes()).collect();
        let packed = zstd::stream::encode_all(&text[..], 3).unwrap();
        assert_eq!(decompress(&packed).unwrap(), text);
    }
}
