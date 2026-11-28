import os
import sys
import threading

import pytest
import filetale


def test_basic():
    t = filetale.Tale([filetale.Command.add(0, "line 1"), filetale.Command.add(1, "line 2")])
    assert t.checkout(t.root()) == ["line 1", "line 2"]


def test_from_text_and_empty():
    t = filetale.Tale.from_text("hello\nworld")
    assert t.checkout(t.root()) == ["hello", "world"]

    blank = filetale.Tale.empty()
    assert blank.checkout(blank.root()) == []


def test_chain_add():
    t = filetale.Tale([filetale.Command.add(0, "hello")])
    root = t.root()
    tx2 = t.add(root, [filetale.Command.add(1, "world")])
    assert t.checkout(tx2) == ["hello", "world"]


def test_del_and_upd():
    t = filetale.Tale([filetale.Command.add(0, "hello"), filetale.Command.add(1, "world")])
    tx2 = t.add(t.root(), [filetale.Command.upd(0, 0, 5, "howdy")])
    assert t.checkout(tx2) == ["howdy", "world"]
    tx3 = t.add(tx2, [filetale.Command.delete(1, 1)])
    assert t.checkout(tx3) == ["howdy"]


def test_upd_offsets_are_string_indices():
    line = "caff\u00e8 macchiato"
    t = filetale.Tale([filetale.Command.add(0, line)])
    # Offsets index the str itself, so the accented character is [4:5).
    assert line[4:5] == "\u00e8"
    tx = t.add(t.root(), [filetale.Command.upd(0, 4, 5, "e")])
    assert t.checkout(tx) == ["caffe macchiato"]

    # A range past the end of the line is rejected rather than panicking.
    with pytest.raises(filetale.TaleError):
        t.add(t.root(), [filetale.Command.upd(0, 4, 99, "e")])


def test_blame():
    t = filetale.Tale([filetale.Command.add(0, "hello")])
    h = t.blame(t.root(), 0)
    assert h.created_by == t.root()
    assert h.updated_by == []


def test_command_accessors():
    add = filetale.Command.add(0, "hello")
    assert add.kind == "add"
    assert add.position == 0
    assert add.text == "hello"
    assert add.count is None

    dele = filetale.Command.delete(1, 2)
    assert dele.kind == "del"
    assert dele.count == 2
    assert dele.text is None

    upd = filetale.Command.upd(0, 1, 3, "x")
    assert upd.kind == "upd"
    assert upd.start == 1
    assert upd.end == 3


def test_message_defaults_to_empty_and_can_be_set():
    t = filetale.Tale([filetale.Command.add(0, "hello")])
    root = t.root()
    assert t.message(root) == ""

    with_message = filetale.Tale([filetale.Command.add(0, "hello")], "seed the document")
    assert with_message.message(with_message.root()) == "seed the document"

    next_id = t.add(root, [filetale.Command.add(1, "world")], "add world")
    assert t.message(next_id) == "add world"

    committed = t.commit(next_id, "hello\nworld\nagain", message="add again")
    assert t.message(committed) == "add again"

    # The message is part of what the id is hashed from, so the same edit
    # with a different message is a different transaction.
    other = t.add(root, [filetale.Command.add(1, "world")], "a different message")
    assert other != next_id


def test_commit_diffs_against_the_parent():
    t = filetale.Tale([filetale.Command.add(0, "a"), filetale.Command.add(1, "b")])
    root = t.root()

    edited = t.commit(root, "a\nx\nb")
    assert t.checkout(edited) == ["a", "x", "b"]
    # Unchanged text records nothing and hands the parent back.
    assert t.commit(edited, "a\nx\nb") == edited
    assert len(t) == 2


def test_writer_and_reader_roundtrip(tmp_path):
    path = str(tmp_path / "doc.tale")
    t = filetale.Tale([filetale.Command.add(0, "hello")])

    with filetale.TaleWriter.create(path, t) as writer:
        edited = writer.commit(writer.root(), "hello\nworld")
        writer.save()

    with filetale.TaleReader.open(path) as reader:
        assert reader.checkout(edited) == ["hello", "world"]
        assert len(reader) == 2

    # `create` left the tale it was given alone.
    assert t.checkout(t.root()) == ["hello"]


