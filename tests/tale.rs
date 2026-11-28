//! Integration tests, which exercise `tale` as an external consumer does.
//!
//! Compiled as its own crate against the public API only, so it can't
//! reach `pub(crate)` internals. Tests that need those live in
//! `src/lib.rs` instead.

use std::path::{Path, PathBuf};

use filetale::{
    Command, Config, LineHistory, Tale, TaleError, TaleReader, TaleWriter, TransactionId,
};

/// An id no tale will ever contain, since nothing hashes to all-0xde.
fn bogus_id() -> TransactionId {
    "de".repeat(32).parse().unwrap()
}

/// A per-test file under the temp dir, clear of any earlier run.
fn temp_path(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("tale_itest_{name}_{}.tale", std::process::id()));
    cleanup(&path);
    path
}

/// Removes a tale file and the lock file beside it, if present.
fn cleanup(path: &Path) {
    let _ = std::fs::remove_file(path);
    let _ = std::fs::remove_file(format!("{}.lock", path.display()));
}

#[test]
fn test_basic() {
    let tale = Tale::new(
        vec![Command::add(0, "line 1"), Command::add(1, "line 2")],
        "",
    )
    .unwrap();

    let doc = tale.checkout(tale.root()).unwrap();
    assert_eq!(doc.lines(), vec!["line 1", "line 2"]);
}

#[test]
fn test_from_text_matches_manual_adds() {
    let tale = Tale::from_text("line 1\nline 2", "");

    let manual = Tale::new(
        vec![Command::add(0, "line 1"), Command::add(1, "line 2")],
        "",
    )
    .unwrap();

    assert_eq!(
        tale.checkout(tale.root()).unwrap().lines(),
        vec!["line 1", "line 2"]
    );
    // Same commands, same parent (none), so the same stable id.
    assert_eq!(tale.root(), manual.root());
}

#[test]
fn test_empty_tale_round_trips() {
    let tale = Tale::empty("");
    let root_id = tale.root();
    assert!(tale.checkout(root_id).unwrap().is_empty());

    // A zero-command payload must survive the compress and integrity
    // path like any other.
    let path = temp_path("empty");
    drop(TaleWriter::create(&path, tale).unwrap());

    let reader = TaleReader::open(&path).unwrap();
    assert_eq!(reader.root(), root_id);
    assert!(reader.checkout(root_id).unwrap().is_empty());
    assert!(reader.verify().is_empty());

    drop(reader);
    cleanup(&path);
}

#[test]
fn test_chain() {
    let mut tale = Tale::new(vec![Command::add(0, "hello")], "").unwrap();
    let root_id = tale.root();

    let tx2_id = tale
        .add(root_id, vec![Command::add(1, "world")], "")
        .unwrap();

    let doc = tale.checkout(tx2_id).unwrap();
    assert_eq!(doc.lines(), vec!["hello", "world"]);
}

#[test]
fn test_delete() {
    let mut tale = Tale::new(
        vec![
            Command::add(0, "line 1"),
            Command::add(1, "line 2"),
            Command::add(2, "line 3"),
        ],
        "",
    )
    .unwrap();
    let root_id = tale.root();

    let tx2_id = tale.add(root_id, vec![Command::del(0, 2)], "").unwrap();

    let doc = tale.checkout(tx2_id).unwrap();
    assert_eq!(doc.lines(), vec!["line 3"]);
}

#[test]
fn test_update() {
    let mut tale = Tale::new(vec![Command::add(0, "hello world")], "").unwrap();
    let root_id = tale.root();

    let tx2_id = tale
        .add(root_id, vec![Command::upd(0, 0, 5, "goodbye")], "")
        .unwrap();

    let doc = tale.checkout(tx2_id).unwrap();
    assert_eq!(doc.lines(), vec!["goodbye world"]);
}

#[test]
fn test_delete_multiple() {
    let root_commands = (1..=5)
        .map(|i| Command::add(i - 1, format!("line{}", i)))
        .collect();
    let mut tale = Tale::new(root_commands, "").unwrap();
    let root_id = tale.root();

    let tx2_id = tale.add(root_id, vec![Command::del(1, 3)], "").unwrap();

    let doc = tale.checkout(tx2_id).unwrap();
    assert_eq!(doc.lines(), vec!["line1", "line5"]);
}

#[test]
fn test_stable_transaction_ids() {
    let mut tale = Tale::new(Vec::new(), "").unwrap();
    let root_id = tale.root();

    let commands = vec![Command::add(0, "hello")];
    let id1 = tale.add(root_id, commands.clone(), "").unwrap();
    assert_eq!(tale.parent(id1).unwrap(), Some(root_id));

    // The same (parent, commands) always gives the same id. Visible
    // through `add` alone, since a repeat call returns that id rather
    // than error or add a second node.
    let id2 = tale.add(root_id, commands, "").unwrap();
    assert_eq!(id1, id2);
    assert_eq!(tale.transaction_count(), 2);

    // Different commands, different id.
    let id3 = tale
        .add(root_id, vec![Command::add(0, "world")], "")
        .unwrap();
    assert_ne!(id1, id3);
}

#[test]
fn test_add_is_idempotent_and_does_not_duplicate_children() {
    let mut tale = Tale::new(Vec::new(), "").unwrap();
    let root_id = tale.root();

    let commands = vec![Command::add(0, "hello")];
    let id1 = tale.add(root_id, commands.clone(), "").unwrap();
    let id2 = tale.add(root_id, commands, "").unwrap();
    assert_eq!(id1, id2);

    // The second call must not have pushed a duplicate child entry.
    assert_eq!(tale.children(root_id).unwrap(), &[id1]);
    assert_eq!(tale.heads(), vec![id1]);
}

