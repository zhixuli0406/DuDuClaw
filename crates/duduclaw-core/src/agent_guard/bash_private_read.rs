//! Quote-aware screening for private redaction paths in Bash.
use std::path::{Component, Path, PathBuf};

use super::{GuardDecision, lexical_normalize, strip_prefix_ci};

const MAX_NESTED_DEPTH: usize = 2;
const GLOB_OR_BRACE: [char; 6] = ['*', '?', '[', ']', '{', '}'];
const SHELL_EVAL: [char; 2] = ['$', '`'];

#[derive(Default, PartialEq, Eq)]
enum QuoteState {
    #[default]
    Unquoted,
    Single,
    Double,
    AnsiC,
}

#[derive(Default)]
struct WordText {
    text: String,
    // Keep the pre-unescape spelling for Windows-style path checks.
    spelling: String,
    has_unquoted_glob_or_brace: bool,
    has_active_shell_eval: bool,
}

impl WordText {
    fn push(&mut self, c: char, escaped: bool, quote: &QuoteState) {
        self.text.push(c);
        if escaped {
            self.spelling.push('\\');
        } else {
            self.has_unquoted_glob_or_brace |=
                *quote == QuoteState::Unquoted && GLOB_OR_BRACE.contains(&c);
            self.has_active_shell_eval |=
                matches!(quote, QuoteState::Unquoted | QuoteState::Double)
                    && SHELL_EVAL.contains(&c);
        }
        self.spelling.push(c);
    }

    fn active_expansion(&self) -> bool {
        self.has_unquoted_glob_or_brace || self.has_active_shell_eval
    }
}

#[derive(Default)]
struct LexedWord {
    whole: WordText,
    unquoted_eq_rhs: Option<WordText>,
}

impl LexedWord {
    fn push(&mut self, c: char, escaped: bool, quote: &QuoteState) {
        self.whole.push(c, escaped, quote);
        if let Some(rhs) = &mut self.unquoted_eq_rhs {
            rhs.push(c, escaped, quote);
        } else if c == '=' && !escaped && *quote == QuoteState::Unquoted {
            self.unquoted_eq_rhs = Some(WordText::default());
        }
    }
}

#[derive(Default)]
struct Segment {
    argv: Vec<LexedWord>,
    redirects: Vec<LexedWord>,
}

fn finish_word(segment: &mut Segment, word: &mut Option<LexedWord>, redirect: &mut bool) {
    if let Some(word) = word.take() {
        if std::mem::take(redirect) {
            segment.redirects.push(word);
        } else {
            segment.argv.push(word);
        }
    }
}

fn lex(command: &str) -> Result<Vec<Segment>, ()> {
    let mut chars = command.chars().peekable();
    let mut segments = Vec::new();
    let mut segment = Segment::default();
    let mut word = None;
    let mut redirect = false;
    let mut quote = QuoteState::Unquoted;
    while let Some(c) = chars.next() {
        match (&quote, c) {
            (QuoteState::Unquoted, c) if matches!(c, ';' | '&' | '|' | '(' | ')' | '\n') => {
                finish_word(&mut segment, &mut word, &mut redirect);
                segments.push(std::mem::take(&mut segment));
                redirect = false;
            }
            (QuoteState::Unquoted, '<' | '>') => {
                if word.as_ref().is_some_and(|word: &LexedWord| {
                    let text = &word.whole.text;
                    !text.is_empty() && text.chars().all(|c| c.is_ascii_digit())
                }) && !redirect
                {
                    word = None;
                }
                finish_word(&mut segment, &mut word, &mut redirect);
                // A repeated redirect operator or descriptor duplication still
                // takes one target in this segment.
                if chars.peek().is_some_and(|next| *next == c || *next == '&') {
                    chars.next();
                }
                redirect = true;
            }
            (QuoteState::Unquoted, c) if c.is_whitespace() => {
                finish_word(&mut segment, &mut word, &mut redirect);
            }
            (QuoteState::Unquoted, '$') if chars.peek() == Some(&'\'') => {
                chars.next();
                let word = word.get_or_insert_with(LexedWord::default);
                word.whole.has_active_shell_eval = true;
                if let Some(rhs) = &mut word.unquoted_eq_rhs {
                    rhs.has_active_shell_eval = true;
                }
                quote = QuoteState::AnsiC;
            }
            (QuoteState::Unquoted, '\'') => {
                word.get_or_insert_with(LexedWord::default);
                quote = QuoteState::Single;
            }
            (QuoteState::Unquoted, '"') => {
                word.get_or_insert_with(LexedWord::default);
                quote = QuoteState::Double;
            }
            (QuoteState::Single | QuoteState::AnsiC, '\'') | (QuoteState::Double, '"') => {
                quote = QuoteState::Unquoted;
            }
            (_, '\\') if quote != QuoteState::Single => {
                let escaped = quote != QuoteState::Double
                    || chars
                        .peek()
                        .is_some_and(|c| matches!(c, '$' | '`' | '"' | '\\' | '\n'));
                if escaped {
                    let next = chars.next().ok_or(())?;
                    if next != '\n' || quote == QuoteState::AnsiC {
                        let word = word.get_or_insert_with(LexedWord::default);
                        // ANSI-C escapes are opaque here; the word is already marked active.
                        if quote == QuoteState::AnsiC {
                            word.push(c, false, &quote);
                        }
                        word.push(next, quote != QuoteState::AnsiC, &quote);
                    }
                } else {
                    word.get_or_insert_with(LexedWord::default)
                        .push(c, false, &quote);
                }
            }
            _ => word
                .get_or_insert_with(LexedWord::default)
                .push(c, false, &quote),
        }
    }
    if quote != QuoteState::Unquoted {
        return Err(());
    }
    finish_word(&mut segment, &mut word, &mut redirect);
    segments.push(segment);
    Ok(segments)
}

