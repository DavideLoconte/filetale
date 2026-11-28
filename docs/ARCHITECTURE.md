# Architecture

Filetale is a versioned store for a single text document. A `Tale` is a tree
of transactions: each transaction has at most one parent and contains an
ordered list of commands. Branches share history until they diverge.

```text
                 root
                   |
                 tx A
                /    \
             tx B    tx C
```

A transaction does not store a complete document snapshot. `checkout`
reconstructs the text by applying commands from the root. Each reconstructed
line also carries its history, which is used by `blame`.

Lines are split only on `\n`. A `\r` remains part of the text, and a trailing
newline produces a trailing empty line. Empty text represents zero lines.

## Module map

| Module | Responsibility |
| --- | --- |
| `src/lib.rs` | Public crate facade, exports, and internal tests. |
| `src/tale.rs` | In-memory model, transaction tree, `Tale` API, add validation, text commits, pruning, and reachability checks. |
| `src/transaction.rs` | Internal `Transaction`, `TransactionId`, ID conversion, and hash calculation. |
| `src/command.rs` | `Add`, `Del`, and `Upd` commands, read-only command views, and binary encoding of command fields. |
| `src/diff.rs` | Line diff used by `Tale::commit`; produces `Add` and `Del` commands. |
| `src/checkout.rs` | Command replay, `Checkout` snapshots, per-line history, and replay cache. |
| `src/source.rs` | In-memory or on-disk payload sources, lazy decoding, integrity checks, and decoded-payload cache. |
| `src/serialize.rs` | `.tale` format encoding, append/replace writes, and compaction. |
| `src/deserialize.rs` | Header, trailer, and record reading; creates on-disk transactions. |
| `src/store.rs` | `TaleReader`/`TaleWriter` handles, sidecar locks, path resolution, and persistence coordination. |
| `src/config.rs`, `src/error.rs` | Cache/compression/lock options and public errors. |
| `src/bin/tale/main.rs` | `tale` CLI, an adapter over the Rust API; built only with the `cli` feature. |
| `bindings/python/src/lib.rs` | PyO3 bindings that translate Rust types, errors, and methods to the Python API. |

`Tale` is the center of the data model, not the owner of the file format.
Persistence goes through `TaleReader` and `TaleWriter`, which in turn use
`deserialize`, `serialize`, and `source`.

## Main flows

### Creating a transaction

1. `Tale::add` looks up the complete parent ID in the tree.
2. It creates an immutable transaction. Its ID is computed from the parent
   bytes (or the root tag), the message, and the commands.
3. It reconstructs the parent's state and applies the commands. If a command
   is invalid for that document, the operation fails and the transaction is
   not inserted.
4. It updates the `transactions` and `children` indexes, then caches the
   resulting replay.

Identical IDs mean identical transactions: repeating the same parent,
message, and commands returns the existing ID. The message is therefore
part of the transaction identity, not just metadata.

`Tale::commit` first checks out the parent, computes a line diff, and
delegates insertion to `add`. Text identical to the parent creates no
transaction and discards the new message. The current diff uses an LCS table
over the changed region, so time and memory are quadratic in the size of that
region.

### Checkout and blame

`Tale::checkout` delegates to `Tale::replay`:

1. It checks that the transaction exists.
2. It looks for a complete replay in the cache.
3. It walks the parent chain back to the root.
4. It applies commands in root-first order while tracking document text and
   line origins in parallel.
5. It returns an immutable, shared snapshot.

`Add` assigns the new line's creator. `Del` removes the line and its history.
`Upd` preserves the creator and appends the transaction ID to the update
history (at most once per transaction). `Upd` ranges count Unicode
characters, not bytes.

Each `Tale` owns two caches: `DiskCache` holds decoded payloads, and
`CheckoutCache` holds reconstructed documents and origins. The first is
bounded by transaction count, the second by the number of complete
documents. Defaults are defined in `config.rs`.

### Reading and writing files

`TaleReader::open` acquires a shared lock and loads the tree structure
without decoding every command. `TaleWriter::open` acquires an exclusive
lock. Both handles dereference to `Tale`. The lock is held on
`<path>.lock`, not on the data file, and remains held until the handle is
dropped.

Transaction payloads are read and verified on first access.
`CommandSource::OnDisk` stores a path, offset, and length; lazy decoding
checks that the payload hashes to the recorded ID. `verify` forces every
payload to be read and checked.

- `TaleWriter::save` appends new records and a new trailer; it does not
  rewrite existing records or reclaim space from pruned transactions.
- `TaleWriter::compact` writes only the history still present in memory to
  an adjacent temporary file, then renames it over the current file.
- `TaleWriter::create` writes/replaces a complete file and remains open with
  the supplied `Tale`.

