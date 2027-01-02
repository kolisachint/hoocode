//! A short name for a shell command: the program it runs, so a row reads
//! `slow-suite.sh`, not `cd /a/b && sh scripts/slow-suite.sh > out.log 2>&1`.

/// Programs that run what their next argument names.
const RUNNERS: [&str; 14] = [
    "sh", "bash", "zsh", "dash", "fish", "python", "python3", "node", "deno", "bun", "ruby",
    "perl", "npx", "uvx",
];
/// Programs that only start another one.
const PREFIXES: [&str; 8] = [
    "sudo", "env", "exec", "nohup", "time", "nice", "command", "stdbuf",
];
/// Most characters of a name.
const NAME_CHARS: usize = 40;

/// The name of `command`: its first part that is not a `cd`, named after the
/// script or module when a runner starts one.
pub fn job_name(command: &str) -> String {
    let parts = split_parts(command);
    let words = parts
        .iter()
        .map(|part| useful_words(part))
        .find(|words| !words.is_empty() && words[0] != "cd")
        .or_else(|| parts.first().map(|part| useful_words(part)))
        .unwrap_or_default();
    let Some((program, rest)) = words.split_first() else {
        return command.trim().chars().take(NAME_CHARS).collect();
    };
    let program = base(program);
    let named: Vec<String> = if RUNNERS.contains(&program.as_str()) {
        match rest.iter().position(|w| w == "-m") {
            Some(at) => without_flags(rest[at + 1..].iter()),
            None => {
                let args = rest.iter().skip_while(|w| w.starts_with('-'));
                let mut named = without_flags(args);
                if let Some(first) = named.first_mut() {
                    *first = base(first);
                }
                named
            }
        }
    } else {
        std::iter::once(program.clone())
            .chain(without_flags(rest.iter()))
            .collect()
    };
    let named = if named.is_empty() {
        vec![program]
    } else {
        named
    };
    shorten(&named)
}

/// The words that say what runs: up to the first long flag, without the short
/// ones. A file that a flag names is its last part.
fn without_flags<'a>(words: impl Iterator<Item = &'a String>) -> Vec<String> {
    words
        .take_while(|word| !word.starts_with("--"))
        .filter(|word| !word.starts_with('-'))
        .map(|word| {
            if word.starts_with('/') || word.starts_with("./") || word.starts_with("../") {
                base(word)
            } else {
                word.clone()
            }
        })
        .collect()
}

/// The words that fit in a name, whole.
fn shorten(words: &[String]) -> String {
    let mut name = String::new();
    for word in words {
        let next = if name.is_empty() {
            word.clone()
        } else {
            format!("{name} {word}")
        };
        if next.chars().count() > NAME_CHARS {
            break;
        }
        name = next;
    }
    if name.is_empty() {
        name = words.concat().chars().take(NAME_CHARS).collect();
    }
    name
}

/// A path's last part.
fn base(word: &str) -> String {
    word.rsplit('/')
        .find(|part| !part.is_empty())
        .unwrap_or(word)
        .to_string()
}

/// A part's words without its redirects, leading assignments and prefixes.
fn useful_words(part: &str) -> Vec<String> {
    let mut words: Vec<String> = Vec::new();
    let mut skip_next = false;
    for word in split_words(part) {
        if std::mem::take(&mut skip_next) {
            continue;
        }
        if word.contains('>') || word.starts_with('<') {
            skip_next = word.ends_with('>') || word.ends_with('<');
            continue;
        }
        if words.is_empty() && (is_assignment(&word) || PREFIXES.contains(&word.as_str())) {
            continue;
        }
        words.push(word);
    }
    words
}

fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

/// The command's parts, cut at `&&`, `||`, `;`, `|`, `&` and line ends outside quotes.
fn split_parts(command: &str) -> Vec<String> {
    let mut parts = vec![String::new()];
    let mut quote: Option<char> = None;
    let mut prev = ' ';
    for c in command.chars() {
        match quote {
            Some(q) => {
                if c == q {
                    quote = None;
                }
            }
            None if c == '\'' || c == '"' => quote = Some(c),
            // `2>&1` and `&>` belong to a redirect.
            None if matches!(c, '|' | ';' | '\n') || (c == '&' && prev != '>') => {
                parts.push(String::new());
                prev = c;
                continue;
            }
            None => {}
        }
        prev = c;
        if let Some(part) = parts.last_mut() {
            part.push(c);
        }
    }
    parts.retain(|part| !part.trim().is_empty());
    parts
}

/// Words at whitespace, with quotes taken off.
fn split_words(part: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quote: Option<char> = None;
    for c in part.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => word.push(c),
            None if c == '\'' || c == '"' => quote = Some(c),
            None if c.is_whitespace() => {
                if !word.is_empty() {
                    words.push(std::mem::take(&mut word));
                }
            }
            None => word.push(c),
        }
    }
    if !word.is_empty() {
        words.push(word);
    }
    words
}

#[cfg(test)]
mod tests {
    use super::job_name;

    #[test]
    fn a_job_is_named_after_what_it_runs() {
        for (command, name) in [
            ("sh scripts/slow-suite.sh", "slow-suite.sh"),
            (
                "cd /a/b && sh scripts/check.sh src/a.js > o.txt 2>&1",
                "check.sh src/a.js",
            ),
            ("python3 -m http.server 8306", "http.server 8306"),
            ("npm run dev", "npm run dev"),
            ("NODE_ENV=test npx jest --watch", "jest"),
            ("./target/debug/hoocode --print hi", "hoocode"),
            ("sleep 30 &", "sleep 30"),
            ("bash", "bash"),
            (
                "docker compose -f ./docker/dev.yml up --build",
                "docker compose dev.yml up",
            ),
            ("npx jest --runInBand --coverage", "jest"),
            ("python3 --version", "python3"),
            ("cd x", "cd x"),
            ("tail -f 'my log.txt' | grep error", "tail my log.txt"),
            ("", ""),
        ] {
            assert_eq!(job_name(command), name, "{command}");
        }
    }
}