#[test]
fn test_add_rejects_unknown_parent() {
    let mut tale = Tale::new(Vec::new(), "").unwrap();
    let bogus_parent = bogus_id();
    assert!(
        tale.add(bogus_parent, vec![Command::add(0, "hello")], "")
            .is_err()
    );
}

#[test]
fn test_add_rejects_del_past_end_and_does_not_insert() {
    let mut tale = Tale::new(vec![Command::add(0, "line1")], "").unwrap();
    let root_id = tale.root();

    let err = tale.add(root_id, vec![Command::del(0, 5)], "").unwrap_err();
    assert!(
        err.to_string().contains("Del"),
        "error should explain what failed: {err}"
    );

    // The rejected transaction must not have been added.
    assert_eq!(tale.transaction_count(), 1);
    assert_eq!(tale.heads(), vec![root_id]);
}

#[test]
fn test_add_after_a_rejected_commit_on_the_same_parent_still_checks_out_correctly() {
    // A rejected commit on a head with a warm replay memo must leave the
    // next valid add on the same parent producing the right document.
    let mut tale = Tale::new(vec![Command::add(0, "line1")], "").unwrap();
    let root_id = tale.root();

    let head = tale
        .add(root_id, vec![Command::add(1, "line2")], "")
        .unwrap(); // warms the replay memo to `head`

    let err = tale.add(head, vec![Command::del(0, 99)], "").unwrap_err();
    assert!(err.to_string().contains("Del"));

    let next = tale.add(head, vec![Command::add(2, "line3")], "").unwrap();

    assert_eq!(
        tale.checkout(next).unwrap().lines(),
        vec!["line1", "line2", "line3"]
    );
    // The rejected transaction must not have been added.
    assert_eq!(tale.heads(), vec![next]);
}

#[test]
fn test_add_rejects_upd_on_nonexistent_line() {
    let mut tale = Tale::new(vec![Command::add(0, "line1")], "").unwrap();
    let root_id = tale.root();

    let err = tale
        .add(root_id, vec![Command::upd(3, 0, 1, "x")], "")
        .unwrap_err();
    assert!(
        err.to_string().contains("Upd"),
        "error should explain what failed: {err}"
    );
    assert_eq!(tale.transaction_count(), 1);
}

#[test]
fn test_upd_offsets_count_characters_not_bytes() {
    // "caff\u{e8}" is 5 characters but 6 bytes, so the accented one is
    // [4..5).
    let mut tale = Tale::new(vec![Command::add(0, "caff\u{e8}")], "").unwrap();
    let root_id = tale.root();

    let id = tale
        .add(root_id, vec![Command::upd(0, 4, 5, "e")], "")
        .unwrap();
    assert_eq!(tale.checkout(id).unwrap().lines(), vec!["caffe"]);

    // [4..6) runs past the 5 characters, and a reversed range is empty.
    for bad in [Command::upd(0, 4, 6, "e"), Command::upd(0, 3, 2, "e")] {
        let err = tale.add(root_id, vec![bad], "").unwrap_err();
        assert!(
            err.to_string().contains("Upd"),
            "error should explain what failed: {err}"
        );
    }
    assert_eq!(tale.transaction_count(), 2);

    // A four-byte emoji is one character too.
    let mut emoji = Tale::from_text("a\u{1f600}b", "");
    let id = emoji
        .add(emoji.root(), vec![Command::upd(0, 1, 2, "-")], "")
        .unwrap();
    assert_eq!(emoji.checkout(id).unwrap().lines(), vec!["a-b"]);
}

#[test]
fn test_add_rejects_del_whose_range_overflows() {
    // `position + count` overflows `usize`.
    let mut tale = Tale::new(vec![Command::add(0, "line1")], "").unwrap();
    let root_id = tale.root();

    let err = tale
        .add(root_id, vec![Command::del(usize::MAX, 1)], "")
        .unwrap_err();
    assert!(
        err.to_string().contains("Del"),
        "error should explain what failed: {err}"
    );
    assert_eq!(tale.transaction_count(), 1);
}

#[test]
fn test_add_rejects_a_position_past_the_end_instead_of_padding() {
    let mut tale = Tale::new(vec![Command::add(0, "line1")], "").unwrap();
    let root_id = tale.root();

    // Document has 1 line, so 3 is a gap. Padding it with blank lines would
    // let one command allocate an unbounded document.
    let err = tale
        .add(root_id, vec![Command::add(3, "line4")], "")
        .unwrap_err();
    assert!(
        err.to_string().contains("Add"),
        "error should explain what failed: {err}"
    );
    assert_eq!(tale.transaction_count(), 1);

    // `len` itself still appends, it is the last valid position.
    let appended = tale
        .add(root_id, vec![Command::add(1, "line2")], "")
        .unwrap();
    assert_eq!(
        tale.checkout(appended).unwrap().lines(),
        vec!["line1", "line2"]
    );
}

#[test]
fn test_new_rejects_inconsistent_root_commands() {
    // A root that opens with a Del has nothing to delete.
    assert!(Tale::new(vec![Command::del(0, 1)], "").is_err());
}

#[test]
fn test_create_and_open() {
    let mut tale = Tale::new(vec![Command::add(0, "line1")], "").unwrap();
    let root_id = tale.root();
    let tx2_id = tale
        .add(root_id, vec![Command::add(1, "line2")], "")
        .unwrap();

    let path = temp_path("create_open");
    drop(TaleWriter::create(&path, tale).unwrap());

    let reader = TaleReader::open(&path).unwrap();
    assert_eq!(
        reader.checkout(tx2_id).unwrap().lines(),
        vec!["line1", "line2"]
    );

    drop(reader);
    cleanup(&path);
}