Serialization is implemented in `serialize.rs`; loading is implemented in
`deserialize.rs`. `store.rs` coordinates handles and locks. Changes to an
in-memory `Tale` become persistent only through `save` or `compact`.

## Current `.tale` format

The current format version is `2` (constants in `serialize.rs`):

```text
[header: 32 bytes]
[record][record]...
[compressed trailer]
```

- The header contains the `TALE` magic, version, and trailer offset/length.
- Each record contains an ID (32 bytes), payload length, parent ID (32
  bytes; all `0xFF` for the root), and payload.
- The payload is a single Zstandard frame containing a length-prefixed
  message, a command count, and encoded commands.
- The compressed trailer contains record offsets. The header selects the
  active trailer; earlier appends may leave inactive trailers behind.

An append writes data and a trailer, syncs them, updates the header, then
syncs again. A crash before the header update leaves the previous trailer
reachable. Compaction writes a new file and renames it, leaving either the
old or new file after a crash. There is no separate checksum: payload
integrity is checked by recomputing the BLAKE3 ID and comparing it with the
record ID.

Changes to the layout, command encoding, message, or ID calculation can
break existing files or ID stability. Before making such a change, determine
whether it is compatible; if not, explicitly design format versioning and
migration.

## Interface boundaries

- **Rust:** The API is exported from `lib.rs`; `Transaction`,
  `CommandSource`, and storage internals remain private to the crate.
- **IDs:** Rust methods take only `TransactionId`; the caller parses hex
  (`FromStr`) or bytes (`From<[u8; 32]>`, `TryFrom<&[u8]>`) beforehand.
  Python methods take the complete hex string. The CLI alone accepts unique hexadecimal prefixes and resolves them before
  calling the library.
- **CLI:** Parses arguments and formats output, then uses
  `TaleReader`/`TaleWriter`. The Cargo `cli` feature enables Clap and the
  binary.
- **Python:** PyO3 exposes the same operations using hexadecimal IDs and
  converts errors to Python exceptions. Some results, such as checkouts and
  command lists, are copied at the boundary because Python needs owned
  objects. Maturin builds the native `filetale` module.

Changes to model semantics should be checked in both Rust and Python;
changes to CLI commands should also be tested end-to-end with the `cli`
feature.

## Invariants to preserve during a refactor

1. There is exactly one root. Every other transaction has an existing
   parent, and the whole tree is reachable from the root without cycles.
2. An ID depends exactly on the parent, message, and unambiguous command
   encoding. The same transaction must continue to produce the same ID.
3. Commands are applied and validated against the document at their parent;
   a rejected transaction does not change the tree.
4. Every command must change the document. `Del` with `count == 0`, `Upd`
   that leaves the line identical, and a non-root transaction with no
   commands are rejected as `Inconsistent`, including on replay of a file.
   The root alone may be empty.
5. Document text and per-line history evolve together during replay.
   Previously returned snapshots remain unchanged after later edits.
6. On-disk payloads remain lazy and are verified when accessed; paths and
   offsets must be updated after replace/compact.
7. Append must publish the new trailer only after syncing the data before
   it. The sidecar lock file must not be removed on close.
8. Caches remain bounded and isolated per `Tale`; changing their strategy
   must not change observable results.

## Practical refactoring sequence

1. Establish a test baseline for Rust, CLI, and Python, and decide which
   behaviors, APIs, and file formats must remain compatible.
2. Separate pure algorithms (`diff`, command application, encoding) from
   orchestration first, while preserving the invariants above.
3. Keep the in-memory model, payload source, codec, and file/lock management
   distinct. In particular, `Tale` should not absorb file-format or
   filesystem details.
4. Migrate one responsibility at a time. Add round-trip, corruption,
   crash/atomicity, branching, prune/compact, and cache tests where the
   corresponding boundary changes.
5. Update Python bindings, CLI, and public documentation together; also
   check the README examples.

## Tests and useful entry points

| Area | Where to look |
| --- | --- |
| Rust model and public API | `tests/tale.rs`, unit tests in `src/lib.rs` and the modules |
| Documented examples | `tests/readme_snippets.rs` and Rust doctests |
| Persistence, locks, and format | Storage tests in `src/lib.rs`; `tests/tale.rs` |
| CLI | `tests/cli.rs` (requires `--features cli`) |
| Python bindings and packaging | `python/tests/test_filetale.py`, `bindings/python/`, `pyproject.toml` |
| Performance | `benches/volume.rs` |

Common verification commands:

```sh
cargo fmt --check
cargo test
cargo test --features cli
```

The Python suite requires the native module to be built/installed; use the
project's development workflow before running Python tests.
