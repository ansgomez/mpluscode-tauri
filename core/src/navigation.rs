//! Slide numbers <-> PDF pages <-> Marp bespoke HTML fragments, as Swift `SlideNavigation`.


/// The PDF page index showing `slide`, clamped to the document; `None` for an empty one.
pub fn page_index_for_slide(slide: i64, page_count: usize) -> Option<usize> {
    if page_count == 0 {
        return None;
    }
    Some((slide - 1).clamp(0, page_count as i64 - 1) as usize)
}

/// The slide shown on PDF page `index`, clamped to the parsed slides; `None` when none.
pub fn slide_for_page_index(index: i64, slide_count: usize) -> Option<usize> {
    if slide_count == 0 {
        return None;
    }
    Some((index + 1).clamp(1, slide_count as i64) as usize)
}

/// The page filling most of the viewer (`(index, visible area)` pairs); `None` when none is
/// visible. Areas within 1% tie: the earlier page wins, except `at_end` (scrolled to the end
/// of the document), where the later one does.
pub fn most_visible_page(visible: &[(usize, f64)], at_end: bool) -> Option<usize> {
    let mut best: Option<(usize, f64)> = None;
    for &(index, area) in visible {
        if area <= 0.0 {
            continue;
        }
        if let Some((bi, ba)) = best {
            let tie = (ba - area).abs() <= 0.01 * ba.max(area);
            if !tie && ba > area {
                continue;
            }
            if tie && (if at_end { bi > index } else { bi < index }) {
                continue;
            }
        }
        best = Some((index, area));
    }
    best.map(|b| b.0)
}

/// The fragment (without `#`) that makes Marp's bespoke HTML show `slide`.
pub fn html_fragment(slide: usize) -> String {
    slide.max(1).to_string()
}

/// The slide a bespoke fragment points to (`#4`, `4`, or `#4.2`), clamped to the parsed
/// slides; `None` when it names no slide.
pub fn slide_from_fragment(fragment: Option<&str>, slide_count: usize) -> Option<usize> {
    if slide_count == 0 {
        return None;
    }
    let f = fragment?;
    let f = f.strip_prefix('#').unwrap_or(f);
    let digits: String = f.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    // Overflowing numbers clamp to the last slide.
    let n = digits.parse::<usize>().unwrap_or(usize::MAX);
    Some(n.clamp(1, slide_count))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_index_for_slide_is_zero_based_and_clamped() {
        assert_eq!(page_index_for_slide(1, 5), Some(0));
        assert_eq!(page_index_for_slide(5, 5), Some(4));
        assert_eq!(page_index_for_slide(9, 5), Some(4));
        assert_eq!(page_index_for_slide(0, 5), Some(0));
        assert_eq!(page_index_for_slide(3, 0), None);
    }

    #[test]
    fn slide_for_page_is_one_based_and_clamped() {
        assert_eq!(slide_for_page_index(0, 3), Some(1));
        assert_eq!(slide_for_page_index(2, 3), Some(3));
        assert_eq!(slide_for_page_index(7, 3), Some(3));
        assert_eq!(slide_for_page_index(-1, 3), Some(1));
        assert_eq!(slide_for_page_index(0, 0), None);
    }

    #[test]
    fn most_visible_page_wins() {
        assert_eq!(most_visible_page(&[(0, 100.0), (1, 60.0)], false), Some(0));
        assert_eq!(most_visible_page(&[(3, 20.0), (4, 100.0)], false), Some(4));
        assert_eq!(most_visible_page(&[(5, 50.0), (2, 50.0)], false), Some(2));
        assert_eq!(most_visible_page(&[(1, 0.0)], false), None);
        assert_eq!(most_visible_page(&[], false), None);
        assert_eq!(most_visible_page(&[(2, 10.0), (3, 100.0), (4, 100.0)], true), Some(4));
        assert_eq!(most_visible_page(&[(3, 100.0), (4, 100.0)], false), Some(3));
        assert_eq!(
            most_visible_page(&[(3, 322.4380165289256), (4, 322.4380165289255)], true),
            Some(4)
        );
    }

    #[test]
    fn html_fragment_round_trip() {
        assert_eq!(html_fragment(4), "4");
        assert_eq!(html_fragment(0), "1");
        assert_eq!(slide_from_fragment(Some("4"), 10), Some(4));
        assert_eq!(slide_from_fragment(Some("#4"), 10), Some(4));
        assert_eq!(slide_from_fragment(Some("#4.2"), 10), Some(4));
        assert_eq!(slide_from_fragment(Some("#40"), 10), Some(10));
        assert_eq!(slide_from_fragment(Some(""), 10), None);
        assert_eq!(slide_from_fragment(None, 10), None);
        assert_eq!(slide_from_fragment(Some("#intro"), 10), None);
        assert_eq!(slide_from_fragment(Some("#2"), 0), None);
    }
}