#[test]
fn test_reopen_after_saving_a_transaction_sees_it() {
    let tale = Tale::new(vec![Command::add(0, "line1")], "").unwrap();
    let root_id = tale.root();

    let path = temp_path("append");
    drop(TaleWriter::create(&path, tale).unwrap());

    let mut writer = TaleWriter::open(&path).unwrap();
    let tx2_id = writer
        .add(root_id, vec![Command::add(1, "line2")], "")
        .unwrap();
    writer.save().unwrap();
    drop(writer);

    let reader = TaleReader::open(&path).unwrap();
    assert_eq!(
        reader.checkout(tx2_id).unwrap().lines(),
        vec!["line1", "line2"]
    );

    drop(reader);
    cleanup(&path);
}

#[test]
fn test_new_rejects_embedded_newline() {
    // `Add` inserts exactly one line. A `text` with a '\n' would become
    // a single entry holding two lines, which throws off every later
    // position. Validated at `new`, so no tale is ever built broken.
    assert!(Tale::new(vec![Command::add(0, "line1\nline2")], "").is_err());
}

#[test]
fn test_add_rejects_embedded_newline_in_upd() {
    let mut tale = Tale::new(vec![Command::add(0, "hello")], "").unwrap();
    let root_id = tale.root();

    assert!(
        tale.add(root_id, vec![Command::upd(0, 0, 5, "good\nbye")], "")
            .is_err()
    );
}

#[test]
fn test_blame_reports_creator() {
    let tale = Tale::new(vec![Command::add(0, "hello")], "").unwrap();
    let root_id = tale.root();

    let history = tale.checkout(root_id).unwrap().blame(0).unwrap();
    assert_eq!(history.created_by, root_id);
    assert!(history.updated_by.is_empty());
}

#[test]
fn test_blame_tracks_updates() {
    let mut tale = Tale::new(vec![Command::add(0, "hello")], "").unwrap();
    let root_id = tale.root();

    let tx2_id = tale
        .add(root_id, vec![Command::upd(0, 0, 5, "howdy")], "")
        .unwrap();

    let history = tale.checkout(tx2_id).unwrap().blame(0).unwrap();
    assert_eq!(history.created_by, root_id);
    assert_eq!(history.updated_by, vec![tx2_id]);
}

#[test]
fn test_blame_dedupes_repeated_updates_within_one_transaction() {
    let mut tale = Tale::new(vec![Command::add(0, "hello world")], "").unwrap();
    let root_id = tale.root();

    // Two `Upd`s on one line in the same transaction count once in
    // `updated_by`, not twice.
    let tx2_id = tale
        .add(
            root_id,
            vec![
                Command::upd(0, 0, 5, "howdy"),
                Command::upd(0, 6, 11, "planet"),
            ],
            "",
        )
        .unwrap();

    assert_eq!(tale.checkout(tx2_id).unwrap().lines(), vec!["howdy planet"]);
    let history = tale.checkout(tx2_id).unwrap().blame(0).unwrap();
    assert_eq!(history.created_by, root_id);
    assert_eq!(history.updated_by, vec![tx2_id]);
}

#[test]
fn test_blame_follows_line_through_position_shifts() {
    let mut tale = Tale::new(vec![Command::add(0, "line1")], "").unwrap();
    let root_id = tale.root();

    // tx2 inserts a new line above "line1", shifting it from position 0 to 1.
    let tx2_id = tale
        .add(root_id, vec![Command::add(0, "line0")], "")
        .unwrap();

    let tx3_id = tale
        .add(tx2_id, vec![Command::upd(1, 0, 5, "line1-edited")], "")
        .unwrap();

    assert_eq!(
        tale.checkout(tx3_id).unwrap().lines(),
        vec!["line0", "line1-edited"]
    );
    // Line 1 is the original root-created line, now edited by tx3. Its
    // history must have followed it rather than stay pinned to a slot.
    let history = tale.checkout(tx3_id).unwrap().blame(1).unwrap();
    assert_eq!(history.created_by, root_id);
    assert_eq!(history.updated_by, vec![tx3_id]);
    // Line 0 is untouched since creation.
    let history0 = tale.checkout(tx3_id).unwrap().blame(0).unwrap();
    assert_eq!(history0.created_by, tx2_id);
    assert!(history0.updated_by.is_empty());
}

#[test]
fn test_heads_are_transactions_with_no_children() {
    let mut tale = Tale::new(vec![Command::add(0, "line1")], "").unwrap();
    let root_id = tale.root();

    let tx2_id = tale
        .add(root_id, vec![Command::add(1, "line2")], "")
        .unwrap();

    let tx3_id = tale
        .add(tx2_id, vec![Command::add(2, "line3")], "")
        .unwrap();

    // A second child of root, a sibling branch to tx2.
    let tx2b_id = tale
        .add(root_id, vec![Command::add(1, "other")], "")
        .unwrap();

    // `heads` sorts, so no sorting needed on either side here.
    let mut expected = vec![tx3_id, tx2b_id];
    expected.sort_unstable();
    assert_eq!(tale.heads(), expected);
}

#[test]
fn test_verify_passes_on_untampered_file() {
    let tale = Tale::new(vec![Command::add(0, "line1")], "").unwrap();

    let path = temp_path("verify_ok");
    drop(TaleWriter::create(&path, tale).unwrap());

    let reader = TaleReader::open(&path).unwrap();
    assert!(reader.verify().is_empty());

    drop(reader);
    cleanup(&path);
}

#[test]
fn test_verify_detects_corrupted_payload() {
    let tale = Tale::new(vec![Command::add(0, "line1")], "").unwrap();
    let root_id = tale.root();

    let path = temp_path("verify_bad");
    drop(TaleWriter::create(&path, tale).unwrap());

    // Flip a byte inside the root record's payload. Offsets and trailer
    // stay intact, so the file still loads and only that transaction's
    // commands stop matching its id.
    {
        use std::io::{Read, Seek, SeekFrom, Write};
        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        // 32-byte file header (magic, version, unused bytes and the trailer
        // pointer), then the record header: id(32) + payload_len(8) +
        // parent id(32).
        let corrupt_offset = 32 + (32 + 8 + 32);
        file.seek(SeekFrom::Start(corrupt_offset)).unwrap();
        let mut byte = [0u8; 1];
        file.read_exact(&mut byte).unwrap();
        file.seek(SeekFrom::Start(corrupt_offset)).unwrap();
        file.write_all(&[byte[0] ^ 0xFF]).unwrap();
    }

    let reader = TaleReader::open(&path).unwrap();
    let failures = reader.verify();
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0].0, root_id);

    drop(reader);
    cleanup(&path);
}

