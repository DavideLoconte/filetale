//! Line diff to `Add` and `Del` commands, behind `Tale::commit`.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use crate::command::Command;

/// Returns the commands that turn `old` into `new`, from an LCS line diff.
///
/// Consecutive deletes at one position merge into a single `Del`.
/// The unchanged head and tail are skipped first.
/// The O(n*m) table covers the changed region.
/// Lines compare by hash inside the table.
/// The contents are checked when the hashes agree.
/// Still O(n*m) space for a full rewrite, 4 bytes a cell. Myers O(ND) is
/// the upgrade if whole-file replacements of big files show up.
pub(crate) fn to_commands<A, B>(old: &[A], new: &[B]) -> Vec<Command>
where
    A: AsRef<str>,
    B: AsRef<str>,
{
    let same = |a: &A, b: &B| a.as_ref() == b.as_ref();
    let prefix = old.iter().zip(new).take_while(|(a, b)| same(a, b)).count();
    let (old, new) = (&old[prefix..], &new[prefix..]);
    let suffix = old
        .iter()
        .rev()
        .zip(new.iter().rev())
        .take_while(|(a, b)| same(a, b))
        .count();
    let old = &old[..old.len() - suffix];
    let new = &new[..new.len() - suffix];

    let hash = |s: &str| {
        let mut h = DefaultHasher::new();
        s.hash(&mut h);
        h.finish()
    };
    let old_hash: Vec<u64> = old.iter().map(|s| hash(s.as_ref())).collect();
    let new_hash: Vec<u64> = new.iter().map(|s| hash(s.as_ref())).collect();
    let equal = |i: usize, j: usize| old_hash[i] == new_hash[j] && same(&old[i], &new[j]);

    let n = old.len();
    let m = new.len();
    let width = m + 1;
    // dp[i][j] is the longest common subsequence of old[i..] and new[j..],
    // flattened row-major.
    let mut dp = vec![0u32; (n + 1) * width];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[i * width + j] = if equal(i, j) {
                dp[(i + 1) * width + j + 1] + 1
            } else {
                dp[(i + 1) * width + j].max(dp[i * width + j + 1])
            };
        }
    }

    let mut commands = Vec::new();
    let mut i = 0;
    let mut j = 0;
    let mut position = prefix;
    while i < n || j < m {
        if i < n && j < m && equal(i, j) {
            // Line kept, so skip over it.
            i += 1;
            j += 1;
            position += 1;
        } else if j < m && (i == n || dp[i * width + j + 1] >= dp[(i + 1) * width + j]) {
            commands.push(Command::add(position, new[j].as_ref()));
            j += 1;
            position += 1;
        } else {
            match commands.last_mut() {
                Some(Command::Del { position: p, count }) if *p == position => *count += 1,
                _ => commands.push(Command::del(position, 1)),
            }
            i += 1;
            // `position` stays put. A delete shifts the next old line into
            // this same slot.
        }
    }
    commands
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(s: &str) -> Vec<String> {
        crate::tale::split_lines(s)
            .into_iter()
            .map(str::to_string)
            .collect()
    }

    fn apply(old: &[String], commands: &[Command]) -> Vec<String> {
        let mut doc = old.to_vec();
        for command in commands {
            match command {
                Command::Add { position, text } => doc.insert(*position, text.clone()),
                Command::Del { position, count } => {
                    for _ in 0..*count {
                        doc.remove(*position);
                    }
                }
                Command::Upd { .. } => unreachable!("to_commands never emits Upd"),
            }
        }
        doc
    }

    #[test]
    fn no_change() {
        let old = lines("a\nb\nc");
        let commands = to_commands(&old, &old);
        assert!(commands.is_empty());
    }

    #[test]
    fn pure_insertion() {
        let old = lines("a\nc");
        let new = lines("a\nb\nc");
        let commands = to_commands(&old, &new);
        assert_eq!(apply(&old, &commands), new);
    }

    #[test]
    fn pure_deletion() {
        let old = lines("a\nb\nc");
        let new = lines("a\nc");
        let commands = to_commands(&old, &new);
        assert_eq!(apply(&old, &commands), new);
        // b is a single line removed at position 1.
        assert_eq!(commands, vec![Command::del(1, 1)]);
    }

    #[test]
    fn replacement_and_reorder() {
        let old = lines("a\nb\nc\nd");
        let new = lines("a\nx\nd\nc");
        let commands = to_commands(&old, &new);
        assert_eq!(apply(&old, &commands), new);
    }

    #[test]
    fn edit_in_the_middle_of_a_large_file() {
        let old: Vec<String> = (0..5000).map(|i| format!("line {i}")).collect();
        let mut new = old.clone();
        new[2500] = "changed".to_string();
        new.insert(2501, "inserted".to_string());
        let commands = to_commands(&old, &new);
        assert_eq!(apply(&old, &commands), new);
        // Only the changed region is touched, at absolute positions.
        assert_eq!(
            commands,
            vec![
                Command::add(2500, "changed"),
                Command::add(2501, "inserted"),
                Command::del(2502, 1),
            ]
        );
    }

    #[test]
    fn empty_to_full() {
        let old: Vec<String> = Vec::new();
        let new = lines("a\nb");
        let commands = to_commands(&old, &new);
        assert_eq!(apply(&old, &commands), new);
    }

    #[test]
    fn full_to_empty() {
        let old = lines("a\nb");
        let new: Vec<String> = Vec::new();
        let commands = to_commands(&old, &new);
        assert_eq!(apply(&old, &commands), new);
        assert_eq!(commands, vec![Command::del(0, 2)]);
    }
}
