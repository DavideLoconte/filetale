//! `tale`, a command-line front end for the `tale` library.
//!
//! Every subcommand is a thin wrapper over the public library API. Errors
//! are `Box<dyn Error>`.
//! The library's `TaleError` and this binary's
//! own argument messages both propagate into the same function without a
//! `map_err` at every call.

use std::error::Error;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use clap::{ArgMatches, CommandFactory, FromArgMatches, Parser, Subcommand};
use filetale::{
    Command, Config, DEFAULT_CACHED_COMMANDS, DEFAULT_CACHED_DOCUMENTS, DEFAULT_COMPRESSION_LEVEL,
    Tale, TaleError, TaleReader, TaleWriter, TransactionId,
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

#[derive(Parser)]
#[command(
    name = "tale",
    about = "Inspect and edit .tale transaction-tree files",
    version
)]
struct Cli {
    #[command(subcommand)]
    command: Cmd,

    /// Zstd level for transaction payloads. Affects only subcommands that
    /// write.
    #[arg(long, global = true, default_value_t = DEFAULT_COMPRESSION_LEVEL)]
    compression_level: i32,

    /// How many transactions' decoded commands to cache at once.
    #[arg(long, global = true, default_value_t = DEFAULT_CACHED_COMMANDS)]
    cached_commands: usize,

    /// How many replayed documents to cache at once.
    #[arg(long, global = true, default_value_t = DEFAULT_CACHED_DOCUMENTS)]
    cached_documents: usize,

    /// Open a tale file even if it has other hard links. Handles through
    /// different links do not share a lock.
    /// They will not exclude each other.
    #[arg(long, global = true)]
    allow_hardlinks: bool,

    /// Wait up to this many seconds for another reader or writer to release
    /// the file, instead of failing at once.
    #[arg(long, global = true, value_name = "SECONDS", value_parser = parse_seconds)]
    wait: Option<Duration>,
}

impl Cli {
    fn config(&self) -> Config {
        Config {
            compression_level: self.compression_level,
            cached_commands: self.cached_commands,
            cached_documents: self.cached_documents,
            allow_hardlinks: self.allow_hardlinks,
            lock_timeout: self.wait,
        }
    }
}

/// Parses a non-negative number of seconds, fractions allowed.
fn parse_seconds(s: &str) -> std::result::Result<Duration, String> {
    let seconds: f64 = s.parse().map_err(|e| format!("{e}"))?;
    Duration::try_from_secs_f64(seconds).map_err(|e| format!("{e}"))
}

#[derive(Subcommand)]
enum Cmd {
    /// Create a .tale file with a root transaction from a text file. "-"
    /// reads stdin.
    Init {
        /// Path to the .tale file to create.
        file: PathBuf,
        /// Path to the text to seed the root transaction with. "-" reads
        /// stdin.
        text: PathBuf,
        /// Overwrite `file` if it already exists, discarding its history.
        #[arg(long)]
        force: bool,
        /// A message describing the root transaction, like a git commit
        /// message. Empty if omitted.
        #[arg(long, short = 'm', default_value = "")]
        message: String,
    },

    /// Diff a text file against a transaction's checkout and append the
    /// result as a new transaction. "-" reads stdin.
    Commit {
        /// Path to the .tale file to append to.
        file: PathBuf,
        /// The transaction to diff against, which becomes the parent of the
        /// new one. A unique id prefix is enough.
        #[arg(long)]
        parent: String,
        /// Path to the new text. "-" reads stdin.
        text: PathBuf,
        /// A message describing the new transaction, like a git commit
        /// message. Empty if omitted.
        #[arg(long, short = 'm', default_value = "")]
        message: String,
    },

    /// Append a transaction built from explicit commands.
    Add {
        /// Path to the .tale file to append to.
        file: PathBuf,
        /// A unique id prefix is enough.
        #[arg(long)]
        parent: String,
        /// Insert a line: POSITION:TEXT (repeatable)
        #[arg(long = "add", value_name = "POSITION:TEXT")]
        adds: Vec<String>,
        /// Delete lines: POSITION:COUNT (repeatable)
        #[arg(long = "del", value_name = "POSITION:COUNT")]
        dels: Vec<String>,
        /// Modify part of a line: POSITION:START:END:TEXT (repeatable).
        /// START and END count characters, not bytes.
        #[arg(long = "upd", value_name = "POSITION:START:END:TEXT")]
        upds: Vec<String>,
        /// A message describing the new transaction, like a git commit
        /// message. Empty if omitted.
        #[arg(long, short = 'm', default_value = "")]
        message: String,
    },

    /// Print the document at a transaction, one line per line.
    Checkout {
        /// Path to the .tale file to read.
        file: PathBuf,
        /// The transaction to check out. A unique id prefix is enough.
        id: String,
    },

