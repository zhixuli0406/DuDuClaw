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
    last_expansion: Option<usize>,
    has_ansi_c: bool,
}

impl WordText {
    fn mark_expansion(&mut self) {
        self.last_expansion = Some(self.text.len());
    }

    fn push(&mut self, c: char, escaped: bool, quote: &QuoteState, in_backticks: bool) {
        if in_backticks
            || (!escaped
                && ((*quote == QuoteState::Unquoted && GLOB_OR_BRACE.contains(&c))
                    || (matches!(quote, QuoteState::Unquoted | QuoteState::Double)
                        && SHELL_EVAL.contains(&c))))
        {
            self.mark_expansion();
        }
        self.text.push(c);
        if escaped {
            self.spelling.push('\\');
        }
        self.spelling.push(c);
    }
}

#[derive(Default)]
struct LexedWord {
    whole: WordText,
    // Byte offsets immediately after each unquoted equals sign.
    unquoted_eq_rhs: Vec<(usize, usize)>,
}

impl LexedWord {
    fn push(&mut self, c: char, escaped: bool, quote: &QuoteState, in_backticks: bool) {
        self.whole.push(c, escaped, quote, in_backticks);
        if c == '=' && !escaped && *quote == QuoteState::Unquoted {
            self.unquoted_eq_rhs
                .push((self.whole.text.len(), self.whole.spelling.len()));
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
    let mut backtick_quote = None;
    while let Some(c) = chars.next() {
        let in_backticks = backtick_quote.is_some();
        match (&quote, c) {
            (_, '`')
                if in_backticks || matches!(quote, QuoteState::Unquoted | QuoteState::Double) =>
            {
                let word = word.get_or_insert_with(LexedWord::default);
                word.push(c, false, &quote, in_backticks);
                if let Some(outer_quote) = backtick_quote.take() {
                    quote = outer_quote;
                } else {
                    backtick_quote = Some(std::mem::take(&mut quote));
                }
            }
            (QuoteState::Unquoted, '&') if chars.peek() == Some(&'>') => {
                finish_word(&mut segment, &mut word, &mut redirect);
                chars.next();
                if chars.peek() == Some(&'>') {
                    chars.next();
                }
                redirect = true;
            }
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
                match (c, chars.peek()) {
                    ('<', Some('<')) => {
                        chars.next();
                        if matches!(chars.peek(), Some('-' | '<')) {
                            chars.next();
                        }
                    }
                    ('<', Some('&')) | ('>', Some('>' | '&' | '|')) => {
                        chars.next();
                    }
                    _ => {}
                }
                redirect = true;
            }
            (QuoteState::Unquoted, c) if c.is_whitespace() => {
                finish_word(&mut segment, &mut word, &mut redirect);
            }
            (QuoteState::Unquoted, '$') if chars.peek() == Some(&'\'') => {
                chars.next();
                let word = word.get_or_insert_with(LexedWord::default);
                word.whole.mark_expansion();
                word.whole.has_ansi_c = true;
                quote = QuoteState::AnsiC;
            }
            (QuoteState::Unquoted, '\'' | '"') => {
                let word = word.get_or_insert_with(LexedWord::default);
                if in_backticks {
                    word.whole.mark_expansion();
                }
                quote = if c == '\'' {
                    QuoteState::Single
                } else {
                    QuoteState::Double
                };
            }
            (QuoteState::Single | QuoteState::AnsiC, '\'') | (QuoteState::Double, '"') => {
                quote = QuoteState::Unquoted;
            }
            (_, '\\')
                if quote != QuoteState::Single || (in_backticks && chars.peek() == Some(&'`')) =>
            {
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
                            word.push(c, false, &quote, in_backticks);
                        }
                        word.push(next, quote != QuoteState::AnsiC, &quote, in_backticks);
                    }
                } else {
                    word.get_or_insert_with(LexedWord::default).push(
                        c,
                        false,
                        &quote,
                        in_backticks,
                    );
                }
            }
            _ => word
                .get_or_insert_with(LexedWord::default)
                .push(c, false, &quote, in_backticks),
        }
    }
    if quote != QuoteState::Unquoted || backtick_quote.is_some() {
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
    let real_cwd = match cwd.map(crate::resolve_real_path).transpose() {
        Ok(path) => path,
        Err(_) => return unresolved(cwd.unwrap_or(home)),
    };
    let paths = ReadPaths {
        home,
        real_home: &real_home,
        cwd,
        real_cwd: real_cwd.as_deref(),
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
    real_cwd: Option<&'a Path>,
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
                self.inspect_word(&word.whole, 0, 0)?;
                for &(text_start, spelling_start) in &word.unquoted_eq_rhs {
                    self.inspect_word(&word.whole, text_start, spelling_start)?;
                }
            }
            let argv: Vec<_> = segment
                .argv
                .into_iter()
                .map(|word| word.whole.text)
                .collect();
            for payload in crate::org_field_guard::private_read_shell_payloads(&argv)
                .map_err(|()| (self.unresolved)(self.home))?
            {
                self.inspect(&payload, depth + 1)?;
            }
        }
        Ok(())
    }

    fn inspect_word(
        &self,
        word: &WordText,
        text_start: usize,
        spelling_start: usize,
    ) -> Result<(), GuardDecision> {
        let active = word
            .last_expansion
            .is_some_and(|offset| offset >= text_start);
        let text = &word.text[text_start..];
        let spelling = &word.spelling[spelling_start..];
        // ANSI-C checks need the spelling before shell escapes were removed.
        let (first, second) = if word.has_ansi_c {
            (spelling, text)
        } else {
            (text, spelling)
        };
        self.inspect_text(first, active, word.has_ansi_c)?;
        if first != second {
            self.inspect_text(second, active, word.has_ansi_c)?;
        }
        Ok(())
    }

    fn inspect_text(
        &self,
        text: &str,
        active: bool,
        has_ansi_c: bool,
    ) -> Result<(), GuardDecision> {
        self.inspect_path(text, active, has_ansi_c)?;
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
                self.inspect_path(fragment, active, has_ansi_c)?;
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

    fn inspect_path(
        &self,
        text: &str,
        active: bool,
        has_ansi_c: bool,
    ) -> Result<(), GuardDecision> {
        let starts_backtick = text.starts_with('`');
        let text = text.trim_start_matches('`');
        let genuine_root = text.starts_with('/') || windows_absolute_spelling(text);
        // Keep a literal leading backslash from turning a relative word into
        // a rooted path. Continue recognizing Windows-style separators.
        let norm_text = if let Some(tail) = text.strip_prefix('\\')
            && (cfg!(unix) || !genuine_root)
        {
            format!("\\{}", tail.replace('\\', "/"))
        } else {
            text.replace('\\', "/")
        };
        let literal = Path::new(if cfg!(windows) && active && !genuine_root {
            norm_text.trim_start_matches(['/', '\\'])
        } else {
            &norm_text
        });
        let cwd_in_home = self.cwd.is_some_and(|cwd| self.in_home(cwd))
            || self.real_cwd.is_some_and(|real| self.in_home(real));
        if (has_ansi_c && (cwd_in_home || text.contains('\\')))
            || (active && cwd_in_home && (starts_backtick || !genuine_root))
        {
            return Err(GuardDecision::BlockedCredentialRead {
                attempted_path: self
                    .cwd
                    .map_or_else(|| literal.to_path_buf(), |cwd| cwd.join(literal)),
            });
        }
        if text.is_empty() {
            return Ok(());
        }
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
                .trim_start_matches('/')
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
                && literal.components().find(|c| *c != Component::CurDir).is_some_and(|c| {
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
        if cfg!(windows) && !active && windows_colon_data(text) {
            return Ok(());
        }
        if path.is_absolute() {
            let real = resolve_candidate(&path).map_err(|_| (self.unresolved)(&path))?;
            let path_shaped =
                text.contains(['/', '\\']) || literal.is_absolute() || text.contains("..");
            if self.private(&real)
                || (self.in_home(&real)
                    && (active || (!in_home && has_expansion_char && path_shaped)))
            {
                return Err(denied());
            }
        }
        Ok(())
    }
}

fn windows_absolute_spelling(text: &str) -> bool {
    if matches!(text.as_bytes(), [drive, b':', b'/' | b'\\', ..] if drive.is_ascii_alphabetic()) {
        return true;
    }
    text.strip_prefix("\\\\").is_some_and(|tail| {
        let mut parts = tail.split(['/', '\\']);
        (0..2).all(|_| parts.next().is_some_and(|part| !part.is_empty()))
    })
}

fn windows_colon_data(text: &str) -> bool {
    // A one-letter scheme can be a drive prefix (for example C://path).
    if let Some((scheme, _)) = text.split_once("://")
        && scheme.len() > 1
        && !scheme.eq_ignore_ascii_case("file")
        && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    {
        return true;
    }
    text.contains(':') && chrono::DateTime::parse_from_rfc3339(text).is_ok()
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

#[cfg(test)]
mod tests {
    use super::super::check_bash_private_read_in;
    use super::*;

    fn assert_blocked(command: &str, home: &Path, cwd: Option<&Path>) {
        let decision = check_bash_private_read_in(command, home, cwd);
        assert!(
            matches!(decision, GuardDecision::BlockedCredentialRead { .. }),
            "{command:?}: {decision:?}"
        );
    }

    #[test]
    fn redirect_targets_preserve_the_command_arguments() {
        for (operator, target) in [
            ("2>|", "/dev/null"),
            ("&>", "/dev/null"),
            ("&>>", "/dev/null"),
            ("<<-", "EOF"),
            ("<<<", "data"),
        ] {
            for separator in ["", " "] {
                let command = format!("echo {operator}{separator}{target} ok");
                let segments = lex(&command).unwrap();
                assert_eq!(segments.len(), 1, "{command}");
                let segment = &segments[0];
                let args: Vec<_> = segment
                    .argv
                    .iter()
                    .map(|word| word.whole.text.as_str())
                    .collect();
                assert_eq!(args, ["echo", "ok"], "{command}");
                assert_eq!(segment.redirects.len(), 1, "{command}");
                assert_eq!(segment.redirects[0].whole.text, target, "{command}");
            }
        }
    }

    #[test]
    fn active_leading_backslashes_stay_relative_to_home_cwd() {
        let home = tempfile::tempdir().unwrap();
        for command in [
            r"cat $'\x2e'/file",
            r#"cat "\\$FILE""#,
            r"cat \\$FILE",
            r#"cat '\'"$FILE""#,
        ] {
            assert_blocked(command, home.path(), Some(home.path()));
        }
    }

    #[test]
    fn ansi_c_blocks_root_prefixed_words_and_opaque_escapes() {
        let home = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        for command in [
            r"cat $'/tmp/\x61.txt'",
            r"cat $'C:/tmp/\x61.txt'",
            r"cat $'C:\tmp\x61.txt'",
        ] {
            assert_blocked(command, home.path(), Some(home.path()));
            assert_blocked(command, home.path(), Some(outside.path()));
            assert_blocked(command, home.path(), None);
        }
        assert_blocked("cat $'/tmp/plain.txt'", home.path(), Some(home.path()));
        for command in [r#"echo '{"items":[1,2]}'"#, r#"echo "{\"items\":[1,2]}""#] {
            assert!(
                check_bash_private_read_in(command, home.path(), Some(home.path())).is_allowed()
            );
        }
    }

    #[test]
    fn slash_prefixed_home_aliases_are_checked_from_outside_home() {
        let home = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        for command in [
            "cat /$DUDUCLAW_HOME/redaction/vault.db",
            "cat //${DUDUCLAW_HOME}/redaction/vault.db",
            "cat /$HOME/.duduclaw/redaction/vault.db",
        ] {
            assert_blocked(command, home.path(), Some(outside.path()));
        }
        assert!(
            check_bash_private_read_in(
                "cat '/$DUDUCLAW_HOME_backup/a'",
                home.path(),
                Some(outside.path())
            )
            .is_allowed()
        );
    }

    #[test]
    fn backticks_mark_inner_words_and_fail_closed_when_unpaired() {
        let home = tempfile::tempdir().unwrap();
        for command in [
            "echo ` printf file`",
            "echo `printf file `",
            "echo \"` printf file `\"",
        ] {
            assert_blocked(command, home.path(), Some(home.path()));
        }
        let segments = lex("echo ` printf '' file `").unwrap();
        assert_eq!(segments[0].argv.len(), 6);
        assert!(
            segments[0].argv[1..]
                .iter()
                .all(|word| word.whole.last_expansion.is_some())
        );
        assert!(lex(r"echo `printf file\`").is_err());
        assert!(lex(r#"echo "`printf file""#).is_err());
        for command in [r"echo '\`'", r"echo \`", r#"echo "\`""#] {
            assert!(
                check_bash_private_read_in(command, home.path(), Some(home.path())).is_allowed()
            );
        }
        assert!(matches!(
            check_bash_private_read_in("echo `printf file", home.path(), None),
            GuardDecision::BlockedUnresolvablePath { .. }
        ));
    }

    #[test]
    fn nested_shell_options_keep_command_text_in_scope() {
        let home = tempfile::tempdir().unwrap();
        for command in [
            "sh +e +u -c 'cat *'",
            "bash +x +o errexit +O extglob -c 'cat *'",
            "bash -c +o errexit -- 'cat *'",
            "fish --command 'cat *'",
            "fish --command='cat *'",
        ] {
            assert_blocked(command, home.path(), Some(home.path()));
        }
        assert!(
            check_bash_private_read_in(
                "bash +o 'cat *' -c 'echo safe'",
                home.path(),
                Some(home.path())
            )
            .is_allowed()
        );
    }

    #[test]
    fn posix_dashes_and_attached_options_preserve_command_payloads() {
        let home = tempfile::tempdir().unwrap();
        for command in [
            "bash -c - 'cat *'",
            "sh -c - 'cat *'",
            "zsh -c - 'cat *'",
            "zsh -oerrexit -c 'cat *'",
            "zsh +oerrexit -c 'cat *'",
            "bash -co pipefail 'cat *'",
            "bash -c -xo pipefail 'cat *'",
            "bash +o errexit -c 'cat *'",
        ] {
            assert_blocked(command, home.path(), Some(home.path()));
        }
    }

    #[test]
    fn env_accepts_assignment_names_outside_shell_identifier_syntax() {
        let home = tempfile::tempdir().unwrap();
        for command in [
            "env 1=2 bash -c 'cat *'",
            "env -i A-B=1 bash -c 'cat *'",
            "env -- 1=2 A-B=1 bash -c 'cat *'",
        ] {
            assert_blocked(command, home.path(), Some(home.path()));
        }
        assert!(
            check_bash_private_read_in("1=2 bash -c 'cat *'", home.path(), Some(home.path()))
                .is_allowed()
        );
    }

    #[test]
    fn all_fish_command_options_are_checked() {
        let home = tempfile::tempdir().unwrap();
        for command in [
            "fish -C 'cat *'",
            "fish --init-command 'cat *'",
            "fish --init-command='cat *'",
            "fish -c'cat *'",
            "fish -C'cat *'",
            "fish -ic 'cat *'",
            "fish -c 'echo safe' -C 'cat *'",
            "fish -C 'echo safe' --command='cat *'",
            "fish -c 'echo safe' -c 'cat *'",
        ] {
            assert_blocked(command, home.path(), Some(home.path()));
        }
        assert!(
            check_bash_private_read_in(
                "fish -c 'echo safe' -- --command 'cat *'",
                home.path(),
                Some(home.path())
            )
            .is_allowed()
        );
    }

    #[test]
    fn env_split_string_fails_closed_for_quoted_inner_commands() {
        let home = tempfile::tempdir().unwrap();
        for command in [
            r#"env -S 'bash -c "cat *"'"#,
            r#"env --split-string 'bash -c "cat *"'"#,
            r#"env --split-string='bash -c "cat *"'"#,
            r#"env -S'bash -c "cat *"'"#,
        ] {
            assert!(
                matches!(
                    check_bash_private_read_in(command, home.path(), Some(home.path())),
                    GuardDecision::BlockedUnresolvablePath { .. }
                ),
                "{command:?}"
            );
        }
    }

    #[test]
    fn relative_redaction_path_skips_leading_curdir_components() {
        let home = tempfile::tempdir().unwrap();
        let cwd = home.path().join("agents/tester");
        for command in ["cat ./redaction/vault.db", "cat ././redaction/vault.db"] {
            assert_blocked(command, home.path(), Some(&cwd));
        }
        assert!(
            check_bash_private_read_in("cat ./redaction-notes/file", home.path(), Some(&cwd))
                .is_allowed()
        );
    }

    #[test]
    #[cfg(unix)]
    fn quoted_expansion_path_through_external_symlink_into_home_is_blocked() {
        let home = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(home.path(), outside.path().join("alias")).unwrap();
        assert_blocked("cat './alias/note[x]'", home.path(), Some(outside.path()));
        assert!(
            check_bash_private_read_in("cat './alias/notex'", home.path(), Some(outside.path()))
                .is_allowed()
        );
    }

    #[test]
    fn checks_every_unquoted_equals_suffix() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("redaction/vault.db");
        for command in [
            format!("A=B='{}' env", path.display()),
            format!("echo A=B=C='{}'", path.display()),
        ] {
            assert_blocked(&command, home.path(), None);
        }
        let segments = lex(&format!("echo 'A=B={}'", path.display())).unwrap();
        assert!(segments[0].argv[1].unquoted_eq_rhs.is_empty());
    }

    #[test]
    fn colon_data_is_distinct_from_windows_drive_paths() {
        for data in [
            "2026-12-31T10:00:00Z",
            "ws://example.test:8080/path",
            "ssh://example.test/path",
        ] {
            assert!(windows_colon_data(data), "{data}");
            assert!(!windows_absolute_spelling(data), "{data}");
        }
        for drive in [
            r"C:\redaction\vault.db",
            "C:/redaction/vault.db",
            "C://redaction/vault.db",
            r"\\server\share\file",
        ] {
            assert!(!windows_colon_data(drive), "{drive}");
            assert!(windows_absolute_spelling(drive), "{drive}");
        }
        assert!(!windows_absolute_spelling(r"\$FILE"));
    }

    #[test]
    fn windows_file_urls_are_not_classified_as_colon_data() {
        for uri in [
            "file:///C:/notes.txt",
            "FiLe://server/share/notes.txt",
            "FILE://localhost/C:/notes.txt",
        ] {
            assert!(!windows_colon_data(uri), "{uri}");
        }
    }

    #[test]
    #[cfg(windows)]
    fn windows_colon_data_skips_canonicalization_but_drive_paths_are_checked() {
        let home = tempfile::tempdir().unwrap();
        for data in [
            "2026-12-31T10:00:00Z",
            "ws://example.test:8080/path",
            "ssh://example.test/path",
        ] {
            assert!(
                check_bash_private_read_in(
                    &format!("echo '{data}'"),
                    home.path(),
                    Some(home.path())
                )
                .is_allowed(),
                "{data}"
            );
        }
        assert_blocked(
            &format!("cat '{}'", home.path().join("redaction/vault.db").display()),
            home.path(),
            Some(home.path()),
        );
    }
}
