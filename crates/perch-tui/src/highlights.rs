//! Map literal and regex matches to complete graphemes in displayed text.
use perch_core::{DisplayField, DisplayMatches, normalize};
use unicode_segmentation::UnicodeSegmentation;

#[derive(Default)]
struct Mapping {
    folded: String,
    /// One start in the normalized and display strings per grapheme.
    starts: Vec<(usize, usize)>,
}
impl Mapping {
    fn new(text: &str) -> Self {
        if text.is_ascii() {
            return Self {
                folded: text.to_ascii_lowercase(),
                starts: Vec::new(),
            };
        }
        let mut out = Self::default();
        for (byte, g) in text.grapheme_indices(true) {
            out.starts.push((out.folded.len(), byte));
            out.folded.push_str(&normalize(g));
        }
        out.starts.push((out.folded.len(), text.len()));
        out
    }
    fn graphemes(&self, lo: usize, hi: usize, normalize: bool) -> (usize, usize) {
        if self.starts.is_empty() {
            return (lo, hi);
        }
        let coord = |a: &(usize, usize)| if normalize { a.0 } else { a.1 };
        let head = self
            .starts
            .partition_point(|v| coord(v) <= lo)
            .saturating_sub(1);
        let tail = self.starts.partition_point(|v| coord(v) < hi);
        (
            self.starts[head].1,
            self.starts[tail.min(self.starts.len() - 1)].1,
        )
    }
}

fn merge(mut spans: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    spans.sort_unstable();
    let mut results: Vec<(usize, usize)> = Vec::with_capacity(spans.len());
    for (a, b) in spans.into_iter().filter(|(a, b)| a < b) {
        if let Some(last) = results.last_mut()
            && a <= last.1
        {
            last.1 = last.1.max(b);
        } else {
            results.push((a, b));
        }
    }
    results
}

pub(crate) fn spans(
    text: &str,
    wanted: &DisplayMatches,
    field: DisplayField,
) -> Vec<(usize, usize)> {
    if wanted.is_empty() {
        return Vec::new();
    }
    let map = Mapping::new(text);
    let perch_core::DisplayRanges { raw, folded } = wanted.ranges(field, text, &map.folded);
    merge(
        raw.into_iter()
            .map(|(a, b)| map.graphemes(a, b, false))
            .chain(folded.into_iter().map(|(a, b)| map.graphemes(a, b, true)))
            .collect(),
    )
}

pub(crate) fn literal_spans(text: &str, needle: &str) -> Vec<(usize, usize)> {
    let needle = normalize(needle);
    if needle.is_empty() {
        return Vec::new();
    }
    let map = Mapping::new(text);
    merge(
        map.folded
            .match_indices(&needle)
            .take(64)
            .map(|(at, hit)| map.graphemes(at, at + hit.len(), true))
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use perch_core::{Clock, Document, Query};
    #[test]
    fn literal_marks_wide_combined_halfwidth_and_zwj_clusters() {
        let text = "Ｃ＃ ﾊﾟ e\u{301} 👩‍💻 end";
        let parsed = Query::parse("title:c# title:パ title:é title:💻 NOT title:missing").unwrap();
        let expected = vec!["Ｃ＃", "ﾊﾟ", "e\u{301}", "👩‍💻"];
        let ranges = spans(text, &parsed.display_matches(), DisplayField::Title);
        assert_eq!(
            ranges
                .iter()
                .map(|(a, b)| &text[*a..*b])
                .collect::<Vec<_>>(),
            expected
        );
        let body = literal_spans("手順：Ｃａｆｅ\u{301}", "café");
        assert_eq!(body.len(), 1);
    }

    #[test]
    fn boolean_projection_does_not_mark_a_false_branch_or_negative_term() {
        let text = "rust windows";
        let q =
            Query::parse("(title:windows body:missing) OR (title:rust NOT is:starred)").unwrap();
        let d = Document {
            title: text.into(),
            ..Default::default()
        };
        let m = q.display_matches_at(&d, &Clock::local(0));
        let r = spans(text, &m, DisplayField::Title);
        assert_eq!(r, [(0, 4)]);
        assert!(spans(text, &m, DisplayField::Body).is_empty());
    }
}
