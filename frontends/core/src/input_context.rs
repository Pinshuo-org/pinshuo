//! Capture of the input context (decision 0022 / ADR 0022): app identifier, input field type, and text before the cursor, sent to the Gateway with the first key press of a composition.
//!
//! Off by default; collected only when the environment variable `PINSHUO_CONTEXT=1` (or `true`, `on`) is set. The collected content is sent only to the local Gateway (it uses it only to re-rank candidates,
//! and does not forward it to backends). The log records only counts, not the app identifier or the text. Password-type fields collect no content: neither the app identifier nor the surrounding text is sent,
//! only the field type (`SENSITIVE`), so the Gateway does not learn from this composition (decision 0037 / ADR 0037). A type is not content, so sensitive fields send it whether or not collection is on
//! (the adapter layer uses [`kind_only`]).

use pinshuo_proto::client as pb;

/// Maximum number of characters before the cursor to send. The Gateway truncates it again.
pub const MAX_BEFORE_CHARS: usize = 256;

/// Whether to collect.
pub fn enabled() -> bool {
    parse_switch(std::env::var("PINSHUO_CONTEXT").ok().as_deref())
}

fn parse_switch(value: Option<&str>) -> bool {
    matches!(
        value.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("1" | "true" | "on" | "yes")
    )
}

/// Builds the context from the raw information given by the adapter layer.
///
/// - `app_id`: app identifier; an empty string means it is unavailable.
/// - `kind`: input field type. `Sensitive` returns only the type ([`kind_only`]), with no app identifier or text.
/// - `surrounding`: all the text in the input field; `cursor_chars` is how many characters are before the cursor; `surrounding` is `None` when the text is unknown.
///
/// Returns `None` when there is no information at all.
pub fn build(
    app_id: &str,
    kind: pb::InputFieldKind,
    surrounding: Option<&str>,
    cursor_chars: usize,
) -> Option<pb::InputContext> {
    if kind == pb::InputFieldKind::Sensitive {
        return kind_only(kind);
    }
    let before = surrounding.map(|text| before_cursor(text, cursor_chars)).unwrap_or_default();
    if app_id.is_empty() && before.is_empty() {
        return None;
    }
    Some(pb::InputContext {
        app_id: app_id.to_string(),
        field_kind: kind as i32,
        before_cursor: before,
    })
}

/// A context with only the input field type: sensitive fields use it to tell the Gateway "do not learn from this composition" (decision 0037 / ADR 0037). Other types return `None`:
/// when collection is off, ordinary fields send nothing.
pub fn kind_only(kind: pb::InputFieldKind) -> Option<pb::InputContext> {
    (kind == pb::InputFieldKind::Sensitive).then(|| pb::InputContext {
        app_id: String::new(),
        field_kind: kind as i32,
        before_cursor: String::new(),
    })
}

/// The last [`MAX_BEFORE_CHARS`] characters before the cursor. If the cursor is beyond the end of the text, takes up to the end of the text.
fn before_cursor(text: &str, cursor_chars: usize) -> String {
    let upto: Vec<char> = text.chars().take(cursor_chars).collect();
    let skip = upto.len().saturating_sub(MAX_BEFORE_CHARS);
    upto[skip..].iter().collect()
}

/// One line for the log: only whether there is any text and its character count, no content.
pub fn summary(context: &pb::InputContext) -> String {
    format!(
        "pinshuo: input context sent (app={}, before_chars={})",
        !context.app_id.is_empty(),
        context.before_cursor.chars().count()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switch_is_off_unless_asked() {
        assert!(!parse_switch(None));
        assert!(!parse_switch(Some("")));
        assert!(!parse_switch(Some("0")));
        assert!(parse_switch(Some("1")));
        assert!(parse_switch(Some(" ON ")));
    }

    #[test]
    fn sensitive_field_sends_the_kind_only() {
        let ctx = build("firefox", pb::InputFieldKind::Sensitive, Some("hunter2"), 7).expect("type only");
        assert_eq!(ctx.field_kind, pb::InputFieldKind::Sensitive as i32);
        assert!(ctx.app_id.is_empty(), "no app identifier");
        assert!(ctx.before_cursor.is_empty(), "no surrounding text");
        // With neither an app identifier nor text, it is also only the type.
        assert_eq!(build("", pb::InputFieldKind::Sensitive, None, 0), Some(ctx));
    }

    #[test]
    fn kind_only_is_for_sensitive_fields_alone() {
        assert!(kind_only(pb::InputFieldKind::Sensitive).is_some());
        for kind in [
            pb::InputFieldKind::Unspecified,
            pb::InputFieldKind::Normal,
            pb::InputFieldKind::Url,
            pb::InputFieldKind::Terminal,
        ] {
            assert!(kind_only(kind).is_none(), "{kind:?}");
        }
    }

    #[test]
    fn nothing_known_is_none() {
        assert!(build("", pb::InputFieldKind::Normal, None, 0).is_none());
        assert!(build("", pb::InputFieldKind::Normal, Some("后面的字"), 0).is_none());
    }

    #[test]
    fn only_text_before_the_cursor_is_taken() {
        let ctx = build("kate", pb::InputFieldKind::Normal, Some("前面的字|后面的字"), 5).unwrap();
        assert_eq!(ctx.before_cursor, "前面的字|");
        assert!(!ctx.before_cursor.contains("后面"));
    }

    #[test]
    fn long_text_is_cut_to_the_last_chars_and_cursor_past_the_end_is_safe() {
        let text = "字".repeat(MAX_BEFORE_CHARS + 10) + "末";
        let ctx = build("a", pb::InputFieldKind::Normal, Some(&text), 10_000).unwrap();
        assert_eq!(ctx.before_cursor.chars().count(), MAX_BEFORE_CHARS);
        assert!(ctx.before_cursor.ends_with('末'));
    }

    #[test]
    fn summary_has_counts_only() {
        let ctx = build("konsole", pb::InputFieldKind::Terminal, Some("机密内容"), 4).unwrap();
        let line = summary(&ctx);
        assert!(line.contains("before_chars=4") && line.contains("app=true"));
        assert!(!line.contains("机密") && !line.contains("konsole"));
    }
}
