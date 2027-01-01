//! Draws a page in the terminal: colors, widths and line breaks.

use std::io::IsTerminal as _;
use std::sync::OnceLock;

use crate::show::page::{Block, Page, Problem, Row, Table, Tone, written};
use crate::words::{clean, percent_1};

/// What this terminal can show.
#[derive(Debug, Clone, Copy)]
pub struct Look {
    pub colors: bool,
    pub light: bool,
    /// The cursor can move, so a line can be drawn again.
    pub moves: bool,
}

/// The look of the standard output, found once.
pub fn look() -> Look {
    static LOOK: OnceLock<Look> = OnceLock::new();
    *LOOK.get_or_init(|| {
        let set = |name| std::env::var_os(name).is_some_and(|value| !value.is_empty());
        let dumb = std::env::var("TERM").is_ok_and(|term| term == "dumb");
        let moves = std::io::stdout().is_terminal() && !dumb && fa_sys::term::styled();
        let background = std::env::var("COLORFGBG").ok().and_then(|v| v.rsplit(';').next()?.parse::<u32>().ok());
        Look { colors: moves && !set("NO_COLOR"), light: background.is_some_and(|color| color >= 7), moves }
    })
}

/// Columns there are for text, within what is good to read.
pub fn width() -> usize {
    fa_sys::term::size().map_or(92, |(columns, _)| columns).saturating_sub(2).clamp(28, 104)
}

pub fn height() -> usize {
    fa_sys::term::size().map_or(24, |(_, rows)| rows)
}

/// The brand's colors, and one more for lines that only guide the eye.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ink {
    Tone(Tone),
    Brand,
    Rule,
    Chosen,
}

impl Look {
    pub fn paint(self, ink: Ink, text: &str) -> String {
        if !self.colors || text.is_empty() {
            return text.to_string();
        }
        let (dark, light) = match ink {
            Ink::Tone(Tone::Plain) => ("38;2;243;240;231", "38;2;18;18;18"),
            Ink::Tone(Tone::Strong) => ("1", "1"),
            Ink::Tone(Tone::Quiet) => ("38;2;161;165;169", "38;2;79;87;93"),
            Ink::Tone(Tone::Good) => ("38;2;83;217;174", "38;2;5;112;88"),
            Ink::Tone(Tone::Warn) => ("38;2;255;196;101", "38;2;150;83;0"),
            Ink::Tone(Tone::Bad) | Ink::Brand => ("38;2;255;106;43", "38;2;184;65;13"),
            Ink::Rule => ("38;2;74;78;83", "38;2;196;200;204"),
            Ink::Chosen => ("1;48;2;62;36;25;38;2;255;191;156", "1;48;2;255;233;221;38;2;127;45;12"),
        };
        format!("\x1b[{}m{text}\x1b[0m", if self.light { light } else { dark })
    }

    pub fn tone(self, tone: Tone, text: &str) -> String {
        self.paint(Ink::Tone(tone), text)
    }

    /// A share of the whole as a line of `cells`.
    pub fn bar(self, share: f64, cells: usize, ink: Ink) -> String {
        let half = (0..=cells * 2).rev().find(|n| *n as f64 <= share.clamp(0.0, 1.0) * cells as f64 * 2.0 + 0.5);
        let half = half.unwrap_or(0).max(usize::from(share > 0.0));
        let (full, rest) = (half / 2, half % 2);
        if self.colors {
            let mark = "━".repeat(full) + if rest == 1 { "╸" } else { "" };
            self.paint(ink, &mark) + &self.paint(Ink::Rule, &"─".repeat(cells - full - rest))
        } else {
            "█".repeat(full + rest) + &"░".repeat(cells - full - rest)
        }
    }

    pub fn name(self) -> String {
        format!("{} {}", self.tone(Tone::Plain, "FAST"), self.paint(Ink::Brand, "ANYTHING"))
    }

