//! A shell command cut into the commands it runs, for the permission card.
//!
//! The cut is for reading only: every character of the command is in one of
//! the parts or is the joiner between two of them, so nothing it does can hide
//! behind a shortened line. What the gate allows is decided elsewhere
//! ([`crate::always_allows`]).

/// One command of a line, and what joins it to the one before.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandPart {
    /// `&&`, `||`, `|`, `;`, `&`; empty for the first part and for a new line.
    pub joiner: &'static str,
    /// The command as it was written.
    pub text: String,
}

/// Cuts `command` at its joiners and line ends. What is in quotes, in `(..)`,
/// `$(..)` or backticks stays whole, and so does a command with a here-document.
pub fn command_parts(command: &str) -> Vec<CommandPart> {
    let chars: Vec<char> = command.chars().collect();
    // A `<<` makes what follows its line text and not commands.
    let mut heredoc = false;
    let mut parts: Vec<CommandPart> = Vec::new();
    let mut joiner = "";
    let mut text = String::new();
    let mut quote: Option<char> = None;
    let mut depth = 0usize;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        if heredoc && (c == '\n' || text.contains('\n')) {
            text.push(c);
            i += 1;
            continue;
        }
        if c == '\\' && quote != Some('\'') {
            text.push(c);
            if let Some(next) = next {
                text.push(next);
            }
            i += 2;
            continue;
        }
        if let Some(open) = quote {
            text.push(c);
            if c == open {
                quote = None;
            }
            i += 1;
            continue;
        }
        heredoc |= c == '<' && next == Some('<');
        let redirect = i > 0 && chars[i - 1] == '>' || next == Some('>');
        let cut = match c {
            '\'' | '"' | '`' => {
                quote = Some(c);
                None
            }
            '(' => {
                depth += 1;
                None
            }
            ')' => {
                depth = depth.saturating_sub(1);
                None
            }
            _ if depth > 0 => None,
            '&' if next == Some('&') => Some(("&&", 2)),
            '|' if next == Some('|') => Some(("||", 2)),
            // `2>&1`, `&> file` and `>| file` belong to a redirect.
            '&' | '|' if redirect => None,
            '|' => Some(("|", 1)),
            '&' => Some(("&", 1)),
            ';' if next != Some(';') && !(i > 0 && chars[i - 1] == ';') => Some((";", 1)),
            '\n' => Some(("", 1)),
            _ => None,
        };
        match cut {
            Some((next_joiner, width)) => {
                push(&mut parts, joiner, &mut text);
                joiner = next_joiner;
                i += width;
            }
            None => {
                text.push(c);
                i += 1;
            }
        }
    }
    // A joiner with nothing after it (`sleep 9 &`) goes with its command.
    if text.trim().is_empty() && !joiner.is_empty() {
        if let Some(last) = parts.last_mut() {
            last.text.push(' ');
            last.text.push_str(joiner);
        }
    }
    push(&mut parts, joiner, &mut text);
    parts
}

fn push(parts: &mut Vec<CommandPart>, joiner: &'static str, text: &mut String) {
    let taken = std::mem::take(text);
    if !taken.trim().is_empty() {
        parts.push(CommandPart {
            joiner,
            text: taken.trim().to_string(),
        });
    }
}

/// `text` with every character a terminal would act on written out, so a
/// command cannot move the cursor or turn the text around it. Line ends stay.
pub fn visible_text(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        match c {
            '\n' => out.push(c),
            '\t' => out.push_str("    "),
            '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{200b}'..='\u{200f}' => {
                out.push_str(&format!("\\u{{{:x}}}", c as u32));
            }
            c if c.is_control() => out.push_str(&format!("\\x{:02x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cut(command: &str) -> Vec<(&'static str, String)> {
        command_parts(command)
            .into_iter()
            .map(|part| (part.joiner, part.text))
            .collect()
    }

    #[test]
    fn each_command_is_a_part() {
        assert_eq!(
            cut("rm -rf out && npm test > out/a.txt 2>&1; git log | head -3 || true"),
            [
                ("", "rm -rf out".to_string()),
                ("&&", "npm test > out/a.txt 2>&1".into()),
                (";", "git log".into()),
                ("|", "head -3".into()),
                ("||", "true".into()),
            ]
        );
    }

    #[test]
    fn what_belongs_together_stays_whole() {
        for command in [
            "git commit -m 'a && b; c'",
            r#"echo "x | y""#,
            "echo $(ls; pwd)",
            "echo `ls | wc`",
            "(cd x && make)",
            r"find . -name '*.o' -exec rm {} \;",
            "cat <<EOF > a.txt\none; two\nEOF",
            "make &> log.txt",
            "sort a >| b",
            "sleep 9 &",
        ] {
            assert_eq!(cut(command), [("", command.to_string())], "{command}");
        }
    }

    #[test]
    fn a_line_end_starts_a_new_part() {
        assert_eq!(
            cut("cd x\nmake"),
            [("", "cd x".to_string()), ("", "make".into())]
        );
    }

    /// Nothing of a command is lost, whatever it holds.
    #[test]
    fn every_character_is_shown() {
        for command in [
            "a&&b||c|d;e&f",
            "a | b 2>&1 >/dev/null & c",
            "x=1; for i in 1 2; do echo $i; done",
            "case a in a) b;; c) d;; esac",
            "echo 'unfinished",
            "echo a\\",
        ] {
            let bare =
                |text: &str| -> String { text.chars().filter(|c| !c.is_whitespace()).collect() };
            let shown: String = command_parts(command)
                .iter()
                .map(|part| format!("{}{}", part.joiner, part.text))
                .collect();
            assert_eq!(bare(&shown), bare(command), "{command}");
        }
    }

    #[test]
    fn a_hidden_character_is_written_out() {
        assert_eq!(
            visible_text("ls\x1b[2K\u{202e}x\n"),
            "ls\\x1b[2K\\u{202e}x\n"
        );
    }
}