    /// Show which transaction created a line, and which have updated it since.
    Blame {
        /// Path to the .tale file to read.
        file: PathBuf,
        /// The transaction to check the line's history at. A unique id
        /// prefix is enough.
        id: String,
        /// 0-indexed line number.
        line: usize,
    },

    /// Print the commands a transaction was built from, one per line.
    Commands {
        /// Path to the .tale file to read.
        file: PathBuf,
        /// The transaction whose commands to print. A unique id prefix is
        /// enough.
        id: String,
    },

    /// List every transaction's id and parent.
    Log {
        /// Path to the .tale file to read.
        file: PathBuf,
    },

    /// Check every transaction's stored commands against its own id and
    /// report any failure, meaning on-disk corruption.
    Verify {
        /// Path to the .tale file to check.
        file: PathBuf,
    },

    /// List branch tips, the transactions with no children.
    Heads {
        /// Path to the .tale file to read.
        file: PathBuf,
    },

    /// Remove a transaction and its whole subtree from the file.
    Prune {
        /// Path to the .tale file to modify.
        file: PathBuf,
        /// The transaction to remove, with everything under it. A unique
        /// id prefix is enough.
        id: String,
    },
}

fn main() {
    if let Err(e) = run() {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    // `Cli::parse()` discards the `ArgMatches` after parsing. `cmd_add`
    // needs them to recover the relative order `--add`/`--del`/`--upd` were
    // typed in; kept here instead.
    let matches = Cli::command().get_matches();
    let cli = match Cli::from_arg_matches(&matches) {
        Ok(cli) => cli,
        Err(e) => e.exit(),
    };
    let config = cli.config();
    match cli.command {
        Cmd::Init {
            file,
            text,
            force,
            message,
        } => cmd_init(&file, &text, force, &message, config),
        Cmd::Commit {
            file,
            parent,
            text,
            message,
        } => cmd_commit(&file, &parent, &text, &message, config),
        Cmd::Add {
            file,
            parent,
            adds,
            dels,
            upds,
            message,
        } => {
            let sub = matches
                .subcommand_matches("add")
                .expect("Cmd::Add implies the \"add\" subcommand matched");
            let commands = ordered_commands(sub, adds, dels, upds)?;
            cmd_add(&file, &parent, commands, &message, config)
        }
        Cmd::Checkout { file, id } => cmd_checkout(&file, &id, config),
        Cmd::Blame { file, id, line } => cmd_blame(&file, &id, line, config),
        Cmd::Commands { file, id } => cmd_commands(&file, &id, config),
        Cmd::Log { file } => cmd_log(&file, config),
        Cmd::Verify { file } => cmd_verify(&file, config),
        Cmd::Heads { file } => cmd_heads(&file, config),
        Cmd::Prune { file, id } => cmd_prune(&file, &id, config),
    }
}

fn cmd_init(file: &Path, text: &Path, force: bool, message: &str, config: Config) -> Result<()> {
    if file.exists() && !force {
        return Err(format!(
            "{} already exists, pass --force to overwrite it and discard its history",
            file.display()
        )
        .into());
    }
    let tale = Tale::from_text(&read_text(text)?, message);
    let root = tale.root();
    TaleWriter::create_with(file, tale, config)?;

    println!("{root}");
    Ok(())
}

fn cmd_commit(file: &Path, parent: &str, text: &Path, message: &str, config: Config) -> Result<()> {
    // Read before opening.
    // A slow stdin does not hold the lock.
    let text = read_text(text)?;
    let mut writer = TaleWriter::open_with(file, config)?;
    let parent = resolve_transaction_id(&writer, parent)?;
    // `commit` returns the parent when the text is identical.
    let id = writer.commit(parent, &text, message)?;
    if id == parent {
        println!("no changes");
        return Ok(());
    }
    writer.save()?;

    println!("{id}");
    Ok(())
}

/// Merges `--add`/`--del`/`--upd` into one command list, in the order they
/// were typed.
///
/// The three flags land in separate `Vec`s, losing their order relative to
/// each other. Each command's `position` is resolved against whatever the
/// previous commands in the same transaction left behind: typed order
/// matters. Recovered here from the arguments' original indices, through
/// `matches`.
fn ordered_commands(
    matches: &ArgMatches,
    adds: Vec<String>,
    dels: Vec<String>,
    upds: Vec<String>,
) -> Result<Vec<Command>> {
    let mut commands: Vec<(usize, Command)> = Vec::new();
    for (index, add) in arg_indices(matches, "adds", &adds) {
        commands.push((index, parse_add(add)?));
    }
    for (index, del) in arg_indices(matches, "dels", &dels) {
        commands.push((index, parse_del(del)?));
    }
    for (index, upd) in arg_indices(matches, "upds", &upds) {
        commands.push((index, parse_upd(upd)?));
    }
    if commands.is_empty() {
        return Err("specify at least one of --add/--del/--upd".into());
    }
    commands.sort_by_key(|(index, _)| *index);
    Ok(commands.into_iter().map(|(_, command)| command).collect())
}

fn cmd_add(
    file: &Path,
    parent: &str,
    commands: Vec<Command>,
    message: &str,
    config: Config,
) -> Result<()> {
    let mut writer = TaleWriter::open_with(file, config)?;
    let parent = resolve_transaction_id(&writer, parent)?;
    let id = writer.add(parent, commands, message)?;
    writer.save()?;

    println!("{id}");
    Ok(())
}

fn cmd_checkout(file: &Path, id: &str, config: Config) -> Result<()> {
    let tale = TaleReader::open_with(file, config)?;
    let id = resolve_transaction_id(&tale, id)?;
    // Join the lines back.
    // The output is the original text.
    print!("{}", tale.checkout(id)?.text());
    Ok(())
}

fn cmd_blame(file: &Path, id: &str, line: usize, config: Config) -> Result<()> {
    let tale = TaleReader::open_with(file, config)?;
    let id = resolve_transaction_id(&tale, id)?;
    let checkout = tale.checkout(id)?;
    let history = checkout.blame(line)?;
    println!("created by: {}", history.created_by);
    if history.updated_by.is_empty() {
        println!("never updated since");
    } else {
        println!("updated by:");
        for updater in history.updated_by {
            println!("  {updater}");
        }
    }
    Ok(())
}

fn cmd_commands(file: &Path, id: &str, config: Config) -> Result<()> {
    let tale = TaleReader::open_with(file, config)?;
    let id = resolve_transaction_id(&tale, id)?;
    let message = tale.message(id)?;
    if !message.is_empty() {
        println!("message: {message}");
    }
    for command in tale.commands(id)?.iter() {
        println!("{command:?}");
    }
    Ok(())
}

fn cmd_log(file: &Path, config: Config) -> Result<()> {
    let tale = TaleReader::open_with(file, config)?;

    for id in tale.ids() {
        let label = match tale
            .parent(id)
            .expect("id came from tale.ids(), so it must exist")
        {
            Some(parent) => format!("{id} (parent {parent})"),
            None => format!("{id} (root)"),
        };
        let message = tale.message(id)?;
        if message.is_empty() {
            println!("{label}");
        } else {
            println!("{label}: {message}");
        }
    }
    Ok(())
}

fn cmd_verify(file: &Path, config: Config) -> Result<()> {
    let tale = TaleReader::open_with(file, config)?;
    let failures = tale.verify();
    if failures.is_empty() {
        println!("ok: {} transactions verified", tale.transaction_count());
        return Ok(());
    }
    for (id, error) in &failures {
        eprintln!("transaction {id}: {error}");
    }
    Err(format!(
        "{} of {} transactions failed",
        failures.len(),
        tale.transaction_count()
    )
    .into())
}

fn cmd_heads(file: &Path, config: Config) -> Result<()> {
    let tale = TaleReader::open_with(file, config)?;
    for id in tale.heads() {
        println!("{id}");
    }
    Ok(())
}

fn cmd_prune(file: &Path, id: &str, config: Config) -> Result<()> {
    let mut writer = TaleWriter::open_with(file, config)?;
    let id = resolve_transaction_id(&writer, id)?;
    writer.prune(id)?;
    writer.compact()?;
    Ok(())
}

/// Compares a lowercase hex prefix with an id without formatting it.
fn hex_has_prefix(id: &TransactionId, prefix: &str) -> bool {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    prefix.bytes().enumerate().all(|(i, c)| {
        let byte = id.as_bytes()[i / 2];
        c == HEX[if i % 2 == 0 { byte >> 4 } else { byte & 0xf } as usize]
    })
}

/// Resolves a full ID or a unique hexadecimal prefix for CLI arguments.
fn resolve_transaction_id(tale: &Tale, input: &str) -> Result<TransactionId> {
    if let Ok(id) = input.parse::<TransactionId>() {
        return tale.parent(id).map(|_| id).map_err(Into::into);
    }

    if input.is_empty()
        || input.len() > TransactionId::LEN * 2
        || !input.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(TaleError::InvalidId(format!(
            "invalid transaction id {input:?}: expected {} hex characters or a unique hex prefix",
            TransactionId::LEN * 2
        ))
        .into());
    }

    let prefix = input.to_ascii_lowercase();
    let matches: Vec<TransactionId> = tale
        .ids()
        .into_iter()
        .filter(|id| hex_has_prefix(id, &prefix))
        .collect();
    match matches.as_slice() {
        [id] => Ok(*id),
        [] => Err(format!("no transaction in this tale starts with {input:?}").into()),
        _ => {
            let ids = matches
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            Err(format!(
                "{input:?} is ambiguous, {} transactions start with it: {ids}",
                matches.len()
            )
            .into())
        }
    }
}

