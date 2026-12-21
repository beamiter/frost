//! Detect an actual vertical translation. The current frame owns everything
//! outside this band, including sticky prompts and the bottom input area.
use std::ops::Range;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Shift {
    pub band: Range<usize>,
    pub rows: i32,
}

pub(super) fn detect(old: &str, new: &str, direction: i32) -> Option<Shift> {
    let (from, to) = match direction {
        1 => (old, new),
        -1 => (new, old),
        _ => return None,
    };
    let from: Vec<_> = from.split('\n').collect();
    let to: Vec<_> = to.split('\n').collect();
    let n = from.len();
    if n != to.len() || !(6..=512).contains(&n) {
        return None;
    }
    // Exclude any unchanged leading/trailing rows. Repeated blank lines
    // inside the overlap are fine, but cannot establish motion on their own.
    let top = (0..n).find(|&i| from[i] != to[i])?;
    let end = (top..n).rfind(|&i| from[i] != to[i])? + 1;
    let mut best = None;
    let mut score = 2;
    for distance in 1..=(n / 3).min(12) {
        let mut start = top;
        let mut weight = 0;
        let mut first = None;
        let mut distinct = false;
        for i in top..end.saturating_sub(distance) {
            if from[i] != to[i + distance] {
                start = i + 1;
                weight = 0;
                first = None;
                distinct = false;
                continue;
            }
            if !from[i].trim().is_empty() && from[i] != to[i] {
                weight += 1;
                distinct |= first.is_some_and(|line| line != from[i]);
                first.get_or_insert(from[i]);
            }
            if !distinct || weight < score {
                continue;
            }
            if weight == score
                && best.as_ref().is_none_or(|prev: &Shift| {
                    prev.rows.unsigned_abs() as usize != distance || prev.band.start != start
                })
            {
                best = None;
                continue;
            }
            score = weight;
            best = Some(Shift {
                band: start..i + distance + 1,
                rows: direction * distance as i32,
            });
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;
    const A: &str = "prompt\na\nb\nc\nd\ne\nf\n\n› draft\nstatus";
    const B: &str = "prompt\nx\na\nb\nc\nd\ne\n\n› draft\nstatus";

    #[test]
    fn only_the_moving_lines_slide() {
        assert_eq!(
            detect(A, B, 1),
            Some(Shift {
                band: 1..7,
                rows: 1
            })
        );
        assert_eq!(
            detect(B, A, -1),
            Some(Shift {
                band: 1..7,
                rows: -1
            })
        );
        assert_eq!(detect(B, A, 1), None);
        assert_eq!(detect(A, &A.replace("draft", "edit"), 1), None);
        assert_eq!(detect(A, &format!("{B}\n"), 1), None);
        assert_eq!(detect(A, A, 1), None);
        assert_eq!(
            detect("x\nx\nx\nx\nx\nx\ny", "y\nx\nx\nx\nx\nx\nx", 1),
            None
        );
    }

    #[test]
    fn paragraphs_and_coalesced_input_keep_whole_lines() {
        let from = "题\na\n\nb\n\nc\n\nd\n\ne\n\n\n›\nstatus";
        let to = "题\n0\n\na\n\nb\n\nc\n\nd\n\n\n›\nstatus";
        assert_eq!(
            detect(from, to, 1),
            Some(Shift {
                band: 1..10,
                rows: 2
            })
        );
    }
}