#[test]
fn test_prune_removes_subtree_but_keeps_siblings() {
    let mut tale = Tale::new(vec![Command::add(0, "line1")], "").unwrap();
    let root_id = tale.root();

    let tx2_id = tale
        .add(root_id, vec![Command::add(1, "line2")], "")
        .unwrap();

    let tx3_id = tale
        .add(tx2_id, vec![Command::add(2, "line3")], "")
        .unwrap();

    let tx2b_id = tale
        .add(root_id, vec![Command::add(1, "other")], "")
        .unwrap();

    tale.prune(tx2_id).unwrap();

    assert!(tale.parent(tx2_id).is_err());
    assert!(tale.parent(tx3_id).is_err());
    assert!(tale.parent(root_id).is_ok());
    assert!(tale.parent(tx2b_id).is_ok());
    assert_eq!(tale.children(root_id).unwrap(), &[tx2b_id]);
    assert_eq!(tale.heads(), vec![tx2b_id]);
}

#[test]
fn test_commands_returns_a_transactions_own_commands() {
    let mut tale = Tale::new(vec![Command::add(0, "line1")], "").unwrap();
    let root_id = tale.root();

    let tx2_commands = vec![Command::add(1, "line2"), Command::del(0, 1)];
    let tx2_id = tale.add(root_id, tx2_commands.clone(), "").unwrap();

    assert_eq!(
        &*tale.commands(root_id).unwrap(),
        [Command::add(0, "line1")]
    );
    assert_eq!(&*tale.commands(tx2_id).unwrap(), tx2_commands.as_slice());
}

#[test]
fn test_commands_rejects_unknown_id() {
    let tale = Tale::new(Vec::new(), "").unwrap();
    let bogus_id = bogus_id();
    assert!(tale.commands(bogus_id).is_err());
}

#[test]
fn test_prune_rejects_root() {
    let mut tale = Tale::new(vec![Command::add(0, "line1")], "").unwrap();
    let root_id = tale.root();
    assert!(tale.prune(root_id).is_err());
}

#[test]
fn test_blame_rejects_out_of_bounds_line() {
    let tale = Tale::new(vec![Command::add(0, "hello")], "").unwrap();
    assert!(matches!(
        tale.checkout(tale.root()).unwrap().blame(5),
        Err(TaleError::LineNotFound { line: 5, len: 1 })
    ));
}

#[test]
fn test_repeated_saves_through_one_writer_append() {
    let tale = Tale::new(vec![Command::add(0, "line1")], "").unwrap();
    let root_id = tale.root();

    let path = temp_path("repeated_saves");
    let mut writer = TaleWriter::create(&path, tale).unwrap();
    let tx2_id = writer
        .add(root_id, vec![Command::add(1, "line2")], "")
        .unwrap();
    writer.save().unwrap();
    let tx3_id = writer
        .add(tx2_id, vec![Command::add(2, "line3")], "")
        .unwrap();
    writer.save().unwrap();
    drop(writer);

    let reader = TaleReader::open(&path).unwrap();
    assert_eq!(
        reader.checkout(tx3_id).unwrap().lines(),
        vec!["line1", "line2", "line3"]
    );
    assert!(reader.verify().is_empty());

    drop(reader);
    cleanup(&path);
}

#[test]
fn test_save_after_prune_stays_correct_but_does_not_shrink() {
    let mut tale = Tale::new(vec![Command::add(0, "line1")], "").unwrap();
    let root_id = tale.root();
    let tx2_id = tale
        .add(root_id, vec![Command::add(1, "line2")], "")
        .unwrap();

    let path = temp_path("save_prune");
    let mut writer = TaleWriter::create(&path, tale).unwrap();
    writer.prune(tx2_id).unwrap();
    writer.save().unwrap(); // append: still correct, just doesn't shrink the file
    drop(writer);

    let reader = TaleReader::open(&path).unwrap();
    assert!(reader.parent(tx2_id).is_err());
    assert_eq!(reader.checkout(root_id).unwrap().lines(), vec!["line1"]);

    drop(reader);
    cleanup(&path);
}

#[test]
fn test_compact_after_prune_shrinks_the_file() {
    // The same tale twice, since `create` takes the tale it writes.
    let build = || {
        let mut tale = Tale::new(vec![Command::add(0, "line1")], "").unwrap();
        let root_id = tale.root();
        let tx2_id = tale
            .add(root_id, vec![Command::add(1, "line2")], "")
            .unwrap();
        (tale, root_id, tx2_id)
    };
    let (tale, root_id, tx2_id) = build();

    // Same starting bytes on both paths.
    let saved_path = temp_path("saved_prune");
    let compacted_path = temp_path("compacted_prune");
    let mut saved = TaleWriter::create(&saved_path, tale).unwrap();
    let mut compacted = TaleWriter::create(&compacted_path, build().0).unwrap();

    saved.prune(tx2_id).unwrap();
    saved.save().unwrap(); // append: keeps tx2's orphaned bytes
    compacted.prune(tx2_id).unwrap();
    compacted.compact().unwrap(); // rewrite: drops them
    drop(saved);
    drop(compacted);

    let saved_len = std::fs::metadata(&saved_path).unwrap().len();
    let compacted_len = std::fs::metadata(&compacted_path).unwrap().len();
    assert!(
        compacted_len < saved_len,
        "compacted file ({compacted_len} bytes) should be smaller than the saved-only one ({saved_len} bytes)"
    );

    let reader = TaleReader::open(&compacted_path).unwrap();
    assert!(reader.parent(tx2_id).is_err());
    assert_eq!(reader.checkout(root_id).unwrap().lines(), vec!["line1"]);

    drop(reader);
    cleanup(&saved_path);
    cleanup(&compacted_path);
}

