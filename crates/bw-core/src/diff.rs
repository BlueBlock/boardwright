//! Pure-Rust line-level diff helper for post revision history.

use std::cmp::max;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffLine {
    Context(String),
    Added(String),
    Removed(String),
}

/// Computes a line-by-line LCS diff between `old` and `new`.
/// Bounds LCS table size to avoid quadratic blowup on huge inputs.
#[must_use]
pub fn compute_line_diff(old: &str, new: &str) -> Vec<DiffLine> {
    let old_lines: Vec<&str> = old.lines().collect();
    let new_lines: Vec<&str> = new.lines().collect();

    if old_lines.len().saturating_mul(new_lines.len()) > 250_000 {
        let mut fallback = Vec::with_capacity(old_lines.len() + new_lines.len());
        for line in old_lines {
            fallback.push(DiffLine::Removed(line.to_string()));
        }
        for line in new_lines {
            fallback.push(DiffLine::Added(line.to_string()));
        }
        return fallback;
    }

    let m = old_lines.len();
    let n = new_lines.len();
    let mut dp = vec![vec![0usize; n + 1]; m + 1];

    for i in (0..m).rev() {
        for j in (0..n).rev() {
            dp[i][j] = if old_lines[i] == new_lines[j] {
                1 + dp[i + 1][j + 1]
            } else {
                max(dp[i + 1][j], dp[i][j + 1])
            };
        }
    }

    let mut out = Vec::new();
    let (mut i, mut j) = (0usize, 0usize);
    while i < m && j < n {
        if old_lines[i] == new_lines[j] {
            out.push(DiffLine::Context(old_lines[i].to_string()));
            i += 1;
            j += 1;
        } else if dp[i + 1][j] >= dp[i][j + 1] {
            out.push(DiffLine::Removed(old_lines[i].to_string()));
            i += 1;
        } else {
            out.push(DiffLine::Added(new_lines[j].to_string()));
            j += 1;
        }
    }
    while i < m {
        out.push(DiffLine::Removed(old_lines[i].to_string()));
        i += 1;
    }
    while j < n {
        out.push(DiffLine::Added(new_lines[j].to_string()));
        j += 1;
    }
    out
}
