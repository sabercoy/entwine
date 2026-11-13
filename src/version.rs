//! Compare version strings like `0.16.0`, `0.4.13+1` and `2.0.0-rc1`.
//!
//! Real-world versions don't all follow one standard, so this is a lenient
//! comparison: numbers compare as numbers (`16 > 9`), and words mark a
//! pre-release (`2.0.0-rc1 < 2.0.0`).

use std::cmp::Ordering;

#[derive(Debug, PartialEq, Eq)]
enum Part {
    Number(u64),
    Word(String),
}

/// `"2.0.0-rc1"` -> `[2, 0, 0, "rc", 1]`
fn parts(version: &str) -> Vec<Part> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let flush = |current: &mut String, parts: &mut Vec<Part>| {
        if !current.is_empty() {
            let part = match current.parse() {
                Ok(n) => Part::Number(n),
                Err(_) => Part::Word(current.to_ascii_lowercase()),
            };
            parts.push(part);
            current.clear();
        }
    };
    for c in version.chars() {
        if !c.is_ascii_alphanumeric() {
            flush(&mut current, &mut parts); // separator: . - + _ ~
        } else {
            // A switch between digits and letters also splits ("0rc1" -> 0, rc, 1).
            if current.chars().last().is_some_and(|last| last.is_ascii_digit() != c.is_ascii_digit()) {
                flush(&mut current, &mut parts);
            }
            current.push(c);
        }
    }
    flush(&mut current, &mut parts);
    parts
}

/// `None` when either side isn't really a version (e.g. `unversioned-...`).
pub fn compare(a: &str, b: &str) -> Option<Ordering> {
    let (a, b) = (parts(a), parts(b));
    if !matches!(a.first(), Some(Part::Number(_))) || !matches!(b.first(), Some(Part::Number(_))) {
        return None;
    }
    for i in 0..a.len().max(b.len()) {
        let ordering = match (a.get(i), b.get(i)) {
            (Some(Part::Number(x)), Some(Part::Number(y))) => x.cmp(y),
            (Some(Part::Word(x)), Some(Part::Word(y))) => x.cmp(y),
            (Some(Part::Number(_)), Some(Part::Word(_))) => Ordering::Greater,
            (Some(Part::Word(_)), Some(Part::Number(_))) => Ordering::Less,
            // One side has run out: `1.0.1 > 1.0`, but `1.0-rc1 < 1.0`.
            (Some(Part::Number(_)), None) => Ordering::Greater,
            (Some(Part::Word(_)), None) => Ordering::Less,
            (None, Some(Part::Number(_))) => Ordering::Less,
            (None, Some(Part::Word(_))) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        };
        if ordering != Ordering::Equal {
            return Some(ordering);
        }
    }
    Some(Ordering::Equal)
}

#[cfg(test)]
mod tests {
    use super::*;
    use Ordering::*;

    #[test]
    fn ordering() {
        assert_eq!(compare("0.16.0", "0.9.0"), Some(Greater));
        assert_eq!(compare("0.4.13+1", "0.4.13"), Some(Greater));
        assert_eq!(compare("2.0.0", "2.0.0-rc1"), Some(Greater));
        assert_eq!(compare("2.0.0-rc2", "2.0.0rc1"), Some(Greater));
        assert_eq!(compare("1.0", "1.0.0"), Some(Less));
        assert_eq!(compare("1.2.3", "1.2.3"), Some(Equal));
        assert_eq!(compare("unversioned-2026-11-09-120000", "1.0"), None);
    }
}