#[test]
fn test_a_writer_keeps_working_after_compact() {
    let tale = Tale::new(vec![Command::add(0, "line1")], "").unwrap();
    let root_id = tale.root();

    let path = temp_path("compact_then_save");
    let mut writer = TaleWriter::create(&path, tale).unwrap();
    let branch = writer
        .add(root_id, vec![Command::add(1, "branch")], "")
        .unwrap();
    writer.save().unwrap();
    writer.prune(branch).unwrap();
    writer.compact().unwrap();

    // Every record moved, so this reads them all back at their new offsets.
    assert!(writer.verify().is_empty());
    let next = writer
        .add(root_id, vec![Command::add(1, "line2")], "")
        .unwrap();
    writer.save().unwrap();
    drop(writer);

    let reader = TaleReader::open(&path).unwrap();
    assert!(reader.verify().is_empty());
    assert_eq!(reader.transaction_count(), 2);
    assert_eq!(
        reader.checkout(next).unwrap().lines(),
        vec!["line1", "line2"]
    );
    assert!(
        !Path::new(&format!("{}.tmp", path.display())).exists(),
        "compact left its temp file behind"
    );

    drop(reader);
    cleanup(&path);
}

#[test]
fn test_a_writer_excludes_every_other_handle_until_dropped() {
    let path = temp_path("lock_writer");
    let writer = TaleWriter::create(&path, Tale::from_text("hello", "")).unwrap();

    assert!(matches!(TaleWriter::open(&path), Err(TaleError::Locked(_))));
    assert!(matches!(TaleReader::open(&path), Err(TaleError::Locked(_))));
    assert!(matches!(
        TaleWriter::create(&path, Tale::empty("")),
        Err(TaleError::Locked(_))
    ));

    drop(writer);
    assert!(TaleReader::open(&path).is_ok());
    cleanup(&path);
}

#[test]
fn test_readers_share_a_file_but_exclude_a_writer() {
    let path = temp_path("lock_readers");
    drop(TaleWriter::create(&path, Tale::from_text("hello", "")).unwrap());

    let one = TaleReader::open(&path).unwrap();
    let two = TaleReader::open(&path).unwrap();
    assert_eq!(
        one.checkout(one.root()).unwrap().lines(),
        two.checkout(two.root()).unwrap().lines()
    );
    assert!(matches!(TaleWriter::open(&path), Err(TaleError::Locked(_))));

    drop(one);
    assert!(matches!(TaleWriter::open(&path), Err(TaleError::Locked(_))));
    drop(two);
    assert!(TaleWriter::open(&path).is_ok());
    cleanup(&path);
}

#[cfg(unix)]
#[test]
fn test_a_symlink_shares_the_lock_of_its_target() {
    let path = temp_path("lock_target");
    let link = temp_path("lock_link");
    let writer = TaleWriter::create(&path, Tale::from_text("hello", "")).unwrap();
    std::os::unix::fs::symlink(&path, &link).unwrap();

    assert!(matches!(TaleReader::open(&link), Err(TaleError::Locked(_))));

    drop(writer);
    cleanup(&link);
    cleanup(&path);
}

#[cfg(unix)]
#[test]
fn test_a_hard_linked_file_is_refused_unless_allowed() {
    // Each link has its own lock file, so two writers could both get in.
    let path = temp_path("hardlink_target");
    let link = temp_path("hardlink_link");
    drop(TaleWriter::create(&path, Tale::from_text("hello", "")).unwrap());
    std::fs::hard_link(&path, &link).unwrap();

    assert!(matches!(
        TaleReader::open(&path),
        Err(TaleError::HardLinked(_))
    ));
    assert!(matches!(
        TaleWriter::open(&link),
        Err(TaleError::HardLinked(_))
    ));
    assert!(matches!(
        TaleWriter::create(&path, Tale::empty("")),
        Err(TaleError::HardLinked(_))
    ));

    let allowed = Config {
        allow_hardlinks: true,
        ..Config::default()
    };
    assert!(TaleReader::open_with(&path, allowed).is_ok());
    assert!(TaleWriter::open_with(&link, allowed).is_ok());

    cleanup(&link);
    cleanup(&path);
}

#[test]
fn test_threads_contending_for_one_file_never_see_a_torn_tale() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;
    use std::time::Duration;

    // Threads in place of processes. Every open takes its own lock handle,
    // so they contend the same way processes do.
    let tale = Tale::new(vec![Command::add(0, "line1")], "").unwrap();
    let root_id = tale.root();
    let path = temp_path("concurrent");
    drop(TaleWriter::create(&path, tale).unwrap());

    let stop = Arc::new(AtomicBool::new(false));
    let readers: Vec<_> = (0..4)
        .map(|_| {
            let path = path.clone();
            let stop = Arc::clone(&stop);
            thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    match TaleReader::open(&path) {
                        Ok(reader) => {
                            assert!(reader.verify().is_empty());
                            assert_eq!(reader.checkout(root_id).unwrap()[0], "line1");
                        }
                        Err(TaleError::Locked(_)) => {}
                        Err(e) => panic!("open must never see a torn file: {e}"),
                    }
                    // Leaves gaps between reads, or the writer could starve.
                    thread::sleep(Duration::from_millis(1));
                }
            })
        })
        .collect();

    let mut written = 0;
    while written < 20 {
        let mut writer = match TaleWriter::open(&path) {
            Ok(writer) => writer,
            Err(TaleError::Locked(_)) => {
                thread::yield_now();
                continue;
            }
            Err(e) => panic!("{e}"),
        };
        writer
            .add(root_id, vec![Command::add(1, format!("line{written}"))], "")
            .unwrap();
        if written % 5 == 0 {
            writer.compact().unwrap();
        } else {
            writer.save().unwrap();
        }
        written += 1;
    }

    stop.store(true, Ordering::Relaxed);
    for reader in readers {
        reader.join().unwrap();
    }

    assert_eq!(TaleReader::open(&path).unwrap().transaction_count(), 21);
    cleanup(&path);
}