    /// The first line of every answer.
    fn title(self, context: &str, w: usize) -> String {
        let version = concat!("v", env!("CARGO_PKG_VERSION"));
        let context = clip(context, w.saturating_sub(21));
        let used = 13 + if context.is_empty() { 0 } else { 5 + columns(&context) } + 2;
        let context = if context.is_empty() {
            String::new()
        } else {
            format!("  {}  {}", self.tone(Tone::Quiet, "/"), self.tone(Tone::Plain, &context))
        };
        let room = w.saturating_sub(used + version.len() + 2);
        let version = if room >= 3 { " ".repeat(room) + &self.tone(Tone::Quiet, version) } else { String::new() };
        format!("  {}{context}{version}", self.name())
    }

    /// The logo, `label` and, for the menu, the folder.
    pub fn logo(self, label: &str, path: Option<&str>) -> String {
        let w = width();
        let version = concat!("v", env!("CARGO_PKG_VERSION"));
        let env = |name: &str| std::env::var(name).unwrap_or_default();
        let wish = env("FAST_ANYTHING_LOGO");
        let nested = !env("TMUX").is_empty() || !env("STY").is_empty();
        let windows = cfg!(windows) && !env("WT_SESSION").is_empty() && env("TERM_PROGRAM").is_empty();
        let sixel = self.colors
            && w >= 41
            && (wish == "sixel"
                || (wish.is_empty() && !nested && path.is_none() && (windows || env("TERM").contains("sixel"))));
        let quiet = |text: &str| self.tone(Tone::Quiet, text);
        let below = path.map(|path| format!("  {}\n", quiet(&clip(path, w - 4)))).unwrap_or_default();
        if sixel {
            let caption = self.tone(Tone::Plain, &clip(label, w.saturating_sub(version.len() + 7)));
            return format!("\n  {}\n  {}   {caption}\n{below}", self.graphic(w), quiet(version));
        }
        if self.colors && wish != "plain" && w >= 44 && height() >= 20 {
            // The F of the brand in square pixels, two to a character: three bars, 9, 6 and 3 wide, that lean.
            let pixels = [
                ("  ▄████████▀", Ink::Tone(Tone::Plain)),
                ("  ▄▄▄▄▄▄    ", Ink::Tone(Tone::Plain)),
                (" ▀▀▀▀▀▀     ", Ink::Tone(Tone::Plain)),
                ("▄██▀        ", Ink::Brand),
            ];
            let side = [
                format!("{}  {}", self.name(), quiet(version)),
                self.tone(Tone::Plain, &clip(label, w - 19)),
                path.map(|path| quiet(&clip(path, w - 19))).unwrap_or_default(),
                String::new(),
            ];
            let rows =
                pixels.iter().zip(side).map(|((mark, ink), side)| format!("  {}    {side}\n", self.paint(*ink, mark)));
            return format!("\n{}", rows.collect::<String>());
        }
        format!("\n  {}   {}\n  {}\n{below}", self.name(), quiet(version), quiet(&clip(label, w - 4)))
    }

    /// The wordmark as a picture, in the brand's colors blended with the background.
    fn graphic(self, w: usize) -> String {
        let image = match w {
            80.. => include_str!("../../rt/logo-large.sixel"),
            58.. => include_str!("../../rt/logo-normal.sixel"),
            _ => include_str!("../../rt/logo-small.sixel"),
        };
        let (size, image) = image.split_once('\n').unwrap_or(("", image));
        let paper = if self.light { 250.0 } else { 12.0 };
        let palette = (1..=16_u32).map(|index| {
            let (ink, part) = match (index > 8, self.light) {
                (true, _) => ([255.0, 106.0, 43.0], f64::from(index - 8) / 8.0),
                (false, true) => ([18.0; 3], f64::from(index) / 8.0),
                (false, false) => ([243.0, 240.0, 231.0], f64::from(index) / 8.0),
            };
            let color = ink.map(|channel: f64| format!("{:.0}", (paper + (channel - paper) * part) / 2.55));
            format!("#{index};2;{}", color.join(";"))
        });
        format!("\x1bP0;1;0q{size}{}{image}\x1b\\", palette.collect::<String>())
    }
}

/// One line without anything a terminal would act on.
fn flat(text: &str) -> String {
    clean(text).replace(['\r', '\n', '\t'], " ")
}

