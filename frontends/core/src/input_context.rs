//! 输入上下文的采集(决策 0022):程序标识、输入框类型、光标前的文字,随一次组合的第一个按键发给 Gateway。
//!
//! 默认关闭,环境变量 `PINSHUO_CONTEXT=1`(或 `true`、`on`)才采集。采集的内容只发给本机的 Gateway(它只用来重排候选,
//! 不转发给后端);日志只记数量,不记程序标识和文字。密码类输入框不采集内容:程序标识和周围文字都不带,
//! 只带输入框类型(`SENSITIVE`),Gateway 据此不学习这一段组合(决策 0037)。类型不是内容,所以不论是否开了采集,
//! 敏感输入框都会发它(适配层用 [`kind_only`])。

use pinshuo_proto::client as pb;

/// 光标前的文字最多带多少字。Gateway 还会再截一次。
pub const MAX_BEFORE_CHARS: usize = 256;

/// 是否采集。
pub fn enabled() -> bool {
    parse_switch(std::env::var("PINSHUO_CONTEXT").ok().as_deref())
}

fn parse_switch(value: Option<&str>) -> bool {
    matches!(
        value.map(|v| v.trim().to_ascii_lowercase()).as_deref(),
        Some("1" | "true" | "on" | "yes")
    )
}

/// 由适配层给出的原始信息建立上下文。
///
/// - `app_id`:程序标识,空串表示拿不到。
/// - `kind`:输入框类型。`Sensitive` 只返回类型([`kind_only`]),不带程序标识和文字。
/// - `surrounding`:输入框里的全部文字,`cursor_chars` 是光标前有多少个字符;不知道文字时 `surrounding` 为 `None`。
///
/// 什么信息都没有时返回 `None`。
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

/// 只带输入框类型的上下文:敏感输入框用它告诉 Gateway"这一段组合不要学"(决策 0037)。其他类型返回 `None`:
/// 没有采集时,普通输入框什么也不发。
pub fn kind_only(kind: pb::InputFieldKind) -> Option<pb::InputContext> {
    (kind == pb::InputFieldKind::Sensitive).then(|| pb::InputContext {
        app_id: String::new(),
        field_kind: kind as i32,
        before_cursor: String::new(),
    })
}

/// 光标前最近的 [`MAX_BEFORE_CHARS`] 个字符。光标超出文字长度时取到文字末尾。
fn before_cursor(text: &str, cursor_chars: usize) -> String {
    let upto: Vec<char> = text.chars().take(cursor_chars).collect();
    let skip = upto.len().saturating_sub(MAX_BEFORE_CHARS);
    upto[skip..].iter().collect()
}

/// 日志用的一行:只有"有没有"和字数,不含内容。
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
        let ctx = build("firefox", pb::InputFieldKind::Sensitive, Some("hunter2"), 7).expect("只带类型");
        assert_eq!(ctx.field_kind, pb::InputFieldKind::Sensitive as i32);
        assert!(ctx.app_id.is_empty(), "不带程序标识");
        assert!(ctx.before_cursor.is_empty(), "不带周围文字");
        // 没有程序标识也没有文字时同样只有类型。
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
