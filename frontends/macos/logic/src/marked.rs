//! What the system UI shows for a `PinyinView`: the marked text (preedit) in the application, and the candidate list in `IMKCandidates`.
//!
//! The view's caret is a byte offset into the UTF-8 preedit; `setMarkedText:selectionRange:replacementRange:` wants UTF-16 units.

use pinshuo_frontend_core::types::PinyinView;

/// Marked text to set in the client, with the caret as a UTF-16 offset (the selection range is `(caret, 0)`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Marked {
    pub text: String,
    pub caret_utf16: usize,
}

/// The candidate list for `IMKCandidates`: only the page the Gateway sent, and the highlighted row in it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CandidateList {
    pub texts: Vec<String>,
    pub highlight: Option<usize>,
}

/// UTF-16 length of `text[..byte_offset]`, with the offset clamped to the text and moved back to a character boundary.
pub fn utf16_offset(text: &str, byte_offset: usize) -> usize {
    let mut end = byte_offset.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].encode_utf16().count()
}

/// The marked text, or `None` when there is none to show. It stays while the UI helper draws the candidate card: the application holds the composition,
/// and the card is placed by where that text is.
pub fn marked_text(view: &PinyinView) -> Option<Marked> {
    if !view.composing || view.preedit.is_empty() {
        return None;
    }
    Some(Marked {
        text: view.preedit.clone(),
        caret_utf16: utf16_offset(&view.preedit, view.cursor as usize),
    })
}

/// The candidate list, or `None` when the candidate window should be hidden.
pub fn candidate_list(view: &PinyinView) -> Option<CandidateList> {
    if !view.composing || !view.system_ui || view.page.texts.is_empty() {
        return None;
    }
    let highlight = view.page.highlight_in_page as usize;
    Some(CandidateList {
        texts: view.page.texts.clone(),
        highlight: (highlight < view.page.texts.len()).then_some(highlight),
    })
}

/// Row of a candidate the user clicked in `IMKCandidates` (it reports the string, not the row). The first match wins; duplicates on one page are not expected.
pub fn row_of(texts: &[String], chosen: &str) -> Option<usize> {
    texts.iter().position(|t| t == chosen)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pinshuo_frontend_core::types::CandidatePageView;

    fn view(preedit: &str, cursor: u32, texts: &[&str], highlight: u32) -> PinyinView {
        PinyinView {
            composing: true,
            preedit: preedit.into(),
            cursor,
            page: CandidatePageView {
                texts: texts.iter().map(|s| s.to_string()).collect(),
                highlight_in_page: highlight,
                ..Default::default()
            },
            system_ui: true,
        }
    }

    #[test]
    fn caret_is_counted_in_utf16_units() {
        assert_eq!(utf16_offset("ni hao", 2), 2);
        assert_eq!(utf16_offset("你hao", 3), 1, "one BMP character is one unit");
        assert_eq!(
            utf16_offset("𠀀a", 4),
            2,
            "a character outside the BMP is two units"
        );
        assert_eq!(
            utf16_offset("你", 1),
            0,
            "an offset inside a character moves back to its start"
        );
        assert_eq!(
            utf16_offset("ni", 99),
            2,
            "an offset past the end is clamped"
        );
    }

    #[test]
    fn composing_view_shows_marked_text_and_candidates() {
        let v = view("你hao", 6, &["好", "号"], 1);
        assert_eq!(
            marked_text(&v),
            Some(Marked {
                text: "你hao".into(),
                caret_utf16: 4
            })
        );
        assert_eq!(
            candidate_list(&v),
            Some(CandidateList {
                texts: vec!["好".into(), "号".into()],
                highlight: Some(1)
            })
        );
    }

    #[test]
    fn nothing_when_not_composing_or_taken_over() {
        let mut v = view("ni", 2, &["你"], 0);
        v.composing = false;
        assert_eq!(marked_text(&v), None);
        assert_eq!(candidate_list(&v), None);
        let mut v = view("ni", 2, &["你"], 0);
        v.system_ui = false;
        // The helper draws the card; the application keeps the composition, and only the system candidate window goes.
        assert!(marked_text(&v).is_some());
        assert_eq!(candidate_list(&v), None);
    }

    #[test]
    fn no_candidates_hides_the_window_but_keeps_the_marked_text() {
        let v = view("xyz", 3, &[], 0);
        assert!(marked_text(&v).is_some());
        assert_eq!(candidate_list(&v), None);
    }

    #[test]
    fn highlight_outside_the_page_is_dropped() {
        assert_eq!(
            candidate_list(&view("n", 1, &["那"], 3)).unwrap().highlight,
            None
        );
    }

    #[test]
    fn clicked_string_maps_back_to_its_row() {
        let texts: Vec<String> = ["那", "哪", "呢"].iter().map(|s| s.to_string()).collect();
        assert_eq!(row_of(&texts, "呢"), Some(2));
        assert_eq!(row_of(&texts, "你"), None);
    }
}
