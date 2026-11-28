//! The README's examples, compiled and run. The README isn't a doc
//! comment, so without this its code blocks would rot unnoticed.

use filetale::{Command, Tale, TaleError, TransactionId};

#[test]
fn quick_start() -> Result<(), TaleError> {
    let tale = Tale::new(vec![Command::add(0, "hello")], "seed the document")?;
    assert_eq!(&*tale.message(tale.root())?, "seed the document");
    assert_eq!(tale.checkout(tale.root())?.lines(), ["hello"]);

    let doc = tale.checkout(tale.root())?;
    let history = doc.blame(0)?;
    assert_eq!(history.created_by, tale.root());
    assert!(history.updated_by.is_empty());
    assert!(doc.blame(99).is_err());

    let tale = Tale::from_text("hello\nworld", "");
    assert_eq!(tale.checkout(tale.root())?.lines(), ["hello", "world"]);

    let crlf = Tale::from_text("hello\r\nworld\n", "");
    assert_eq!(
        crlf.checkout(crlf.root())?.lines(),
        ["hello\r", "world", ""]
    );
    assert_eq!(crlf.checkout(crlf.root())?.text(), "hello\r\nworld\n");

    let blank = Tale::empty("");
    assert!(blank.checkout(blank.root())?.is_empty());
    Ok(())
}

#[test]
fn commit_section() -> Result<(), TaleError> {
    let mut tale = Tale::from_text("hello\nworld", "");
    let next = tale.commit(tale.root(), "hello\nthere\nworld", "")?;
    assert_eq!(tale.checkout(next)?.lines(), ["hello", "there", "world"]);
    assert_eq!(tale.commit(next, "hello\nthere\nworld", "")?, next);
    Ok(())
}

#[test]
fn messages_section() -> Result<(), TaleError> {
    let mut tale = Tale::new(vec![Command::add(0, "hello")], "seed the document")?;
    let next = tale.add(tale.root(), vec![Command::add(1, "world")], "add a line")?;
    assert_eq!(&*tale.message(next)?, "add a line");
    Ok(())
}

#[test]
fn ids_section() -> Result<(), TaleError> {
    let tale = Tale::from_text("hello", "");
    let root = tale.root();

    let hex: String = root.to_string();
    let bytes: [u8; TransactionId::LEN] = *root.as_bytes();

    assert_eq!(tale.checkout(root)?.lines(), ["hello"]);
    assert_eq!(tale.checkout(hex.parse()?)?.lines(), ["hello"]);
    assert_eq!(tale.checkout(bytes.into())?.lines(), ["hello"]);
    assert_eq!(
        tale.checkout(TransactionId::try_from(&bytes[..])?)?.lines(),
        ["hello"]
    );
    Ok(())
}

#[test]
fn snapshots_section() -> Result<(), TaleError> {
    let mut tale = Tale::from_text("hello", "");
    let before = tale.checkout(tale.root())?;
    let next = tale.add(tale.root(), vec![Command::add(1, "world")], "")?;
    assert_eq!(before.lines(), ["hello"]);
    assert_eq!(tale.checkout(next)?.lines(), ["hello", "world"]);
    Ok(())
}

#[test]
fn errors_section() {
    fn read_it(tale: &Tale, id: &str) -> Result<Vec<String>, Box<dyn std::error::Error>> {
        Ok(tale.checkout(id.parse()?)?.lines().to_vec())
    }

    let tale = Tale::from_text("hello", "");
    assert!(matches!(
        tale.checkout("de".repeat(32).parse().unwrap()),
        Err(TaleError::NotFound(_))
    ));
    assert_eq!(
        read_it(&tale, &tale.root().to_string()).unwrap(),
        vec!["hello"]
    );
}