/// Reads a path as UTF-8 text. "-" reads stdin instead of a file.
fn read_text(path: &Path) -> Result<String> {
    if path == Path::new("-") {
        let mut buf = String::new();
        std::io::stdin()
            .read_to_string(&mut buf)
            .map_err(|e| format!("failed to read stdin: {e}"))?;
        Ok(buf)
    } else {
        std::fs::read_to_string(path)
            .map_err(|e| format!("failed to read {}: {e}", path.display()).into())
    }
}

/// Pairs each value of a repeatable argument with its index among all of
/// the subcommand's arguments. Lets values from different flags (`--add`,
/// `--del`, `--upd`) be re-interleaved in the order they were typed.
fn arg_indices<'a>(
    matches: &ArgMatches,
    id: &str,
    values: &'a [String],
) -> impl Iterator<Item = (usize, &'a String)> {
    matches.indices_of(id).into_iter().flatten().zip(values)
}

/// Parses one colon-separated numeric field.
///
/// The error names both the flag and the field.
/// A bad value points
/// at what is wrong.
fn parse_field(flag: &str, field: &str, s: &str) -> Result<usize> {
    s.parse()
        .map_err(|e| format!("{flag}: invalid {field} {s:?}: {e}").into())
}

fn parse_add(s: &str) -> Result<Command> {
    let (position, text) = s
        .split_once(':')
        .ok_or_else(|| format!("--add expects POSITION:TEXT, got {s:?}"))?;
    Ok(Command::add(
        parse_field("--add", "position", position)?,
        text,
    ))
}

