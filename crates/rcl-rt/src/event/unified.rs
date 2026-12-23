//! The difference of two texts in the unified format, for the report of a
//! dry run.
//!
//! The lines that differ come from the greedy algorithm of Myers ("An
//! O(ND) Difference Algorithm and Its Variations", 1986). Its time and
//! memory grow with the number of changed lines, so it stops at
//! [`MOST_EDITS`] and shows everything between the first and the last
//! change as replaced: a diff of that size is not read line by line.
//!
//! The crate `similar` 3.3 added 217 KB to every program, because the
//! report belongs to the command line that every program has.

use std::fmt::Write;

/// The lines around a change that a hunk shows.
const CONTEXT: usize = 3;

/// The number of removed and added lines that the search goes up to.
const MOST_EDITS: usize = 1000;

/// A run of lines of the old text that a run of the new one replaces, as
/// ranges of line numbers from 0. One of them can be empty.
struct Change {
    old: std::ops::Range<usize>,
    new: std::ops::Range<usize>,
}

/// The hunks of the difference between two texts, without the two lines of
/// the header. Empty if the texts are the same.
pub fn hunks(before: &str, after: &str) -> String {
    let old: Vec<&str> = before.split_inclusive('\n').collect();
    let new: Vec<&str> = after.split_inclusive('\n').collect();
    let changes = changes(&old, &new);
    let mut out = String::new();
    let mut rest = changes.as_slice();
    while let Some(first) = rest.first() {
        // A hunk holds the changes whose context meets.
        let count = 1 + rest
            .windows(2)
            .take_while(|w| w[1].old.start - w[0].old.end <= 2 * CONTEXT)
            .count();
        let (hunk, later) = rest.split_at(count);
        rest = later;
        let last = &hunk[count - 1];
        let lead = CONTEXT.min(first.old.start);
        let tail = CONTEXT.min(old.len() - last.old.end);
        let _ = writeln!(
            out,
            "@@ -{} +{} @@",
            range(first.old.start - lead, last.old.end + tail),
            range(first.new.start - lead, last.new.end + tail)
        );
        let mut at = first.old.start - lead;
        for change in hunk {
            lines(&mut out, ' ', &old[at..change.old.start]);
            lines(&mut out, '-', &old[change.old.clone()]);
            lines(&mut out, '+', &new[change.new.clone()]);
            at = change.old.end;
        }
        lines(&mut out, ' ', &old[at..at + tail]);
    }
    out
}

/// A range of lines in the header of a hunk: the first line, from 1, and
/// the number of lines if it is not 1. An empty range names the line
/// before it.
fn range(start: usize, end: usize) -> String {
    match end - start {
        0 => format!("{start},0"),
        1 => format!("{}", start + 1),
        n => format!("{},{n}", start + 1),
    }
}

fn lines(out: &mut String, sign: char, lines: &[&str]) {
    for line in lines {
        out.push(sign);
        out.push_str(line);
        if !line.ends_with('\n') {
            out.push_str("\n\\ No newline at end of file\n");
        }
    }
}

