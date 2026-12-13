//! Slide splitting and titles, as the Swift `SlideParser`.


#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Slide {
    /// 1-based.
    pub number: usize,
    pub title: String,
    pub text: String,
}

fn is_separator(s: &str) -> bool {
    s.trim_end_matches([' ', '\t']) == "---"
}

fn is_blank(s: &str) -> bool {
    s.trim_matches([' ', '\t']).is_empty()
}

/// Splits Markdown into slides on `---` lines, ignoring front matter, fenced code
/// blocks and HTML comments.
pub fn parse_slides(markdown: &str) -> Vec<Slide> {
    // One leading UTF-8 BOM (Windows editors), as discovery: else the front matter opener is
    // not seen and every slide number is one too high.
    let markdown = markdown.strip_prefix('\u{feff}').unwrap_or(markdown);
    let lines: Vec<&str> = markdown
        .split('\n')
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect();

    let mut index = 0;
    if is_separator(lines[0]) {
        if let Some(close) = lines.iter().skip(1).position(|l| is_separator(l)) {
            index = close + 2;
        }
    }

    // Each group: its lines, and the visible text of each (outside fences/comments).
    let mut groups: Vec<(Vec<&str>, Vec<String>)> = vec![(vec![], vec![])];
    let mut state = LineState::default();
    for line in &lines[index..] {
        let scan = state.scan(line);
        if scan.is_separator {
            groups.push((vec![], vec![]));
        } else {
            let g = groups.last_mut().unwrap();
            g.0.push(line);
            g.1.push(scan.visible);
        }
    }

    // Drop only the synthetic tail after a trailing separator (empty lines, no spaces).
    if groups.len() > 1 && groups.last().unwrap().0.iter().all(|l| l.is_empty()) {
        groups.pop();
    }

    groups
        .into_iter()
        .enumerate()
        .map(|(i, (lines, visible))| {
            let mut body = &lines[..];
            while let Some(f) = body.first() {
                if is_blank(f) { body = &body[1..] } else { break }
            }
            while let Some(l) = body.last() {
                if is_blank(l) { body = &body[..body.len() - 1] } else { break }
            }
            Slide { number: i + 1, title: title_of(&visible), text: body.join("\n") }
        })
        .collect()
}

/// Numbers (in `after`) of slides whose text differs from the slide with the same
/// number in `before`, including slides that were added.
pub fn changed_slides(before: &str, after: &str) -> Vec<usize> {
    let b = parse_slides(before);
    parse_slides(after)
        .into_iter()
        .filter(|s| b.get(s.number - 1).map(|o| o.text != s.text).unwrap_or(true))
        .map(|s| s.number)
        .collect()
}

#[derive(Default)]
struct LineState {
    fence: Option<(char, usize)>,
    in_comment: bool,
}

#[derive(Default)]
struct Scan {
    is_separator: bool,
    /// The line with comments removed; empty inside fences and comments.
    visible: String,
}

impl LineState {
    /// Shared code-fence / HTML-comment state machine, used for both splitting and
    /// titles so they cannot disagree.
    fn scan(&mut self, line: &str) -> Scan {
        let mut result = Scan::default();
        let mut rest: String = line.to_string();
        if self.in_comment {
            match rest.find("-->") {
                None => return result,
                Some(p) => {
                    rest = rest[p + 3..].to_string();
                    self.in_comment = false;
                }
            }
        } else {
            let t = line.trim_start_matches(' ');
            let mut run: Option<(char, usize)> = None;
            if line.len() - t.len() <= 3 {
                if let Some(c) = t.chars().next().filter(|c| *c == '`' || *c == '~') {
                    let n = t.chars().take_while(|x| *x == c).count();
                    if n >= 3 {
                        run = Some((c, n));
                    }
                }
            }
            if let Some((m, len)) = self.fence {
                if let Some((c, n)) = run {
                    if c == m && n >= len && t.trim_matches([' ', '\t']).chars().all(|x| x == c) {
                        self.fence = None;
                    }
                }
                return result;
            }
            if let Some(r) = run {
                self.fence = Some(r);
                return result;
            }
            if is_separator(line) {
                result.is_separator = true;
                return result;
            }
        }
        while let Some(o) = rest.find("<!--") {
            if let Some(c) = rest[o + 4..].find("-->") {
                rest.replace_range(o..o + 4 + c + 3, "");
            } else {
                rest.truncate(o);
                self.in_comment = true;
            }
        }
        result.visible = rest;
        result
    }
}