#[test]
fn test_an_interrupted_append_leaves_the_previous_state_readable() {
    use std::io::{Read, Seek, SeekFrom, Write};

    // An append writes records and a trailer, syncs, then rewrites the
    // header to point at them. Model a crash before that last step: keep
    // everything the append wrote, put the old header back, and leave a
    // torn tail. The file must read as it was before the append.
    let path = temp_path("torn_append");

    let tale = Tale::new(vec![Command::add(0, "line1")], "").unwrap();
    let root_id = tale.root();
    let mut writer = TaleWriter::create(&path, tale).unwrap();

    let mut old_header = [0u8; 32];
    let old_len = {
        let mut f = std::fs::File::open(&path).unwrap();
        f.read_exact(&mut old_header).unwrap();
        f.metadata().unwrap().len()
    };

    writer
        .add(root_id, vec![Command::add(1, "line2")], "")
        .unwrap();
    writer.save().unwrap();
    drop(writer);
    let new_len = std::fs::metadata(&path).unwrap().len();
    assert!(new_len > old_len, "append must only grow the file");

    {
        let mut f = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        // Half the appended bytes made it, the header never did.
        f.set_len(old_len + (new_len - old_len) / 2).unwrap();
        f.seek(SeekFrom::Start(0)).unwrap();
        f.write_all(&old_header).unwrap();
    }

    let recovered = TaleReader::open(&path).unwrap();
    assert_eq!(recovered.transaction_count(), 1);
    assert!(recovered.verify().is_empty());
    assert_eq!(recovered.checkout(root_id).unwrap().lines(), vec!["line1"]);
    drop(recovered);

    // And the torn tail doesn't get in the way of the next append.
    let mut again = TaleWriter::open(&path).unwrap();
    let id = again
        .add(root_id, vec![Command::add(1, "line2")], "")
        .unwrap();
    again.save().unwrap();
    drop(again);

    let reloaded = TaleReader::open(&path).unwrap();
    assert_eq!(reloaded.transaction_count(), 2);
    assert!(reloaded.verify().is_empty());
    assert_eq!(
        reloaded.checkout(id).unwrap().lines(),
        vec!["line1", "line2"]
    );

    drop(reloaded);
    cleanup(&path);
}

#[test]
fn test_reader_answers_every_read_query() {
    let mut tale = Tale::new(vec![Command::add(0, "line1")], "").unwrap();
    let root_id = tale.root();
    let tx2_id = tale
        .add(root_id, vec![Command::add(1, "line2")], "")
        .unwrap();

    let path = temp_path("reader");
    drop(TaleWriter::create(&path, tale).unwrap());

    let reader = TaleReader::open(&path).unwrap();
    assert_eq!(
        reader.checkout(tx2_id).unwrap().lines(),
        vec!["line1", "line2"]
    );
    assert_eq!(reader.parent(tx2_id).unwrap(), Some(root_id));
    assert_eq!(reader.children(root_id).unwrap(), &[tx2_id]);
    assert!(reader.verify().is_empty());
    assert_eq!(reader.transaction_count(), 2);

    drop(reader);
    cleanup(&path);
}

#[test]
fn test_create_replaces_an_existing_file() {
    let tale_a = Tale::new(vec![Command::add(0, "from a")], "").unwrap();
    let tale_b = Tale::new(vec![Command::add(0, "from b")], "").unwrap();
    let root_b = tale_b.root();

    let path = temp_path("replace");
    drop(TaleWriter::create(&path, tale_a).unwrap());
    drop(TaleWriter::create(&path, tale_b).unwrap());

    let reader = TaleReader::open(&path).unwrap();
    assert_eq!(reader.root(), root_b);
    assert_eq!(reader.transaction_count(), 1);
    assert_eq!(reader.checkout(root_b).unwrap().lines(), vec!["from b"]);
    assert!(reader.verify().is_empty());

    drop(reader);
    cleanup(&path);
}

#[test]
fn test_open_rejects_trailer_with_inflated_transaction_count() {
    // A trailer claiming far more offsets than the buffer holds must fail
    // cleanly, with no panic and no huge eager allocation.
    let path = temp_path("inflated_count");

    let mut meta = Vec::new();
    meta.extend_from_slice(&1_000_000_000u64.to_le_bytes()); // claims a billion offsets
    // ...but no offsets actually follow.
    let compressed = zstd::stream::encode_all(&meta[..], 0).unwrap();

    let mut file = Vec::new();
    file.extend_from_slice(b"TALE");
    // Reserved bytes. The first is the format version, which must match
    // so this exercises the trailer-count check below, not the version
    // check.
    file.extend_from_slice(&[2, 0, 0, 0]);
    file.extend_from_slice(&[0; 8]); // unused
    // The trailer starts right after the 32-byte header.
    file.extend_from_slice(&32u64.to_le_bytes());
    file.extend_from_slice(&(compressed.len() as u64).to_le_bytes());
    file.extend_from_slice(&compressed);
    std::fs::write(&path, &file).unwrap();

    match TaleReader::open(&path) {
        Ok(_) => panic!("a corrupted trailer count must fail cleanly"),
        Err(err) => assert!(
            matches!(err, TaleError::Corrupt(_)) && !err.to_string().contains("version"),
            "expected the trailer check to fail, got: {err}"
        ),
    }

    cleanup(&path);
}