fn parse_del(s: &str) -> Result<Command> {
    let (position, count) = s
        .split_once(':')
        .ok_or_else(|| format!("--del expects POSITION:COUNT, got {s:?}"))?;
    Ok(Command::del(
        parse_field("--del", "position", position)?,
        parse_field("--del", "count", count)?,
    ))
}

fn parse_upd(s: &str) -> Result<Command> {
    let mut parts = s.splitn(4, ':');
    let mut next = |what: &str| {
        parts.next().ok_or_else(|| {
            format!("--upd expects POSITION:START:END:TEXT, got {s:?} (missing {what})")
        })
    };
    let position = next("position")?;
    let start = next("start")?;
    let end = next("end")?;
    let text = next("text")?;
    Ok(Command::upd(
        parse_field("--upd", "position", position)?,
        parse_field("--upd", "start", start)?,
        parse_field("--upd", "end", end)?,
        text,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_full_ids_and_unique_prefixes() {
        let tale = Tale::from_text("hello", "");
        let root = tale.root();
        let id = root.to_string();

        assert_eq!(resolve_transaction_id(&tale, &id).unwrap(), root);
        assert_eq!(resolve_transaction_id(&tale, &id[..12]).unwrap(), root);
        assert_eq!(
            resolve_transaction_id(&tale, &id[..12].to_uppercase()).unwrap(),
            root
        );
    }

    #[test]
    fn rejects_missing_invalid_and_ambiguous_ids() {
        let tale = Tale::from_text("hello", "");
        let unused_first_digit = "0123456789abcdef"
            .chars()
            .find(|digit| !tale.root().to_string().starts_with(*digit))
            .unwrap()
            .to_string();
        assert!(
            resolve_transaction_id(&tale, &unused_first_digit)
                .unwrap_err()
                .to_string()
                .contains("no transaction")
        );
        assert!(
            resolve_transaction_id(&tale, "not-hex")
                .unwrap_err()
                .to_string()
                .contains("invalid transaction id")
        );

        let mut crowded = Tale::from_text("root", "");
        let root = crowded.root();
        for index in 0..17 {
            crowded
                .add(root, vec![Command::add(1, format!("line {index}"))], "")
                .unwrap();
        }
        let first_digits: Vec<char> = crowded
            .ids()
            .iter()
            .map(|id| id.to_string().chars().next().unwrap())
            .collect();
        let ambiguous = first_digits
            .windows(2)
            .find(|pair| pair[0] == pair[1])
            .unwrap()[0]
            .to_string();
        assert!(
            resolve_transaction_id(&crowded, &ambiguous)
                .unwrap_err()
                .to_string()
                .contains("ambiguous")
        );
    }
}
