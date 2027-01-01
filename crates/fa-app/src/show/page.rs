//! What a screen, a report or a comment says, as a list of blocks. Each command writes its answer once
//! (`views`), and it is drawn three ways: in the terminal, as HTML and as Markdown.

use crate::find::cause::HotLine;
use crate::words::percent_1;

/// How a text is meant. Each drawing has its own way to show it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Tone {
    #[default]
    Plain,
    /// The words to read first.
    Strong,
    Quiet,
    Good,
    Warn,
    Bad,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Block {
    /// A heading and, in a quieter voice, what it is about.
    Head(String, String),
    Text(Tone, String),
    /// The answer itself, in one line.
    Verdict(Tone, String),
    /// A command as it was typed, which people copy.
    Command(String),
    /// What a program printed, line by line.
    Output(String),
    /// A name and what is known about it.
    Fact(String, Tone, String),
    Problem(Problem),
    /// Lines of code with their share of the run.
    Code(Vec<HotLine>),
    Table(Table),
}

/// One problem, told in a few lines.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Problem {
    pub number: usize,
    pub share: f64,
    /// `1.20 s · Slow computing`
    pub cost: String,
    pub title: String,
    pub place: String,
    pub code: Vec<HotLine>,
    /// Empty where there is no room for it.
    pub attempt: String,
}