fn cells(c: char) -> usize {
    match u32::from(c) {
        // Marks that sit on the letter before, and joiners.
        0x300..=0x36F | 0x200B..=0x200D | 0x20D0..=0x20FF | 0xFE00..=0xFE0F => 0,
        0x1100..=0x115F
        | 0x2E80..=0xA4CF
        | 0xAC00..=0xD7A3
        | 0xF900..=0xFAFF
        | 0xFE10..=0xFE1F
        | 0xFE30..=0xFE6F
        | 0xFF01..=0xFF60
        | 0xFFE0..=0xFFE6
        | 0x1F1E6..=0x1F1FF
        | 0x1F300..=0x1FAFF
        | 0x20000..=0x3FFFF => 2,
        _ => 1,
    }
}

/// How many columns `text` takes, without its colors.
pub fn columns(text: &str) -> usize {
    flat(text).chars().map(cells).sum()
}

pub fn clip(text: &str, room: usize) -> String {
    let text = flat(text);
    if columns(&text) <= room {
        return text;
    }
    let mut used = 1;
    let kept: String = text
        .chars()
        .take_while(|c| {
            used += cells(*c);
            used <= room
        })
        .collect();
    if room == 0 { kept } else { kept + "…" }
}

pub fn pad(text: &str, room: usize) -> String {
    let text = clip(text, room);
    let empty = room.saturating_sub(columns(&text));
    text + &" ".repeat(empty)
}

