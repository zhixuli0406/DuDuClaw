//! Human-readable decision attribution; internal markers never become labels.
use crate::trigger_route::texts::Lang;

pub(crate) fn decider_display(
    marker: &str,
    name_of: impl Fn(&str) -> Option<String>,
    lang: Lang,
) -> Option<String> {
    let (user, source) = if let Some(user) = marker.strip_prefix("dashboard:") {
        if user.is_empty() || user.contains(':') { return None; }
        let source = match lang {
            Lang::ZhTw => "儀表板",
            Lang::En => "dashboard",
            Lang::Ja => "ダッシュボード",
        };
        (user.to_owned(), source.to_owned())
    } else if marker.starts_with("owner:") {
        use crate::approval::owner_confirm::ledger::{DecidedBy, Surface};
        let by = marker.parse::<DecidedBy>().ok()?;
        let surface = match (lang, by.surface()) {
            (Lang::ZhTw, Surface::Web) => "網頁",
            (Lang::En, Surface::Web) => "web",
            (Lang::Ja, Surface::Web) => "Web",
            (_, Surface::Telegram) => "Telegram",
            (_, Surface::Googlechat) => "Google Chat",
        };
        let source = match lang {
            Lang::ZhTw => format!("本人，{surface}"),
            Lang::En => format!("self, {surface}"),
            Lang::Ja => format!("本人、{surface}"),
        };
        (by.user_id().to_owned(), source)
    } else {
        let by = marker.parse::<crate::approval::chat_admin::ledger::DecidedBy>().ok()?;
        let channel = match by.channel().as_str() {
            "telegram" => "Telegram",
            "googlechat" => "Google Chat",
            "line" => "LINE",
            "slack" => "Slack",
            "discord" => "Discord",
            _ => return None,
        };
        // The strict DecidedBy parser above validates the final step token.
        let method = match (lang, marker.rsplit(':').next()?) {
            (Lang::ZhTw, "tap") => "直接核准",
            (Lang::ZhTw, "web") => "網頁確認",
            (Lang::ZhTw, "totp") => "驗證碼確認",
            (Lang::En, "tap") => "one tap",
            (Lang::En, "web") => "web confirmation",
            (Lang::En, "totp") => "code confirmation",
            (Lang::Ja, "tap") => "ワンタップ",
            (Lang::Ja, "web") => "Web 確認",
            (Lang::Ja, "totp") => "コード確認",
            _ => return None,
        };
        let separator = match lang {
            Lang::ZhTw => "，",
            Lang::En => ", ",
            Lang::Ja => "、",
        };
        (by.user_id().to_owned(), format!("{channel}{separator}{method}"))
    };
    let name = duduclaw_core::plain_line(&name_of(&user)?, 80);
    if name.trim().is_empty() { return None; }
    Some(match lang {
        Lang::En => format!("{name} ({source})"),
        Lang::ZhTw | Lang::Ja => format!("{name}（{source}）"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owner_markers_show_name_self_and_surface() {
        let user = uuid::Uuid::new_v4().to_string();
        for (surface, label) in [("web", "網頁"), ("telegram", "Telegram"), ("googlechat", "Google Chat")] {
            let marker = format!("owner:{user}:{surface}");
            assert_eq!(decider_display(&marker, |id| (id == user).then(|| "小明".into()), Lang::ZhTw),
                Some(format!("小明（本人，{label}）")));
            assert_eq!(decider_display(&marker, |_| None, Lang::ZhTw), None);
        }
        for marker in [format!("owner:{user}:web:extra"), format!("owner:{user}:slack"),
            "owner:invalid:web".into(), "owner::web".into()] {
            assert_eq!(decider_display(&marker, |_| Some("小明".into()), Lang::ZhTw), None);
        }
    }
}