#[test]
fn test_open_rejects_a_mismatched_format_version() {
    let tale = Tale::new(vec![Command::add(0, "line1")], "").unwrap();

    let path = temp_path("version");
    drop(TaleWriter::create(&path, tale).unwrap());

    // Flip the format version byte, right after the 4-byte magic, to one
    // this build doesn't support.
    {
        use std::io::{Seek, SeekFrom, Write};
        let mut file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.seek(SeekFrom::Start(4)).unwrap();
        file.write_all(&[99]).unwrap();
    }

    let err = match TaleReader::open(&path) {
        Ok(_) => panic!("expected a mismatched format version to be rejected"),
        Err(e) => e,
    };
    assert!(
        err.to_string().contains("version"),
        "expected a clear format-version error, got: {err}"
    );

    cleanup(&path);
}

#[test]
fn test_opening_a_file_that_is_not_a_tale_fails_cleanly() {
    let path = temp_path("notatale");
    std::fs::write(&path, b"this is not a tale file").unwrap();

    assert!(
        TaleWriter::open(&path).is_err(),
        "opening a non-tale file must fail"
    );
    assert_eq!(
        std::fs::read(&path).unwrap(),
        b"this is not a tale file",
        "a failed open must not touch the existing file"
    );

    cleanup(&path);
}

#[test]
fn test_tale_and_its_handles_are_send_and_sync() {
    // Compile-time check: the Python bindings need `Send + Sync` to avoid
    // PyO3's `unsendable`.
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Tale>();
    assert_send_sync::<TaleReader>();
    assert_send_sync::<TaleWriter>();
}

/// A real error type propagates with `?` into a caller's own with no
/// `map_err`, and says which failure it is without a match on text.
#[test]
fn test_errors_are_typed_and_compose_with_std_error() {
    fn read_a_missing_transaction(tale: &Tale) -> Result<Vec<String>, Box<dyn std::error::Error>> {
        // No `map_err` here.
        Ok(tale.checkout(bogus_id())?.lines().to_vec())
    }

    let tale = Tale::from_text("hello", "");
    let err = read_a_missing_transaction(&tale).unwrap_err();
    assert!(err.to_string().contains(&bogus_id().to_string()));

    assert!(matches!(
        tale.checkout(bogus_id()),
        Err(TaleError::NotFound(id)) if id == bogus_id()
    ));
    // A line the document doesn't have is its own error variant.
    assert!(matches!(
        tale.checkout(tale.root()).unwrap().blame(99),
        Err(TaleError::LineNotFound { line: 99, len: 1 })
    ));
    assert!(matches!(
        Tale::new(vec![Command::del(0, 1)], ""),
        Err(TaleError::Inconsistent { .. })
    ));
    assert!(matches!(
        "not-an-id".parse::<TransactionId>(),
        Err(TaleError::InvalidId(_))
    ));
}

/// `commit` is `add` for a caller that has the new text rather than a
/// command list, the unchanged case included.
#[test]
fn test_commit_diffs_text_against_its_parent() {
    let mut tale = Tale::from_text("a\nb\nc", "");
    let root = tale.root();

    let edited = tale.commit(root, "a\nx\nc", "").unwrap();
    assert_eq!(tale.checkout(edited).unwrap().lines(), vec!["a", "x", "c"]);
    // The parent is untouched, a tale is append-only.
    assert_eq!(tale.checkout(root).unwrap().lines(), vec!["a", "b", "c"]);

    // Unchanged text records nothing and hands back the parent.
    assert_eq!(tale.commit(edited, "a\nx\nc", "").unwrap(), edited);
    assert_eq!(tale.transaction_count(), 2);

    assert!(matches!(
        tale.commit(bogus_id(), "whatever", ""),
        Err(TaleError::NotFound(_))
    ));
}

/// Every id-taking method accepts an id, its raw bytes or its hex form.
// The borrowed forms are the point here, not an oversight.
#[test]
fn test_ids_parse_from_text_and_bytes() {
    let mut tale = Tale::from_text("hello", "");
    let root = tale.root();
    let hex = root.to_string();
    let bytes: [u8; TransactionId::LEN] = *root.as_bytes();

    assert_eq!(hex.parse::<TransactionId>().unwrap(), root);
    assert_eq!(hex.to_uppercase().parse::<TransactionId>().unwrap(), root);
    assert_eq!(TransactionId::from(bytes), root);
    assert_eq!(TransactionId::try_from(&bytes[..]).unwrap(), root);
    assert!(matches!(
        "nope".parse::<TransactionId>(),
        Err(TaleError::InvalidId(_))
    ));
    assert!(matches!(
        TransactionId::try_from(&bytes[..8]),
        Err(TaleError::InvalidId(_))
    ));

    let next = tale.commit(root, "hello\nworld", "").unwrap();
    assert_eq!(tale.checkout(next).unwrap().lines(), ["hello", "world"]);
    assert_eq!(tale.parent(next).unwrap(), Some(root));
    assert_eq!(tale.children(root).unwrap(), &[next]);
    tale.prune(next).unwrap();
    assert_eq!(tale.transaction_count(), 1);
}

/// A checkout shares the replayed document rather than copy it, so two of
/// them see the same allocation.
#[test]
fn test_checkout_shares_rather_than_copies() {
    let tale = Tale::from_text("a\nb\nc", "");
    let one = tale.checkout(tale.root()).unwrap();
    let two = tale.checkout(tale.root()).unwrap();
    assert_eq!(one.lines().as_ptr(), two.lines().as_ptr());

    // `blame` reads out of that same replay, but owns what it hands back.
    let history = one.blame(0).unwrap();
    assert_eq!(history.created_by, tale.root());
    assert!(history.updated_by.is_empty());
}