pub fn wrap(text: &str, room: usize) -> Vec<String> {
    let room = room.max(1);
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in flat(text).split_whitespace() {
        if !line.is_empty() && columns(&line) + 1 + columns(word) > room {
            lines.push(std::mem::take(&mut line));
        }
        let mut word = word.to_string();
        while columns(&word) > room {
            let mut used = 0;
            let fits = word.char_indices().take_while(|(_, c)| {
                used += cells(*c);
                used <= room
            });
            let mut end = fits.last().map_or(word.len(), |(at, c)| at + c.len_utf8());
            // A path breaks after a separator when there is one in the second half of the line.
            if let Some(at) = word[..end].rfind(['/', '\\']).filter(|at| *at >= end / 2 && at + 1 < end) {
                end = at + 1;
            }
            let rest = word.split_off(end);
            lines.push(std::mem::replace(&mut word, rest));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(&word);
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

/// Our sentences name code between backticks, which a terminal does not need.
fn spoken(text: &str) -> String {
    text.replace('`', "")
}

/// The page as text, `w` columns wide.
pub fn draw(page: &Page, look: Look, w: usize) -> String {
    let mut out = vec![String::new(), look.title(&page.title, w), String::new()];
    for block in &page.blocks {
        block_lines(&mut out, block, look, w);
    }
    let mut text = String::new();
    let mut empty = false;
    for line in out {
        // Blocks ask for the space they need. Two in a row leave one empty line.
        if !(empty && line.is_empty()) {
            text.push_str(line.trim_end());
            text.push('\n');
        }
        empty = line.is_empty();
    }
    text
}

fn prose(out: &mut Vec<String>, look: Look, w: usize, indent: usize, tone: Tone, text: &str) {
    for part in wrap(&spoken(text), w.saturating_sub(indent + 2)) {
        out.push(" ".repeat(indent) + &look.tone(tone, &part));
    }
}

fn block_lines(out: &mut Vec<String>, block: &Block, look: Look, w: usize) {
    match block {
        Block::Head(title, about) => {
            let title = clip(title, w - 7);
            let about =
                if about.is_empty() { String::new() } else { clip(&format!("  /  {about}"), w - 7 - columns(&title)) };
            let rule = "─".repeat(w.saturating_sub(columns(&title) + columns(&about) + 6));
            out.push(String::new());
            out.push(format!(
                "  {}{}  {}",
                look.tone(Tone::Strong, &title),
                look.tone(Tone::Quiet, &about),
                look.paint(Ink::Rule, &rule)
            ));
        }
        Block::Text(tone, text) => prose(out, look, w, 2, *tone, text),
        Block::Verdict(tone, text) => {
            let mark = match tone {
                Tone::Good => "✓ ",
                Tone::Bad => "× ",
                Tone::Warn => "? ",
                _ => "",
            };
            for (at, part) in wrap(&spoken(text), w - 6).iter().enumerate() {
                let line = if at == 0 { format!("{mark}{part}") } else { pad("", columns(mark)) + part };
                out.push(format!("  {}", look.tone(*tone, &line)));
            }
            out.push(String::new());
        }
        // The terminal wraps it. A line break of ours would end up in what people copy.
        Block::Command(text) => out.push(format!("  {}", look.tone(Tone::Strong, &flat(text)))),
        Block::Output(text) => {
            out.push(String::new());
            for line in text.lines() {
                let text = line.trim_start();
                let indent = 4 + (line.len() - text.len()).min(w / 4);
                let parts = wrap(text, w.saturating_sub(indent + 2));
                out.extend(parts.iter().map(|part| " ".repeat(indent) + &look.tone(Tone::Quiet, part)));
            }
            out.push(String::new());
        }
        Block::Fact(name, tone, text) => {
            let text = spoken(text);
            if w < 56 {
                let text = if name.is_empty() { text } else { format!("{name} · {text}") };
                return prose(out, look, w, 2, *tone, &text);
            }
            let column = (columns(name) + 2).max(15);
            // A path in one piece can be copied. The terminal wraps it.
            if text.contains(['/', '\\']) && !text.contains(' ') {
                let name = look.tone(Tone::Quiet, &pad(name, column));
                return out.push(format!("  {name}{}", look.tone(*tone, &text)));
            }
            for (at, part) in wrap(&text, w - column - 4).iter().enumerate() {
                let name = pad(if at == 0 { name } else { "" }, column);
                out.push(format!("  {}{}", look.tone(Tone::Quiet, &name), look.tone(*tone, part)));
            }
        }
        Block::Problem(problem) => problem_lines(out, problem, look, w),
        Block::Code(lines) => code(out, lines, look, w),
        Block::Table(table) => table_lines(out, table, look, w),
    }
}

fn problem_lines(out: &mut Vec<String>, p: &Problem, look: Look, w: usize) {
    let bar = if w < 60 { String::new() } else { look.bar(p.share, 12, Ink::Brand) + "  " };
    let left = if w < 60 { 14 } else { 28 };
    out.push(String::new());
    out.push(format!(
        "  {}  {bar}{}  {}",
        look.paint(Ink::Brand, &format!("{:>2}", p.number)),
        look.tone(Tone::Strong, &format!("{:>6}", percent_1(p.share))),
        look.tone(Tone::Quiet, &clip(&p.cost, w.saturating_sub(left + 2)))
    ));
    prose(out, look, w, 6, Tone::Plain, &p.title);
    prose(out, look, w, 6, Tone::Quiet, &p.place);
    code(out, &p.code, look, w);
    if !p.attempt.is_empty() {
        prose(out, look, w, 6, Tone::Good, &format!("Try: {}", p.attempt));
    }
}

fn code(out: &mut Vec<String>, lines: &[crate::find::cause::HotLine], look: Look, w: usize) {
    let digits = lines.iter().map(|line| line.line.to_string().len()).max().unwrap_or(0);
    for line in lines {
        out.push(format!(
            "     {:>6}  {}  {}",
            percent_1(line.share),
            look.tone(Tone::Quiet, &format!("{:>digits$}", line.line)),
            clip(&written(line), w.saturating_sub(digits + 17))
        ));
    }
}

fn table_lines(out: &mut Vec<String>, table: &Table, look: Look, w: usize) {
    let count = table.rows.iter().map(|row| row.cells.len()).chain([table.head.len()]).max().unwrap_or(0);
    let shares = table.rows.iter().any(|row| row.share.is_some());
    let mut room = w.saturating_sub(4 + if shares { 9 } else { 0 });
    // Every column gets what it needs. The widest gives way when the line is too short.
    let widest = |at: usize| {
        let cells = table.rows.iter().filter_map(|row| row.cells.get(at)).map(|cell| columns(&spoken(cell)));
        cells.chain(table.head.get(at).map(|head| columns(head))).max().unwrap_or(0)
    };
    let mut widths: Vec<usize> = (0..count).map(widest).collect();
    room = room.saturating_sub(count.saturating_sub(1) * 3);
    while widths.iter().sum::<usize>() > room {
        let Some(largest) = widths.iter_mut().max().filter(|width| **width > 6) else { break };
        *largest -= 1;
    }
    let line = |cells: &[String]| {
        let cells = cells.iter().zip(&widths).map(|(cell, width)| pad(&spoken(cell), *width));
        cells.collect::<Vec<_>>().join("   ").trim_end().to_string()
    };
    // The last column has room below it: a long text there goes on in the next line instead of being cut.
    let before = widths.split_last().map_or(0, |(_, before)| before.iter().map(|width| width + 3).sum::<usize>());
    if !table.head.is_empty() {
        let head: Vec<String> = table.head.iter().map(|head| (*head).to_string()).collect();
        out.push(format!("  {}{}", if shares { "         " } else { "" }, look.tone(Tone::Quiet, &line(&head))));
    }
    for Row { tone, share, cells } in &table.rows {
        let share = match share {
            Some(share) => format!("{:>6}   ", percent_1(*share)),
            None if shares => " ".repeat(9),
            None => String::new(),
        };
        let last = cells.get(count.saturating_sub(1)).filter(|_| count > 1);
        let parts = last.map(|cell| wrap(&spoken(cell), widths[count - 1])).unwrap_or_default();
        let mut cells = cells.clone();
        if let (Some(first), Some(cell)) = (parts.first(), cells.last_mut()) {
            cell.clone_from(first);
        }
        out.push(format!("  {share}{}", look.tone(*tone, &line(&cells))));
        let left = " ".repeat(2 + before + if shares { 9 } else { 0 });
        out.extend(parts.iter().skip(1).map(|part| format!("{left}{}", look.tone(*tone, part))));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BARE: Look = Look { colors: false, light: false, moves: false };

    #[test]
    fn text_fits_its_room() {
        assert_eq!(clip("abcdef", 4), "abc…");
        assert_eq!(clip("日本語です", 5), "日本…");
        assert_eq!(columns("e\u{301}x"), 2);
        assert_eq!(wrap("one two three", 7), ["one two", "three"]);
        assert_eq!(wrap("src/very/long/path.py", 12), ["src/very/", "long/path.py"]);
        assert_eq!(BARE.bar(0.5, 4, Ink::Brand), "██░░");
        assert_eq!(columns(&BARE.bar(0.001, 4, Ink::Brand)), 4);
    }

    #[test]
    fn a_long_last_column_goes_on_below() {
        let mut page = Page::new("");
        page.rows([Row::new(["Go", "go", "one two three four five six seven"])]);
        let drawn = draw(&page, BARE, 32);
        assert!(drawn.contains("Go   go   one two three four\n            five six"), "{drawn}");
        assert!(!drawn.contains('…'));
    }

    #[test]
    fn what_a_program_printed_keeps_its_lines() {
        let mut page = Page::new("");
        page.output("Traceback:\n  File \"a.py\", line 4\nTypeError: no\n", false);
        assert!(draw(&page, BARE, 80).contains("    Traceback:\n      File \"a.py\", line 4\n    TypeError: no\n"));
        page.output(&"x\n".repeat(40), false);
        assert!(draw(&page, BARE, 80).contains("25 lines before this"));
    }

    #[test]
    fn no_line_is_wider_than_the_page() {
        let mut page = Page::new("Find  /  a-project-with-a-rather-long-name-for-its-folder");
        page.head_of("What was compared", "everything there is to say about it, and then some more");
        page.fact("A name", "words ".repeat(40));
        page.table(&["One", "Two"], [Row::part(0.25, ["x".repeat(90), "y".repeat(90)])]);
        page.blocks.push(Block::Problem(Problem {
            number: 1,
            share: 0.5,
            cost: "1.00 s · Slow computing".into(),
            title: "`load` reads the same file again and again and again".into(),
            place: "src/a/b/c/d/e/f/g/h/i/j/k/l/m/n.py:10".into(),
            ..Problem::default()
        }));
        for w in [28, 60, 104] {
            for line in draw(&page, BARE, w).lines() {
                assert!(columns(line) <= w, "{w}: {line}");
            }
        }
    }
}