/// The changes from `old` to `new`, in their order.
fn changes(old: &[&str], new: &[&str]) -> Vec<Change> {
    let same = |a: &[&str], b: &[&str]| a.iter().zip(b).take_while(|(a, b)| a == b).count();
    let start = same(old, new);
    let (old_rest, new_rest) = (&old[start..], &new[start..]);
    let end = old_rest
        .iter()
        .rev()
        .zip(new_rest.iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let old_rest = &old_rest[..old_rest.len() - end];
    let new_rest = &new_rest[..new_rest.len() - end];
    let (removed, added) = edits(old_rest, new_rest);

    // Lines that are neither removed nor added stand in pairs.
    let mut changes = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < removed.len() || j < added.len() {
        let (i0, j0) = (i, j);
        while removed.get(i) == Some(&true) {
            i += 1;
        }
        while added.get(j) == Some(&true) {
            j += 1;
        }
        if (i, j) == (i0, j0) {
            i += 1;
            j += 1;
        } else {
            changes.push(Change {
                old: start + i0..start + i,
                new: start + j0..start + j,
            });
        }
    }
    changes
}

/// Which lines of `old` are removed and which lines of `new` are added.
fn edits(old: &[&str], new: &[&str]) -> (Vec<bool>, Vec<bool>) {
    let (n, m) = (old.len(), new.len());
    let mut removed = vec![false; n];
    let mut added = vec![false; m];
    // `furthest[k]` is the furthest line of `old` that a path with the
    // edits so far reaches on the diagonal `k`: `n` lines of `old` and
    // `n - k` lines of `new`. The diagonals run from -limit - 1 to
    // limit + 1; `at` gives the index of one.
    let limit = MOST_EDITS.min(n + m);
    let at = |k: isize| k.wrapping_add_unsigned(limit + 1) as usize;
    let mut furthest = vec![0usize; 2 * limit + 3];
    // The state before each number of edits, to walk back.
    let mut states: Vec<Vec<usize>> = Vec::new();
    // Whether the path to `k` with `d` edits comes from the diagonal above,
    // with a line added.
    let from_above =
        |f: &dyn Fn(isize) -> usize, d: isize, k: isize| k == -d || (k != d && f(k - 1) < f(k + 1));
    let found = 'search: {
        for d in 0..=limit as isize {
            // Only the diagonals that `d` edits can reach.
            states.push(furthest[at(-d - 1)..=at(d + 1)].to_vec());
            for k in (-d..=d).step_by(2) {
                let mut x = if from_above(&|k| furthest[at(k)], d, k) {
                    furthest[at(k + 1)]
                } else {
                    furthest[at(k - 1)] + 1
                };
                // The path can leave the texts; it then never reaches the end.
                while let Some(y) = x.checked_add_signed(-k)
                    && x < n
                    && y < m
                    && old[x] == new[y]
                {
                    x += 1;
                }
                furthest[at(k)] = x;
                if x >= n && x.checked_add_signed(-k).is_some_and(|y| y >= m) {
                    break 'search true;
                }
            }
        }
        false
    };
    if !found {
        removed.fill(true);
        added.fill(true);
        return (removed, added);
    }
    let (mut x, mut y) = (n, m);
    for (d, state) in states.iter().enumerate().skip(1).rev() {
        let d = d as isize;
        let f = |k: isize| state[(k + d + 1) as usize];
        let k = x as isize - y as isize;
        let from = if from_above(&f, d, k) { k + 1 } else { k - 1 };
        x = f(from);
        y = (x as isize - from) as usize;
        if from > k {
            added[y] = true;
        } else {
            removed[x] = true;
        }
    }
    (removed, added)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hunks_of_two_texts() {
        let ten = "1\n2\n3\n4\n5\n6\n7\n8\n9\n10\n";
        let rows = [
            ("the same text", "a\nb\n", "a\nb\n", ""),
            ("two empty texts", "", "", ""),
            ("a new text", "", "a\nb\n", "@@ -0,0 +1,2 @@\n+a\n+b\n"),
            ("a text that goes", "a\n", "", "@@ -1 +0,0 @@\n-a\n"),
            (
                "a line in the middle, with three lines around it",
                ten,
                "1\n2\n3\n4\n5\nsix\n7\n8\n9\n10\n",
                "@@ -3,7 +3,7 @@\n 3\n 4\n 5\n-6\n+six\n 7\n 8\n 9\n",
            ),
            (
                "an added line",
                ten,
                "1\n2\n3\n4\n5\n5b\n6\n7\n8\n9\n10\n",
                "@@ -3,6 +3,7 @@\n 3\n 4\n 5\n+5b\n 6\n 7\n 8\n",
            ),
            (
                "two changes whose context meets are one hunk",
                ten,
                "one\n2\n3\n4\n5\n6\n7\n9\n10\n",
                "@@ -1,10 +1,9 @@\n-1\n+one\n 2\n 3\n 4\n 5\n 6\n 7\n-8\n 9\n 10\n",
            ),
            (
                "a line end that is missing",
                "a\nb",
                "a\nb\n",
                "@@ -1,2 +1,2 @@\n a\n-b\n\\ No newline at end of file\n+b\n",
            ),
            (
                "the common lines stay",
                "a\nb\nc\na\nb\nb\na\n",
                "c\nb\na\nb\na\nc\n",
                "@@ -1,7 +1,6 @@\n-a\n-b\n c\n+b\n a\n b\n-b\n a\n+c\n",
            ),
        ];
        for (name, before, after, want) in rows {
            assert_eq!(hunks(before, after), want, "{name}");
        }
    }

    #[test]
    fn changes_far_apart_are_two_hunks() {
        let text = |first: &str, last: &str| {
            let middle: String = (0..7).map(|i| format!("{i}\n")).collect();
            format!("{first}\n{middle}{last}\n")
        };
        assert_eq!(
            hunks(&text("a", "b"), &text("c", "d")),
            "@@ -1,4 +1,4 @@\n-a\n+c\n 0\n 1\n 2\n@@ -6,4 +6,4 @@\n 4\n 5\n 6\n-b\n+d\n"
        );
    }

    /// Applies the edits to `old`: what stays, with what is added.
    fn apply(old: &[&str], new: &[&str]) -> String {
        let mut out = String::new();
        let mut at = 0;
        for c in changes(old, new) {
            old[at..c.old.start].iter().for_each(|l| out.push_str(l));
            new[c.new].iter().for_each(|l| out.push_str(l));
            at = c.old.end;
        }
        old[at..].iter().for_each(|l| out.push_str(l));
        out
    }

    #[test]
    fn the_changes_turn_the_old_text_into_the_new_one() {
        // A small generator, so that a failure can be repeated.
        let mut state = 0x2545_f491_4f6c_dd1du64;
        let mut next = move |below: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % below
        };
        let words = ["a\n", "b\n", "c\n", "d\n", "e\n"];
        for round in 0..2000 {
            let mut text = |most: u64| -> Vec<&str> {
                let len = next(most);
                (0..len).map(|_| words[next(5) as usize]).collect()
            };
            let (old, new) = (text(40), text(40));
            assert_eq!(apply(&old, &new), new.concat(), "round {round}");
        }
    }

    #[test]
    fn a_large_difference_is_shown_as_replaced() {
        let old: String = (0..MOST_EDITS)
            .map(|i| format!("old {i}\nsame\n"))
            .collect();
        let new: String = (0..MOST_EDITS)
            .map(|i| format!("new {i}\nsame\n"))
            .collect();
        let got = hunks(&old, &new);
        let count = |sign: char| got.lines().filter(|l| l.starts_with(sign)).count();
        let changed = 2 * MOST_EDITS - 1;
        assert_eq!((count('-'), count('+'), count(' ')), (changed, changed, 1));
    }
}
