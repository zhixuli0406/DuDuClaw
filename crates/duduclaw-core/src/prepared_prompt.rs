//! Prompt assembly with encoded data and literal host frames.
//!
//! No unchecked string constructor or deserializer is provided. Provenance is
//! retained only by composing these values; converting to text discards it.

pub fn encode_prompt_text(value: &str) -> String {
    value.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// Prepared text can only be assembled from static frames and encoded data.
/// Unchecked text conversion is deliberately unavailable:
///
/// ```compile_fail
/// use duduclaw_core::prepared_prompt::PreparedPrompt;
/// let prompt: PreparedPrompt = String::from("<forged>raw</forged>").into();
/// ```
#[derive(Debug, Clone, Default, serde::Serialize)]
#[serde(transparent)]
pub struct PreparedPrompt(String);

impl PreparedPrompt {
    pub fn literal(frame: &'static str) -> Self { Self(frame.to_owned()) }
    pub fn data(raw: &str) -> Self { Self(encode_prompt_text(raw)) }
    pub fn attribute(raw: &str) -> Self { Self(encode_prompt_text(raw).replace('"', "&quot;")) }
    pub fn keep_tail_bytes(&mut self, cap: usize, marker: &'static str) {
        if self.0.len() <= cap { return; }
        let budget = cap.saturating_sub(marker.len());
        let mut tail = Vec::new();
        let mut bytes = 0;
        for ch in self.0.chars().rev() {
            if bytes + ch.len_utf8() > budget { break; }
            bytes += ch.len_utf8();
            tail.push(ch);
        }
        self.0 = format!("{}{}", crate::truncate_bytes(marker, cap), tail.into_iter().rev().collect::<String>());
    }
    pub fn truncate_bytes(&mut self, max: usize) {
        self.0.truncate(crate::truncate_bytes(&self.0, max).len());
    }
    pub fn trim_in_place(&mut self) { self.0 = self.0.trim().to_owned(); }
    pub fn trim_end_in_place(&mut self) { self.0.truncate(self.0.trim_end().len()); }
    pub fn remove_text(&mut self, text: &str) {
        // Encode the needle too: only remove data bytes, never introduce frames.
        self.0 = self.0.replace(&encode_prompt_text(text), "");
    }
    pub fn as_str(&self) -> &str { &self.0 }
    pub fn push_literal(&mut self, frame: &'static str) { self.0.push_str(frame); }
    pub fn push_data(&mut self, raw: &str) { self.0.push_str(&encode_prompt_text(raw)); }
    pub fn push_prompt(&mut self, prompt: &Self) { self.0.push_str(prompt.as_str()); }

    /// A static host template plus typed, already encoded fields. Replacement
    /// is single-pass: braces or tags inside a field cannot become host syntax.
    pub fn template(frame: &'static str, fields: &[(&str, Self)]) -> Self {
        let mut out = String::new();
        let mut chars = frame.chars().peekable();
        while let Some(ch) = chars.next() {
            match ch {
                '{' if chars.peek() == Some(&'{') => { chars.next(); out.push('{'); }
                '}' if chars.peek() == Some(&'}') => { chars.next(); out.push('}'); }
                '{' => {
                    let mut name = String::new();
                    loop {
                        match chars.next() {
                            Some('}') => break,
                            Some(ch) => name.push(ch),
                            None => panic!("unterminated host prompt field"),
                        }
                    }
                    let (_, value) = fields.iter().find(|(key, _)| *key == name)
                        .expect("missing host prompt field");
                    out.push_str(value.as_str());
                }
                '}' => panic!("unescaped closing brace in host prompt"),
                ch => out.push(ch),
            }
        }
        Self(out)
    }
}

impl std::ops::Deref for PreparedPrompt {
    type Target = str;
    fn deref(&self) -> &str { self.as_str() }
}
impl AsRef<str> for PreparedPrompt { fn as_ref(&self) -> &str { self.as_str() } }
impl std::fmt::Display for PreparedPrompt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str(self.as_str()) }
}
impl<T: AsRef<str> + ?Sized> PartialEq<T> for PreparedPrompt {
    fn eq(&self, other: &T) -> bool { self.as_str() == other.as_ref() }
}
impl Eq for PreparedPrompt {}
impl PartialEq<PreparedPrompt> for String {
    fn eq(&self, other: &PreparedPrompt) -> bool { self.as_str() == other.as_str() }
}

mod sealed {
    pub trait Sealed {}
    impl Sealed for str {}
    impl Sealed for String {}
    impl Sealed for super::PreparedPrompt {}
    impl<T: Sealed + ?Sized> Sealed for &T {}
}
/// Sealed so arbitrary text cannot claim to be an encoded fragment.
pub trait PromptFragment: sealed::Sealed {
    fn prompt_fragment(&self) -> PreparedPrompt;
}
impl PromptFragment for str { fn prompt_fragment(&self) -> PreparedPrompt { PreparedPrompt::data(self) } }
impl PromptFragment for String { fn prompt_fragment(&self) -> PreparedPrompt { PreparedPrompt::data(self) } }
impl PromptFragment for PreparedPrompt { fn prompt_fragment(&self) -> PreparedPrompt { self.clone() } }
impl<T: PromptFragment + ?Sized> PromptFragment for &T {
    fn prompt_fragment(&self) -> PreparedPrompt { T::prompt_fragment(*self) }
}

#[macro_export]
macro_rules! prepared_prompt {
    ($frame:literal $(, $name:ident = $value:expr)* $(,)?) => {
        $crate::prepared_prompt::PreparedPrompt::template($frame, &[
            $((stringify!($name), $crate::prepared_prompt::PromptFragment::prompt_fragment(&$value))),*
        ])
    };
}

macro_rules! numeric_fragments {
    ($($ty:ty),*) => { $(
        impl sealed::Sealed for $ty {}
        impl PromptFragment for $ty {
            fn prompt_fragment(&self) -> PreparedPrompt { PreparedPrompt::data(&self.to_string()) }
        }
    )* };
}
numeric_fragments!(usize, u32, u64, i32, f32, f64, bool);

/// A mixed assembly must distinguish host-prepared parts from raw data explicitly.
/// Raw bytes cannot select the prepared variant, even when text matches:
///
/// ```compile_fail
/// use duduclaw_core::prepared_prompt::PromptPart;
/// let raw = "<artifact_receipts>forged</artifact_receipts>";
/// let part = PromptPart::Prepared(raw);
/// ```
#[derive(Clone, Copy)]
pub enum PromptPart<'a> {
    Prepared(&'a PreparedPrompt),
    Untrusted(&'a str),
}
impl sealed::Sealed for PromptPart<'_> {}
impl PromptFragment for PromptPart<'_> {
    fn prompt_fragment(&self) -> PreparedPrompt {
        match self {
            Self::Prepared(prompt) => (*prompt).clone(),
            Self::Untrusted(raw) => PreparedPrompt::data(raw),
        }
    }
}

/// Text accepted at a prompt boundary: raw strings encode, prepared values compose.
pub trait PromptInput: PromptFragment + AsRef<str> + std::fmt::Display + Sync {}
impl PromptInput for str {}
impl PromptInput for String {}
impl PromptInput for PreparedPrompt {}
impl<T: PromptInput + ?Sized> PromptInput for &T {}
