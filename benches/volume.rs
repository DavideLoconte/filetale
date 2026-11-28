//! Volume benchmark, SUMO-sized XML pushed through a tale.
//!
//! Run with `cargo bench`. `TALE_BENCH_BYTES` sets the target volume for
//! the wide phase (default 2 GiB), `TALE_BENCH_DIR` sets where the files
//! are written (default the system temp dir).
//!
//! Two shapes, because they cost very different things.
//!
//! - Wide, every transaction is a child of a small root. `add` replays
//!   only the root, so this measures the write and serialize path at full
//!   volume
//! - Deep, a chain where each transaction builds on the previous one.
//!   `add` replays root to parent every time, so cost grows with depth.
//!   Kept small on purpose, and reported per batch so the trend is visible

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use filetale::{Command, Tale, TaleReader, TaleWriter};

const DEFAULT_TARGET_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const LINES_PER_TRANSACTION: usize = 20_000;
const DEEP_TRANSACTIONS: usize = 240;
const DEEP_LINES_PER_TRANSACTION: usize = 250;

fn main() {
    let target_bytes = std::env::var("TALE_BENCH_BYTES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(DEFAULT_TARGET_BYTES);
    let dir: PathBuf = std::env::var("TALE_BENCH_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir());
    fs::create_dir_all(&dir).expect("bench dir");

    println!("tale volume benchmark");
    println!("  target volume  {}", human_bytes(target_bytes));
    println!("  output dir     {}", dir.display());
    println!();

    wide_phase(&dir, target_bytes);
    deep_phase(&dir);
    maintenance_phase(&dir);
}

/// Full-volume path. Commits `target_bytes` of SUMO-like XML as sibling
/// transactions under a small root, then measures write, load, checkout
/// and blame against the resulting file.
fn wide_phase(dir: &Path, target_bytes: u64) {
    let bytes_per_transaction = (LINES_PER_TRANSACTION * approx_line_bytes()) as u64;
    let transactions = (target_bytes / bytes_per_transaction).max(1) as usize;

    println!("wide phase, {transactions} transactions of {LINES_PER_TRANSACTION} lines");

    let mut logical_bytes = 0u64;
    let started = Instant::now();
    let mut tale = Tale::new(vec![Command::add(0, xml_line(0, 0))], "").expect("root");
    let root = tale.root();

    let mut commit_time = Duration::ZERO;
    let mut build_time = Duration::ZERO;
    for batch in 0..transactions {
        let build_started = Instant::now();
        let mut commands = Vec::with_capacity(LINES_PER_TRANSACTION);
        for line in 0..LINES_PER_TRANSACTION {
            let text = xml_line(batch, line);
            logical_bytes += text.len() as u64 + 1;
            commands.push(Command::add(line + 1, text));
        }
        build_time += build_started.elapsed();

        let commit_started = Instant::now();
        tale.add(root, commands, "").expect("add");
        commit_time += commit_started.elapsed();
    }

    report("generate XML", build_time, logical_bytes);
    report("Tale::add (wide)", commit_time, logical_bytes);

    let path = dir.join("bench_wide.tale");
    let _ = fs::remove_file(&path);

    let write_started = Instant::now();
    let mut writer = TaleWriter::create(&path, tale).expect("create");
    let write_time = write_started.elapsed();
    let on_disk = fs::metadata(&path).expect("stat").len();
    report("TaleWriter::create", write_time, logical_bytes);
    println!(
        "  file on disk   {} ({:.2}x smaller than the raw XML)",
        human_bytes(on_disk),
        logical_bytes as f64 / on_disk.max(1) as f64
    );

    let append_started = Instant::now();
    let appended = writer
        .add(root, vec![Command::add(1, xml_line(transactions, 0))], "")
        .expect("append add");
    writer.save().expect("append save");
    println!(
        "  incremental save of 1 transaction onto {}: {:?}",
        human_bytes(on_disk),
        append_started.elapsed()
    );

    drop(writer);

    let load_started = Instant::now();
    let loaded = TaleReader::open(&path).expect("open");
    println!(
        "  TaleReader::open of {} transactions: {:?}",
        loaded.transaction_count(),
        load_started.elapsed()
    );

    let checkout_started = Instant::now();
    let document = loaded.checkout(appended).expect("checkout");
    println!(
        "  checkout of a head, {} lines: {:?}",
        document.len(),
        checkout_started.elapsed()
    );

    let blame_started = Instant::now();
    document.blame(0).expect("blame");
    println!("  blame of one line: {:?}", blame_started.elapsed());

    let reader_started = Instant::now();
    let reader = TaleReader::open(&path).expect("second open");
    println!(
        "  second TaleReader::open, {} transactions: {:?}",
        reader.transaction_count(),
        reader_started.elapsed()
    );

    drop(loaded);
    drop(reader);
    let _ = fs::remove_file(&path);
    println!("  wide phase total: {:?}", started.elapsed());
    println!();
}

/// Chain shape. Every `add` replays root to parent, so this reports cost
/// per batch of 40 transactions, where the growth is the point.
fn deep_phase(dir: &Path) {
    println!(
        "deep phase, chain of {DEEP_TRANSACTIONS} transactions of {DEEP_LINES_PER_TRANSACTION} lines"
    );

    let mut tale = Tale::new(vec![Command::add(0, xml_line(0, 0))], "").expect("root");
    let mut head = tale.root();
    let mut batch_started = Instant::now();
    let started = Instant::now();

    for index in 0..DEEP_TRANSACTIONS {
        let position = index * DEEP_LINES_PER_TRANSACTION + 1;
        let commands = (0..DEEP_LINES_PER_TRANSACTION)
            .map(|line| Command::add(position + line, xml_line(index, line)))
            .collect();
        head = tale.add(head, commands, "").expect("add");

        if (index + 1) % 40 == 0 {
            println!(
                "  transactions {:>4}..{:<4} depth {:>4}: {:?}",
                index + 1 - 40,
                index + 1,
                index + 1,
                batch_started.elapsed()
            );
            batch_started = Instant::now();
        }
    }
    println!("  chain build total: {:?}", started.elapsed());

    let path = dir.join("bench_deep.tale");
    let _ = fs::remove_file(&path);
    drop(TaleWriter::create(&path, tale).expect("create"));

    let loaded = TaleReader::open(&path).expect("open");
    let checkout_started = Instant::now();
    let document = loaded.checkout(head).expect("checkout");
    println!(
        "  checkout at depth {}, {} lines: {:?}",
        DEEP_TRANSACTIONS,
        document.len(),
        checkout_started.elapsed()
    );

    let blame_started = Instant::now();
    document.blame(document.len() / 2).expect("blame");
    println!(
        "  blame at depth {}: {:?}",
        DEEP_TRANSACTIONS,
        blame_started.elapsed()
    );

    let _ = fs::remove_file(&path);
    println!();
}

/// Whole-file maintenance, the two operations that touch every
/// transaction, `verify` and `compact`.
fn maintenance_phase(dir: &Path) {
    println!("maintenance phase");

    let mut tale = Tale::new(vec![Command::add(0, xml_line(0, 0))], "").expect("root");
    let root = tale.root();
    let mut pruned = root;
    for batch in 0..200 {
        let commands = (0..500)
            .map(|line| Command::add(line + 1, xml_line(batch, line)))
            .collect();
        pruned = tale.add(root, commands, "").expect("add");
    }

    let path = dir.join("bench_maintenance.tale");
    let _ = fs::remove_file(&path);
    let mut writer = TaleWriter::create(&path, tale).expect("create");
    let before = fs::metadata(&path).expect("stat").len();

    let verify_started = Instant::now();
    let failures = writer.verify();
    println!(
        "  verify of {} transactions, {} failures: {:?}",
        writer.transaction_count(),
        failures.len(),
        verify_started.elapsed()
    );
    println!("  note, verify decodes and caches every transaction in memory");

    writer.prune(pruned).expect("prune");
    let write_started = Instant::now();
    writer.compact().expect("compact");
    let after = fs::metadata(&path).expect("stat").len();
    println!(
        "  compaction write, {} to {}: {:?}",
        human_bytes(before),
        human_bytes(after),
        write_started.elapsed()
    );

    let _ = fs::remove_file(&path);
    println!();
}

/// One SUMO-shaped vehicle state line. Values vary per line so the text
/// doesn't compress down to nothing, which would make the volume numbers
/// meaningless.
fn xml_line(batch: usize, line: usize) -> String {
    let id = batch * 1_000_003 + line * 7919;
    format!(
        r#"    <vehicle id="veh{id}" type="passenger_{ty}" depart="{depart}.{frac:02}" x="{x}.{fx:03}" y="{y}.{fy:03}" angle="{angle}.{fa:01}" speed="{speed}.{fs:02}" lane="edge{edge}_{lane}" pos="{pos}.{fp:02}" slope="0.00"/>"#,
        ty = id % 7,
        depart = id % 86_400,
        frac = id % 100,
        x = id % 50_000,
        fx = id % 1000,
        y = (id / 3) % 50_000,
        fy = (id / 7) % 1000,
        angle = id % 360,
        fa = id % 10,
        speed = id % 40,
        fs = (id / 11) % 100,
        edge = id % 9973,
        lane = id % 4,
        pos = id % 2000,
        fp = (id / 13) % 100,
    )
}

/// Rough size of one generated line, used to pick the transaction count.
fn approx_line_bytes() -> usize {
    xml_line(1234, 5678).len() + 1
}

fn report(label: &str, elapsed: Duration, bytes: u64) {
    let seconds = elapsed.as_secs_f64().max(f64::MIN_POSITIVE);
    println!(
        "  {label:<30} {:>10} in {:>9.2?} ({:.1} MiB/s)",
        human_bytes(bytes),
        elapsed,
        bytes as f64 / seconds / (1024.0 * 1024.0)
    );
}

fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KiB", "MiB", "GiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.2} {}", UNITS[unit])
}