fn title_of(visible: &[String]) -> String {
    let mut first_text: Option<&str> = None;
    for line in visible {
        let t = line.trim_matches([' ', '\t']);
        if t.is_empty() {
            continue;
        }
        if t.starts_with('#') {
            return clean(t);
        }
        if first_text.is_none() {
            first_text = Some(t);
        }
    }
    first_text.map(clean).unwrap_or_default()
}

fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// Replaces `delim X delim` by `X` (X lazy, >= 1 char, no edge whitespace, and for the
/// single-char delimiters no edge delimiter char), optionally only at word boundaries.
fn strip_emphasis(s: &str, delim: char, count: usize, word_bounded: bool) -> String {
    let c: Vec<char> = s.chars().collect();
    let edge_ok = |ch: char| !ch.is_whitespace() && (count == 2 || ch != delim);
    let is_delim_at = |i: usize| i + count <= c.len() && c[i..i + count].iter().all(|x| *x == delim);
    let mut out = String::new();
    let mut i = 0;
    while i < c.len() {
        if is_delim_at(i)
            && (!word_bounded || i == 0 || !is_word(c[i - 1]))
            && i + count < c.len()
            && edge_ok(c[i + count])
        {
            let found = (i + count + 1..c.len()).find(|&j| {
                is_delim_at(j)
                    && edge_ok(c[j - 1])
                    && (!word_bounded || j + count >= c.len() || !is_word(c[j + count]))
            });
            if let Some(j) = found {
                out.extend(&c[i + count..j]);
                i = j + count;
                continue;
            }
        }
        out.push(c[i]);
        i += 1;
    }
    out
}

