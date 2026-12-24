//! The two parts of Python's difflib the transcript joining was tuned with.

/// Matching blocks `(a, b, size)`, longest first within each gap, returned in order.
pub fn blocks<T: PartialEq>(a: &[T], b: &[T]) -> Vec<(usize, usize, usize)> {
    let mut todo = vec![(0, a.len(), 0, b.len())];
    let mut found = Vec::new();
    while let Some((alo, ahi, blo, bhi)) = todo.pop() {
        let (i, j, n) = longest(a, b, alo, ahi, blo, bhi);
        if n == 0 {
            continue;
        }
        found.push((i, j, n));
        if alo < i && blo < j {
            todo.push((alo, i, blo, j));
        }
        if i + n < ahi && j + n < bhi {
            todo.push((i + n, ahi, j + n, bhi));
        }
    }
    found.sort_unstable();
    let mut out: Vec<(usize, usize, usize)> = Vec::new();
    for (i, j, n) in found {
        match out.last_mut() {
            Some(l) if l.0 + l.2 == i && l.1 + l.2 == j => l.2 += n,
            _ => out.push((i, j, n)),
        }
    }
    out
}

fn longest<T: PartialEq>(a: &[T], b: &[T], alo: usize, ahi: usize, blo: usize, bhi: usize) -> (usize, usize, usize) {
    let mut best = (alo, blo, 0);
    let mut prev = vec![0usize; bhi - blo + 1];
    let mut row = vec![0usize; bhi - blo + 1];
    for i in alo..ahi {
        for j in blo..bhi {
            let k = if a[i] == b[j] { prev[j - blo] + 1 } else { 0 };
            row[j - blo + 1] = k;
            if k > best.2 {
                best = (i + 1 - k, j + 1 - k, k);
            }
        }
        std::mem::swap(&mut prev, &mut row);
    }
    best
}

/// How alike two strings are, from 0 to 1.
pub fn ratio(a: &[u8], b: &[u8]) -> f64 {
    if a.is_empty() && b.is_empty() {
        return 1.0;
    }
    let same: usize = blocks(a, b).iter().map(|m| m.2).sum();
    2.0 * same as f64 / (a.len() + b.len()) as f64
}
