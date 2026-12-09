//! Fixed question-card copy; model-authored question/options remain data.
use std::path::Path;
use super::store::Ask;

#[derive(Clone, Copy, Debug)]
pub(crate) enum Language { ZhTw, En, Ja }
impl Language {
    pub(crate) async fn load(home: &Path) -> Self {
        match crate::prompt_identity::read_default_language(home).await.as_deref() {
            Some("en") => Self::En, Some("ja") => Self::Ja, _ => Self::ZhTw,
        }
    }
    pub(crate) fn free(self) -> &'static str {
        match self { Self::ZhTw => "自由回答", Self::En => "Other answer", Self::Ja => "自由回答" }
    }
    pub(crate) fn default(self) -> &'static str {
        match self { Self::ZhTw => "（預設）", Self::En => " (default)", Self::Ja => "（既定）" }
    }
    pub(crate) fn hint(self) -> &'static str {
        match self {
            Self::ZhTw => "可點選選項、回覆這則問題卡的選項編號，或直接輸入回答（最多 2000 字）。回答不會核准任何待審批動作。",
            Self::En => "Choose an option, reply with its number, or type an answer (up to 2000 characters). Answers do not approve any pending actions.",
            Self::Ja => "選択肢を押すか、番号または回答を入力してください（2000文字まで）。回答によって承認待ちの操作が許可されることはありません。",
        }
    }
    pub(crate) fn awaiting(self) -> &'static str {
        match self { Self::ZhTw => "請回覆上方的問題卡。", Self::En => "Please answer the question card above.", Self::Ja => "上の質問カードに回答してください。" }
    }
    pub(crate) fn received(self) -> &'static str {
        match self { Self::ZhTw => "已收到回答，等待下一輪執行", Self::En => "Answer received. The work will continue.", Self::Ja => "回答を受け取りました。作業を再開します。" }
    }
    pub(crate) fn question(self, question: &str, options: &[String], default: Option<usize>) -> String {
        let options = options.iter().enumerate().map(|(i, value)| format!("{}. {}{}", i + 1,
            value, if default == Some(i) { self.default() } else { "" })).collect::<Vec<_>>().join("\n");
        let heading = match self { Self::ZhTw => "等你回答", Self::En => "Waiting for your answer", Self::Ja => "回答をお待ちしています" };
        format!("❓ {heading}\n{question}\n\n{options}\n\n{}", self.hint())
    }
    pub(crate) fn card(self, ask: &Ask) -> String { self.question(&ask.question, &ask.options, Some(ask.default_index)) }
    pub(crate) fn timeout(self, ask: &Ask) -> String {
        if ask.state == super::state::State::TimeoutDefault {
            let option = &ask.options[ask.default_index];
            match self {
                Self::ZhTw => format!("已逾時未回覆，採用預設選項：{option}"),
                Self::En => format!("No answer was received before the deadline. Adopted default option: {option}"),
                Self::Ja => format!("回答期限を過ぎたため、既定の選択肢を採用しました：{option}"),
            }
        } else {
            match self {
                Self::ZhTw => "問題已逾時，AI 已停下這件工作。",
                Self::En => "The question timed out. The AI has paused this work.",
                Self::Ja => "回答期限を過ぎました。AIはこの作業を停止しました。",
            }.into()
        }
    }
}