fn clean(s: &str) -> String {
    let t = s.trim_start_matches('#').trim_start_matches(' ');
    let t = strip_emphasis(t, '*', 2, false);
    let t = strip_emphasis(&t, '_', 2, true);
    let t = strip_emphasis(&t, '*', 1, false);
    let t = strip_emphasis(&t, '_', 1, true);
    t.trim_matches([' ', '\t']).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn titles(s: &[Slide]) -> Vec<&str> {
        s.iter().map(|x| x.title.as_str()).collect()
    }

    #[test]
    fn front_matter_is_not_a_slide() {
        let s = parse_slides("---\nmarp: true\n---\n# A\n\n---\n\n## B\n");
        assert_eq!(titles(&s), ["A", "B"]);
        assert_eq!(s.iter().map(|x| x.number).collect::<Vec<_>>(), [1, 2]);
    }

    #[test]
    fn utf8_bom_before_front_matter_is_ignored() {
        // Windows editors write a BOM; slide 1 must still be the first real slide (as the PDF).
        let s = parse_slides("\u{feff}---\nmarp: true\n---\n# A\n\n---\n\n## B\n");
        assert_eq!(titles(&s), ["A", "B"]);
        assert_eq!(s[0].number, 1);
        // Only one BOM is stripped, and only at the start.
        assert_eq!(titles(&parse_slides("\u{feff}# A\n---\n# B\n")), ["A", "B"]);
    }

    #[test]
    fn front_matter_only_gives_one_empty_slide() {
        let s = parse_slides("---\nmarp: true\n---\n");
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].title, "");
    }

    #[test]
    fn unclosed_front_matter_opener_is_a_separator() {
        assert_eq!(parse_slides("---\n# A\n").len(), 2);
    }

    #[test]
    fn no_front_matter() {
        assert_eq!(parse_slides("# A\n---\n# B\n---\n# C").len(), 3);
    }

    #[test]
    fn fenced_code_dashes_do_not_split() {
        let md = "# A\n\n```\na\n---\nb\n```\n\n---\n# B\n\n~~~\n---\n~~~\n";
        let s = parse_slides(md);
        assert_eq!(s.len(), 2);
        assert!(s[0].text.contains("```\na\n---\nb\n```"));
    }

    #[test]
    fn dashes_in_front_matter_block_only() {
        // Separators inside the front matter never count; deck is one slide.
        let s = parse_slides("---\nmarp: true\ntheme: x\n---\n# Only\n");
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].title, "Only");
    }

    #[test]
    fn title_falls_back_to_first_text_line() {
        let s = parse_slides("<!-- _class: lead -->\n\nHello world\n");
        assert_eq!(s[0].title, "Hello world");
    }

    #[test]
    fn empty_slide_title() {
        let s = parse_slides("# A\n---\n  \n---\n# C");
        assert_eq!(s.len(), 3);
        assert_eq!(s[1].title, "");
        let w = parse_slides("  \n ");
        assert!(w.len() == 1 && w[0].title.is_empty());
    }

    #[test]
    fn heading_markers_stripped() {
        assert_eq!(parse_slides("### **Bold** title")[0].title, "Bold title");
        assert_eq!(parse_slides("# _Em_ and __x__")[0].title, "Em and x");
    }

    #[test]
    fn trailing_separator_makes_no_empty_last_slide() {
        assert_eq!(parse_slides("# A\n---\n").len(), 1);
    }

    #[test]
    fn text_is_trimmed_and_trailing_spaces_separator_works() {
        let s = parse_slides("\n# A\nbody\n\n---   \n# B");
        assert_eq!(s.len(), 2);
        assert_eq!(s[0].text, "# A\nbody");
    }

    #[test]
    fn crlf_input() {
        let s = parse_slides("# A\r\n---\r\n# B\r\n");
        assert_eq!(titles(&s), ["A", "B"]);
        assert_eq!(s[0].text, "# A");
    }

    #[test]
    fn multiline_comment_skipped_for_title() {
        assert_eq!(parse_slides("<!--\nnotes\n-->\n# T")[0].title, "T");
    }

    #[test]
    fn trailing_blank_handling() {
        assert_eq!(parse_slides("# A\n---\n \n").len(), 2);
        assert_eq!(parse_slides("# A\n---\n\n").len(), 1);
    }

    #[test]
    fn title_honors_fence_rules() {
        assert_eq!(parse_slides("```\n~~~\n# Code\n```\n# Real")[0].title, "Real");
        assert_eq!(parse_slides("```\n<!--\n```\n# Real")[0].title, "Real");
    }

    #[test]
    fn title_preserves_literal_markers() {
        assert_eq!(parse_slides("# snake_case")[0].title, "snake_case");
        assert_eq!(parse_slides("# 2 * 3")[0].title, "2 * 3");
        assert_eq!(parse_slides("# *x* and _y_")[0].title, "x and y");
    }

    #[test]
    fn comment_is_opaque_to_fences() {
        let s = parse_slides("<!--\n```\n-->\n# Code\n```\n# Real");
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].title, "Code");
    }

    #[test]
    fn separator_inside_comment_does_not_split() {
        assert_eq!(parse_slides("# A\n<!--\n---\n-->\n# still A").len(), 1);
    }

    #[test]
    fn fence_is_opaque_to_comment_markers() {
        let s = parse_slides("```\n<!--\n```\n---\n# B");
        assert_eq!(s.len(), 2);
        assert_eq!(s[1].title, "B");
    }

    #[test]
    fn changed_slides_text_differs() {
        let before = "# A\n---\n# B\n---\n# C";
        assert!(changed_slides(before, before).is_empty());
        assert_eq!(changed_slides(before, "# A\n---\n# B2\n---\n# C"), [2]);
        // Added slide at the end.
        assert_eq!(changed_slides(before, "# A\n---\n# B\n---\n# C\n---\n# D"), [4]);
    }

    #[test]
    fn changed_slides_with_inserted_slide() {
        let before = "# A\n---\n# B\n---\n# C";
        let after = "# A\n---\n# X\n---\n# B\n---\n# C";
        // Compared by number: 2 (X vs B), 3 (B vs C), 4 (added).
        assert_eq!(changed_slides(before, after), [2, 3, 4]);
    }
}