pub(super) fn check(
    command: &str,
    home: &Path,
    cwd: Option<&Path>,
    unresolved: fn(&Path) -> GuardDecision,
) -> GuardDecision {
    if command.contains('\0') || !home.is_absolute() || cwd.is_some_and(|p| !p.is_absolute()) {
        return unresolved(home);
    }
    let real_home = match crate::resolve_real_path(home) {
        Ok(path) => path,
        Err(_) => return unresolved(home),
    };
    if let Some(cwd) = cwd
        && crate::resolve_real_path(cwd).is_err()
    {
        return unresolved(cwd);
    }
    let paths = ReadPaths {
        home,
        real_home: &real_home,
        cwd,
        private_root: home.join("redaction"),
        real_private_root: real_home.join("redaction"),
        unresolved,
    };
    match paths.inspect(command, 0) {
        Ok(()) => GuardDecision::NotAgentFile,
        Err(decision) => decision,
    }
}

struct ReadPaths<'a> {
    home: &'a Path,
    real_home: &'a Path,
    cwd: Option<&'a Path>,
    private_root: PathBuf,
    real_private_root: PathBuf,
    unresolved: fn(&Path) -> GuardDecision,
}

impl ReadPaths<'_> {
    fn inspect(&self, command: &str, depth: usize) -> Result<(), GuardDecision> {
        if depth > MAX_NESTED_DEPTH {
            return Err((self.unresolved)(self.home));
        }
        for segment in lex(command).map_err(|()| (self.unresolved)(self.home))? {
            for word in segment.argv.iter().chain(&segment.redirects) {
                self.inspect_word(&word.whole)?;
                if let Some(rhs) = &word.unquoted_eq_rhs {
                    self.inspect_word(rhs)?;
                }
            }
            let argv: Vec<_> = segment
                .argv
                .into_iter()
                .map(|word| word.whole.text)
                .collect();
            if let Some(payload) = crate::org_field_guard::private_read_shell_payload(&argv) {
                self.inspect(&payload, depth + 1)?;
            }
        }
        Ok(())
    }

    fn inspect_word(&self, word: &WordText) -> Result<(), GuardDecision> {
        let active = word.active_expansion();
        self.inspect_text(&word.text, active)?;
        if word.spelling != word.text {
            self.inspect_text(&word.spelling, active)?;
        }
        Ok(())
    }

    fn inspect_text(&self, text: &str, active: bool) -> Result<(), GuardDecision> {
        self.inspect_path(text, active)?;
        // Keep quoted spaces for the complete path above. Also inspect path
        // fragments in embedded scripts, without splitting quoted equals signs.
        for fragment in text.split(|c: char| {
            c.is_whitespace() || matches!(c, '\'' | '"' | ';' | '&' | '|' | '<' | '>' | '(' | ')')
        }) {
            if fragment != text
                && (fragment.contains(['/', '\\', '~'])
                    || fragment.contains("$HOME")
                    || fragment.contains("$DUDUCLAW_HOME")
                    || fragment.eq_ignore_ascii_case("redaction"))
            {
                self.inspect_path(fragment, active)?;
            }
        }
        Ok(())
    }

    fn in_home(&self, path: &Path) -> bool {
        [self.home, self.real_home]
            .iter()
            .any(|root| strip_prefix_ci(path, root).is_some())
    }

    fn private(&self, path: &Path) -> bool {
        [&self.private_root, &self.real_private_root]
            .iter()
            .any(|root| strip_prefix_ci(path, root).is_some())
    }

    fn inspect_path(&self, text: &str, active: bool) -> Result<(), GuardDecision> {
        let text = text.trim_start_matches('`');
        if text.is_empty() {
            return Ok(());
        }
        let norm_text = text.replace('\\', "/");
        let literal = Path::new(&norm_text);
        let alias = [
            "~/.duduclaw",
            "$HOME/.duduclaw",
            "${HOME}/.duduclaw",
            "$DUDUCLAW_HOME",
            "${DUDUCLAW_HOME}",
        ]
        .into_iter()
        .find_map(|prefix| {
            norm_text
                .strip_prefix(prefix)
                .filter(|tail| tail.is_empty() || tail.starts_with('/'))
        });
        let path = if let Some(tail) = alias {
            self.home.join(tail.trim_start_matches('/'))
        } else if literal.is_absolute() {
            literal.to_path_buf()
        } else {
            self.cwd
                .map_or_else(|| literal.to_path_buf(), |cwd| cwd.join(literal))
        };
        let lexical = lexical_normalize(&path);
        let in_home = self.in_home(&path) || self.in_home(&lexical);
        let explicit_home = alias.is_some()
            || (literal.is_absolute() && in_home)
            || (literal.components().any(|c| c == Component::ParentDir) && self.in_home(&lexical));
        let has_expansion_char =
            norm_text.contains(GLOB_OR_BRACE) || norm_text.contains(SHELL_EVAL);
        let denied = || GuardDecision::BlockedCredentialRead {
            attempted_path: path.clone(),
        };
        if self.private(&path)
            || self.private(&lexical)
            || (!path.is_absolute()
                && literal.components().any(|c| c.as_os_str().eq_ignore_ascii_case("redaction")))
            || (in_home
                && literal.components().next().is_some_and(|c| {
                    matches!(c, Component::Normal(name) if name.eq_ignore_ascii_case("redaction"))
                }))
            || (active && (explicit_home || in_home))
            || (has_expansion_char && explicit_home)
        {
            return Err(denied());
        }

        // Windows cannot create a filename containing these characters. A
        // single literal component such as a JSON argument cannot be a link;
        // valid filenames still go through normal symlink resolution.
        if cfg!(windows)
            && !active
            && literal.is_relative()
            && !norm_text.contains('/')
            && norm_text.contains(['"', '*', '?', '<', '>', '|'])
        {
            return Ok(());
        }
        // A URL passed as data cannot name a Windows filesystem path.
        if cfg!(windows)
            && ["http://", "https://"]
                .iter()
                .any(|scheme| norm_text.starts_with(scheme))
        {
            return Ok(());
        }
        if path.is_absolute() {
            let real = resolve_candidate(&path).map_err(|_| (self.unresolved)(&path))?;
            if self.private(&real) || (active && self.in_home(&real)) {
                return Err(denied());
            }
        }
        Ok(())
    }
}

fn resolve_candidate(path: &Path) -> std::io::Result<PathBuf> {
    // Wildcard and quoted program text can name impossible Windows filename
    // components. For such candidates, still follow links in the real prefix.
    #[cfg(windows)]
    {
        let mut components = path.components();
        let mut prefix = PathBuf::new();
        while let Some(component) = components.next() {
            if let Component::Normal(name) = component
                && name
                    .to_string_lossy()
                    .contains(['"', '*', '?', '<', '>', '|'])
            {
                let mut resolved = crate::resolve_real_path(&prefix)?;
                resolved.push(name);
                resolved.extend(components);
                return Ok(lexical_normalize(&resolved));
            }
            prefix.push(component);
        }
    }
    crate::resolve_real_path(path)
}
