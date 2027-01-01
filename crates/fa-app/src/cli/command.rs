//! Commands as people read, type and paste them.

use crate::answer::Action;

/// One argument, quoted for the shell of this system when it needs it.
pub fn argument(value: &str) -> String {
    // PowerShell takes a bare -- away before a script sees it, and npm installs `fast` as one.
    if cfg!(windows) && value == "--" {
        return "\"--\"".into();
    }
    // Unquoted, it also takes a comma list apart, reads a leading @ as a splat and cuts -p:x or -Da.b.
    let single_dash = value.starts_with('-') && !value.starts_with("--");
    let cut =
        cfg!(windows) && (value.starts_with('@') || value.contains(',') || (single_dash && value.contains(['.', ':'])));
    let plain = |c: char| c.is_ascii_alphanumeric() || "_./:@+=,-".contains(c);
    if !cut && !value.is_empty() && value.chars().all(plain) {
        return value.to_string();
    }
    if cfg!(windows) {
        // PowerShell ends such a string at a typographic quote too, so each kind is doubled.
        let double = |c: char| std::iter::repeat_n(c, if matches!(c, '\'' | '\u{2018}'..='\u{201b}') { 2 } else { 1 });
        format!("'{}'", value.chars().flat_map(double).collect::<String>())
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

/// A program and its arguments, ready to paste.
pub fn line<S: AsRef<str>>(argv: &[S]) -> String {
    let text = argv.iter().map(|part| argument(part.as_ref())).collect::<Vec<_>>().join(" ");
    if cfg!(windows) && text.starts_with('\'') { format!("& {text}") } else { text }
}

/// A measured command by the name people know it by.
pub fn shown(command: &str) -> String {
    match command.split_once(" --service-driver ") {
        Some((_, file)) => format!("Local service · {}", file.trim_matches(['"', '\''])),
        None => command.to_string(),
    }
}

/// Splits what was typed in the menu the way a shell does.
pub fn split(text: &str) -> anyhow::Result<Vec<String>> {
    let mut args = Vec::new();
    let mut word: Option<String> = None;
    let mut quote = None;
    let mut chars = text.trim().chars().peekable();
    while let Some(c) = chars.next() {
        match (c, quote) {
            (c, Some(open)) if c == open => quote = None,
            ('\\', _)
                if chars.peek().is_some_and(|next| *next == '"' || (!cfg!(windows) && !next.is_alphanumeric())) =>
            {
                word.get_or_insert_default().extend(chars.next());
            }
            ('"' | '\'', None) => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            (c, None) if c.is_whitespace() => args.extend(word.take()),
            (c, _) => word.get_or_insert_default().push(c),
        }
    }
    anyhow::ensure!(quote.is_none(), "Close the quoted argument.");
    args.extend(word);
    anyhow::ensure!(args.first().is_some_and(|program| !program.is_empty()), "Enter a program and its arguments.");
    Ok(args)
}

impl Action {
    /// The command to paste.
    pub fn line(&self) -> String {
        let mut words = vec!["fast".to_string(), self.command.to_string()];
        let here = self.folder.iter().flat_map(|folder| ["--cwd".to_string(), folder.clone()]);
        words.extend(here);
        words.extend(self.options.arguments(self.command));
        line(&words)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn a_typed_command_is_split_like_a_shell_does() {
        assert_eq!(split(r#"node -e "a b" 'c d' e\"f """#).unwrap(), ["node", "-e", "a b", "c d", "e\"f", ""]);
        assert_eq!(split(r"C:\tools\x.exe a").unwrap()[0], r"C:\tools\x.exe");
        assert!(split("node 'x").is_err() && split("  ").is_err());
    }

    #[test]
    fn arguments_are_quoted_only_when_needed() {
        assert_eq!(argument("src/a.py"), "src/a.py");
        assert_eq!(argument("a b"), "'a b'");
        if cfg!(windows) {
            assert_eq!([argument("--"), argument("1,2"), argument("it's")], ["\"--\"", "'1,2'", "'it''s'"]);
        }
        assert_eq!(shown("C:/x/fast.exe --service-driver fast-service.json"), "Local service · fast-service.json");
    }
}