/// A `LineHistory` owns its ids, so it outlives the checkout that produced
/// it and needs no binding to keep alive.
#[test]
fn test_blame_outlives_its_checkout() {
    let tale = Tale::from_text("hello", "");
    let root = tale.root();

    // The checkout here is a temporary, dropped at the semicolon.
    let history = tale.checkout(root).unwrap().blame(0).unwrap();
    assert_eq!(history.created_by, root);
    assert!(history.updated_by.is_empty());

    // And it carries no lifetime, so it can be collected and returned.
    let all: Vec<LineHistory> = {
        let doc = tale.checkout(root).unwrap();
        (0..doc.len())
            .map(|line| doc.blame(line).unwrap())
            .collect()
    };
    assert_eq!(all, vec![history]);
}

#[test]
fn test_text_round_trips_byte_for_byte() {
    for text in ["", "a", "a\n", "a\r\nb\r\n", "\n\n", "caff\u{e8}\r\n"] {
        let tale = Tale::from_text(text, "");
        assert_eq!(tale.checkout(tale.root()).unwrap().text(), text, "{text:?}");
    }
    assert_eq!(Tale::from_text("", "").root(), Tale::empty("").root());

    // Through a file too.
    let path = temp_path("text_round_trip");
    let tale = Tale::from_text("a\r\nb\n", "");
    let root = tale.root();
    drop(TaleWriter::create(&path, tale).unwrap());
    let text = TaleReader::open(&path)
        .unwrap()
        .checkout(root)
        .unwrap()
        .text();
    assert_eq!(text, "a\r\nb\n");
    cleanup(&path);
}

#[test]
fn test_a_change_of_line_endings_is_an_edit() {
    let mut tale = Tale::from_text("a\nb\n", "");
    let root = tale.root();

    let crlf = tale.commit(root, "a\r\nb\r\n", "").unwrap();
    assert_ne!(crlf, root);
    assert_eq!(tale.checkout(crlf).unwrap().text(), "a\r\nb\r\n");

    // Dropping only the trailing newline is one too.
    let trimmed = tale.commit(root, "a\nb", "").unwrap();
    assert_ne!(trimmed, root);
    assert_eq!(tale.checkout(trimmed).unwrap().text(), "a\nb");
}

#[test]
fn test_a_checkout_outlives_its_reader_and_holds_no_lock() {
    let path = temp_path("snapshot");
    let tale = Tale::from_text("hello", "");
    let root = tale.root();
    drop(TaleWriter::create(&path, tale).unwrap());

    let doc = {
        let reader = TaleReader::open(&path).unwrap();
        reader.checkout(root).unwrap()
    };
    // The reader is gone, so a writer gets in while the snapshot lives on.
    let mut writer = TaleWriter::open(&path).unwrap();
    writer.commit(root, "goodbye", "").unwrap();
    writer.save().unwrap();
    assert_eq!(doc.lines(), ["hello"]);

    drop(writer);
    cleanup(&path);
}

#[test]
fn test_an_open_with_a_lock_timeout_waits_for_the_lock() {
    use std::time::Duration;

    let path = temp_path("lock_wait");
    let writer = TaleWriter::create(&path, Tale::from_text("hello", "")).unwrap();
    let waiting = |lock_timeout| Config {
        lock_timeout,
        ..Config::default()
    };

    assert!(matches!(
        TaleReader::open_with(&path, waiting(None)),
        Err(TaleError::Locked(_))
    ));
    assert!(matches!(
        TaleReader::open_with(&path, waiting(Some(Duration::from_millis(10)))),
        Err(TaleError::Locked(_))
    ));

    let release = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        drop(writer);
    });
    let reader = TaleReader::open_with(&path, waiting(Some(Duration::from_secs(5))));
    assert!(reader.is_ok());
    release.join().unwrap();
    drop(reader);

    // A timeout too long to add to now doesn't overflow.
    assert!(TaleReader::open_with(&path, waiting(Some(Duration::MAX))).is_ok());
    cleanup(&path);
}

/// Returns a tale with 18 ids over 16 possible first hex characters, so
/// that two are certain to share one.
fn crowded_tale() -> Tale {
    let mut tale = Tale::from_text("root", "");
    let root = tale.root();
    for i in 0..17 {
        tale.add(root, vec![Command::add(1, format!("line {i}"))], "")
            .unwrap();
    }
    tale
}

#[test]
fn test_ids_lists_every_transaction_in_order() {
    let tale = crowded_tale();
    let ids = tale.ids();
    assert_eq!(ids.len(), 18);
    assert!(ids.windows(2).all(|pair| pair[0] < pair[1]));
    assert!(ids.contains(&tale.root()));
}

#[test]
fn test_api_requires_complete_transaction_ids() {
    let tale = crowded_tale();
    let hex = tale.root().to_string();

    assert_eq!(
        tale.checkout(hex.parse().unwrap()).unwrap().lines(),
        ["root"]
    );
    assert!(matches!(
        hex[..16].parse::<TransactionId>(),
        Err(TaleError::InvalidId(_))
    ));
    assert!(matches!(
        tale.checkout(bogus_id()),
        Err(TaleError::NotFound(_))
    ));
}

#[test]
fn test_no_op_commands_are_rejected() {
    let mut tale = Tale::from_text("hello\nworld", "");
    let root = tale.root();
    let rejected = [
        vec![],
        vec![Command::del(0, 0)],
        vec![Command::upd(0, 0, 0, "")],
        vec![Command::upd(0, 0, 5, "hello")],
        vec![Command::add(2, "x"), Command::del(1, 0)],
    ];
    for commands in rejected {
        assert!(matches!(
            tale.add(root, commands, ""),
            Err(TaleError::Inconsistent { .. })
        ));
    }
    assert_eq!(tale.transaction_count(), 1);
    assert!(Tale::new(Vec::new(), "").is_ok());
}