def test_writer_takes_config_as_keyword_arguments(tmp_path):
    path = str(tmp_path / "doc.tale")
    t = filetale.Tale([filetale.Command.add(0, "hello")])
    with filetale.TaleWriter.create(path, t, compression_level=1, cached_commands=4) as writer:
        assert writer.checkout(t.root()) == ["hello"]
    with filetale.TaleReader.open(path, cached_documents=1) as reader:
        assert reader.checkout(t.root()) == ["hello"]


def test_a_writer_locks_out_every_other_handle_until_closed(tmp_path):
    path = str(tmp_path / "doc.tale")
    writer = filetale.TaleWriter.create(path, filetale.Tale([]))
    with pytest.raises(filetale.TaleLocked):
        filetale.TaleReader.open(path)
    with pytest.raises(filetale.TaleLocked):
        filetale.TaleWriter.open(path)

    writer.close()
    with pytest.raises(filetale.TaleError):
        writer.root()

    one = filetale.TaleReader.open(path)
    two = filetale.TaleReader.open(path)
    with pytest.raises(filetale.TaleLocked):
        filetale.TaleWriter.open(path)
    one.close()
    two.close()
    filetale.TaleWriter.open(path).close()


@pytest.mark.skipif(sys.platform == "win32", reason="hard-link counting is Unix-only")
def test_a_hard_linked_file_is_refused_unless_allowed(tmp_path):
    path = str(tmp_path / "doc.tale")
    link = str(tmp_path / "doc_link.tale")
    filetale.TaleWriter.create(path, filetale.Tale.from_text("hello")).close()
    os.link(path, link)

    with pytest.raises(filetale.TaleError):
        filetale.TaleReader.open(path)
    with pytest.raises(filetale.TaleError):
        filetale.TaleWriter.open(link)

    reader = filetale.TaleReader.open(path, allow_hardlinks=True)
    reader.close()
    writer = filetale.TaleWriter.open(link, allow_hardlinks=True)
    writer.close()


def test_wait_gives_up_on_a_lock_that_stays_held(tmp_path):
    path = str(tmp_path / "doc.tale")
    writer = filetale.TaleWriter.create(path, filetale.Tale([]))
    with pytest.raises(filetale.TaleLocked):
        filetale.TaleReader.open(path, wait=0.05)
    writer.close()
    filetale.TaleReader.open(path, wait=0.05).close()
    with pytest.raises(ValueError):
        filetale.TaleReader.open(path, wait=-1)


def test_ids_and_api_requires_complete_ids():
    t = filetale.Tale([filetale.Command.add(0, "hello")])
    edited = t.commit(t.root(), "hello\nworld")
    assert t.ids() == sorted([t.root(), edited])
    assert not hasattr(t, "resolve")
    assert t.checkout(edited) == ["hello", "world"]
    with pytest.raises(filetale.TaleError):
        t.checkout(edited[:12])


def test_errors_raise_tale_error():
    t = filetale.Tale([filetale.Command.add(0, "hello")])
    # Well-formed hex, but no such transaction: its own subclass, so a
    # caller can tell "not there" from every other failure.
    with pytest.raises(filetale.TaleNotFound):
        t.checkout("de" * 32)
    # Not a valid id at all — still a TaleError, but not TaleNotFound.
    with pytest.raises(filetale.TaleError):
        t.checkout("nonsense")
    assert issubclass(filetale.TaleNotFound, filetale.TaleError)
    assert issubclass(filetale.TaleCorrupt, filetale.TaleError)
    assert issubclass(filetale.TaleLocked, filetale.TaleError)


def test_ids_are_hex_strings():
    t = filetale.Tale([filetale.Command.add(0, "hello")])
    root = t.root()
    assert isinstance(root, str)
    assert len(root) == 64
    assert int(root, 16) >= 0  # all hex digits


def test_tale_can_be_used_from_another_thread():
    # Built on the main thread, then used from another one, which would
    # raise if `Tale` were thread-confined.
    t = filetale.Tale([filetale.Command.add(0, "hello")])
    root = t.root()
    results = []
    errors = []

    def worker():
        try:
            results.append(t.checkout(root))
            t.add(root, [filetale.Command.add(1, "world")])
        except Exception as e:  # noqa: BLE001
            errors.append(e)

    thread = threading.Thread(target=worker)
    thread.start()
    thread.join()

    assert not errors
    assert results == [["hello"]]