/// Rows of short texts. A share draws a bar in front of its row.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Table {
    /// Empty when the columns speak for themselves.
    pub head: Vec<&'static str>,
    pub rows: Vec<Row>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Row {
    pub tone: Tone,
    pub share: Option<f64>,
    pub cells: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Page {
    /// What was asked, and of which project.
    pub title: String,
    pub blocks: Vec<Block>,
}

impl Page {
    pub fn new(title: impl Into<String>) -> Page {
        Page { title: title.into(), blocks: Vec::new() }
    }

    pub fn head(&mut self, title: &str) {
        self.head_of(title, "");
    }

    pub fn head_of(&mut self, title: &str, about: &str) {
        self.blocks.push(Block::Head(title.into(), about.into()));
    }

    pub fn say(&mut self, tone: Tone, text: impl Into<String>) {
        let text = text.into();
        if !text.trim().is_empty() {
            self.blocks.push(Block::Text(tone, text));
        }
    }

    pub fn verdict(&mut self, tone: Tone, text: impl Into<String>) {
        self.blocks.push(Block::Verdict(tone, text.into()));
    }

    pub fn command(&mut self, text: impl Into<String>) {
        self.blocks.push(Block::Command(text.into()));
    }

    /// The end of what a program printed, where errors are. `all` keeps every line.
    pub fn output(&mut self, text: &str, all: bool) {
        let text = crate::words::clean(text.trim_end());
        let lines: Vec<&str> = text.lines().collect();
        let skipped = if all { 0 } else { lines.len().saturating_sub(15) };
        if !text.trim().is_empty() {
            let note =
                if skipped > 0 { format!("… {skipped} lines before this. Add --details.\n") } else { String::new() };
            self.blocks.push(Block::Output(note + &lines[skipped..].join("\n")));
        }
    }

    pub fn fact(&mut self, name: &str, text: impl Into<String>) {
        self.fact_in(Tone::Plain, name, text);
    }

    pub fn fact_in(&mut self, tone: Tone, name: &str, text: impl Into<String>) {
        let text = text.into();
        if !text.is_empty() {
            self.blocks.push(Block::Fact(name.into(), tone, text));
        }
    }

    pub fn code(&mut self, lines: &[HotLine]) {
        if !lines.is_empty() {
            self.blocks.push(Block::Code(lines.to_vec()));
        }
    }

    /// Rows without a heading. Nothing is written when there are none.
    pub fn rows(&mut self, rows: impl IntoIterator<Item = Row>) {
        self.table(&[], rows);
    }

    pub fn table(&mut self, head: &[&'static str], rows: impl IntoIterator<Item = Row>) {
        let rows: Vec<Row> = rows.into_iter().collect();
        if !rows.is_empty() {
            self.blocks.push(Block::Table(Table { head: head.to_vec(), rows }));
        }
    }
}

impl Row {
    pub fn new<S: Into<String>>(cells: impl IntoIterator<Item = S>) -> Row {
        Row { cells: cells.into_iter().map(Into::into).collect(), ..Row::default() }
    }

    /// A row that starts with its share of the whole.
    pub fn part<S: Into<String>>(share: f64, cells: impl IntoIterator<Item = S>) -> Row {
        Row { share: Some(share), ..Row::new(cells) }
    }

    pub fn tone(self, tone: Tone) -> Row {
        Row { tone, ..self }
    }
}

/// What is written on a line, or what is called there when the text is not known.
pub fn written(line: &HotLine) -> String {
    line.code.clone().or_else(|| line.call.as_ref().map(|call| format!("{call}()"))).unwrap_or_default()
}

/// Escapes what Markdown or HTML inside Markdown would read as its own.
fn escape(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        match c {
            '<' => out.push_str("&lt;"),
            '&' => out.push_str("&amp;"),
            '\\' | '*' | '_' | '[' | ']' | '|' | '#' | '~' => out.extend(['\\', c]),
            // A name after it would be told about the comment.
            '@' => out.push_str("@\u{200b}"),
            '\n' | '\r' => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

/// Text between backticks, with more of them than the text has in a row.
fn inline_code(text: &str) -> String {
    let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest + 1);
    let space = if text.starts_with('`') || text.ends_with('`') { " " } else { "" };
    format!("{fence}{space}{}{space}{fence}", text.replace(['\n', '\r'], " ").replace('|', "\\|"))
}

/// Our own sentences name code between backticks. The rest is escaped.
fn sentence(text: &str) -> String {
    text.split('`').enumerate().map(|(at, part)| if at % 2 == 1 { inline_code(part) } else { escape(part) }).collect()
}

fn fenced(lines: &[HotLine], indent: &str) -> String {
    if lines.is_empty() {
        return String::new();
    }
    let row = |line: &HotLine| {
        let text = written(line).replace("```", "'''");
        format!("{indent}{:>6} {:>5}  {text}\n", percent_1(line.share), line.line)
    };
    format!("{indent}```text\n{}{indent}```\n", lines.iter().map(row).collect::<String>())
}

impl Page {
    /// For a comment on a pull request or a `.md` file.
    pub fn markdown(&self) -> String {
        let mut out = String::new();
        if !self.title.is_empty() {
            out.push_str(&format!("## {}\n", escape(&self.title)));
        }
        let mut fact = false;
        for block in &self.blocks {
            let is_fact = matches!(block, Block::Fact(..));
            if !(fact && is_fact) {
                out.push('\n');
            }
            fact = is_fact;
            match block {
                Block::Head(title, about) if about.is_empty() => out.push_str(&format!("### {}\n", escape(title))),
                Block::Head(title, about) => out.push_str(&format!("### {}: {}\n", escape(title), escape(about))),
                Block::Text(Tone::Quiet, text) => out.push_str(&format!("<sub>{}</sub>\n", sentence(text))),
                Block::Text(Tone::Warn | Tone::Bad, text) => out.push_str(&format!("> {}\n", sentence(text))),
                Block::Text(_, text) => out.push_str(&format!("{}\n", sentence(text))),
                Block::Verdict(_, text) => out.push_str(&format!("**{}**\n", sentence(text))),
                Block::Command(text) => out.push_str(&format!("{}\n", inline_code(text))),
                Block::Output(text) => out.push_str(&format!("```text\n{}\n```\n", text.replace("```", "'''"))),
                Block::Fact(name, _, text) if name.is_empty() => out.push_str(&format!("  - {}\n", sentence(text))),
                Block::Fact(name, _, text) => out.push_str(&format!("- **{}**: {}\n", escape(name), sentence(text))),
                Block::Problem(p) => {
                    out.push_str(&format!("{}. **{}** {}\\\n", p.number, percent_1(p.share), sentence(&p.title)));
                    let place =
                        if p.place.is_empty() { String::new() } else { format!("{} · ", inline_code(&p.place)) };
                    out.push_str(&format!("   {place}{}\n", escape(&p.cost)));
                    out.push_str(&fenced(&p.code, "   "));
                    if !p.attempt.is_empty() {
                        out.push_str(&format!("\n   {}\n", sentence(&p.attempt)));
                    }
                }
                Block::Code(lines) => out.push_str(&fenced(lines, "")),
                Block::Table(table) => {
                    let shares = table.rows.iter().any(|row| row.share.is_some());
                    let columns = table.rows.iter().map(|row| row.cells.len()).max().unwrap_or(0) + usize::from(shares);
                    let line = |cells: Vec<String>| {
                        let empty = columns.saturating_sub(cells.len());
                        format!("| {}{} |\n", cells.join(" | "), " | ".repeat(empty))
                    };
                    let mut head: Vec<String> = table.head.iter().map(|cell| escape(cell)).collect();
                    if shares {
                        head.insert(0, "Share".into());
                    }
                    out.push_str(&line(head));
                    out.push_str(&line(vec!["---".into(); columns]));
                    for row in &table.rows {
                        let share = shares.then(|| row.share.map(percent_1).unwrap_or_default());
                        out.push_str(&line(share.into_iter().chain(row.cells.iter().map(|c| sentence(c))).collect()));
                    }
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_cannot_be_broken_by_a_name() {
        let mut page = Page::new("Fast Anything");
        page.verdict(Tone::Good, "Faster");
        page.fact("Files", "a_b.py <img> @someone");
        page.fact("Cause", "`a|b` is slow");
        page.table(&["Name"], [Row::part(0.5, ["x|y"])]);
        page.command("node -e \"`x`\"");
        assert_eq!(
            page.markdown(),
            "## Fast Anything\n\n**Faster**\n\n- **Files**: a\\_b.py &lt;img> @\u{200b}someone\n- **Cause**: `a\\|b` is slow\n\n| Share | Name |\n| --- | --- |\n| 50.0% | x\\|y |\n\n``node -e \"`x`\"``\n"
        );
    }
}
