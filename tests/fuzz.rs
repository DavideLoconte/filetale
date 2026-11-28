//! Seeded random tests, std only. A failure prints its seed: rerun with
//! `FUZZ_SEED=<n> cargo test --test fuzz`. `FUZZ_ITERS` raises the count.
// ponytail: no shrinking, no coverage guidance. cargo-fuzz if this ever finds nothing but should.

use filetale::{Tale, TaleReader, TaleWriter, TransactionId};

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

fn seeds() -> impl Iterator<Item = u64> {
    let var = |k: &str| std::env::var(k).ok().and_then(|v| v.parse::<u64>().ok());
    match var("FUZZ_SEED") {
        Some(s) => s..s + 1,
        None => 1..1 + var("FUZZ_ITERS").unwrap_or(200),
    }
}

/// A small alphabet, so lines repeat and the diff sees real ambiguity.
fn random_text(rng: &mut Rng) -> String {
    let n = rng.below(12);
    (0..n)
        .map(|_| ["a", "b", "c", "", "same line"][rng.below(5)])
        .collect::<Vec<_>>()
        .join("\n")
}

fn path(name: &str, seed: u64) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "tale_fuzz_{name}_{}_{seed}.tale",
        std::process::id()
    ))
}

fn cleanup(p: &std::path::Path) {
    let _ = std::fs::remove_file(p);
    let _ = std::fs::remove_file(format!("{}.lock", p.display()));
}

/// Builds a random tree of commits and returns each id with its text.
fn random_tale(rng: &mut Rng) -> (Tale, Vec<(TransactionId, String)>) {
    let text = random_text(rng);
    let mut tale = Tale::from_text(&text, "");
    let mut nodes = vec![(tale.root(), text)];
    for _ in 0..rng.below(15) {
        let parent = nodes[rng.below(nodes.len())].0;
        let text = random_text(rng);
        let id = tale.commit(parent, &text, "").unwrap();
        nodes.push((id, text));
    }
    (tale, nodes)
}

fn expected(text: &str) -> Vec<String> {
    let t = Tale::from_text(text, "");
    t.checkout(t.root())
        .unwrap()
        .lines()
        .iter()
        .map(|s| s.to_string())
        .collect()
}

#[test]
fn commit_checkout_and_disk_roundtrip() {
    for seed in seeds() {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let (tale, nodes) = random_tale(&mut rng);
        for (id, text) in &nodes {
            assert_eq!(
                tale.checkout(*id).unwrap().lines(),
                expected(text),
                "seed {seed}"
            );
        }

        let p = path("rt", seed);
        cleanup(&p);
        drop(TaleWriter::create(&p, tale).unwrap());
        let reader = TaleReader::open(&p).unwrap();
        assert!(reader.verify().is_empty(), "seed {seed}");
        for (id, text) in &nodes {
            assert_eq!(
                reader.checkout(*id).unwrap().lines(),
                expected(text),
                "seed {seed}"
            );
        }
        drop(reader);
        cleanup(&p);
    }
}

/// Garbage in must come out as an `Err` or a verify failure, never a panic.
#[test]
fn corrupted_files_do_not_panic() {
    for seed in seeds() {
        let mut rng = Rng(seed.wrapping_mul(0x2545_F491_4F6C_DD1D) | 1);
        let (tale, nodes) = random_tale(&mut rng);
        let p = path("bad", seed);
        cleanup(&p);
        drop(TaleWriter::create(&p, tale).unwrap());

        let mut bytes = std::fs::read(&p).unwrap();
        for _ in 0..1 + rng.below(4) {
            let i = rng.below(bytes.len());
            bytes[i] ^= 1 << rng.below(8);
        }
        if rng.below(3) == 0 {
            bytes.truncate(rng.below(bytes.len()));
        }
        std::fs::write(&p, &bytes).unwrap();

        if let Ok(reader) = TaleReader::open(&p) {
            let _ = reader.verify();
            for (id, _) in &nodes {
                let _ = reader.checkout(*id);
            }
        }
        cleanup(&p);
    }
}
