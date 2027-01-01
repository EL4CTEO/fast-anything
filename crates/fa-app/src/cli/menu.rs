//! The menu's own widgets: a list to choose from, a yes or no, and a line of text. What a key does and what
//! the screen then shows are pure, and only the lines of the widget are drawn again.

use std::io::Write as _;

use anyhow::Result;

use crate::problems::Problem;
use crate::show::page::Tone;
use crate::show::terminal::{Ink, Look, clip, columns, height, look, pad, width, wrap};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    Delete,
    Enter,
    Escape,
    Backspace,
    /// Ctrl+U
    Clear,
    /// Ctrl+C, Ctrl+D or the end of the input.
    Stop,
    Char(char),
}

/// What arrived at once: one key, or many when text was pasted.
pub fn keys(text: &str) -> Vec<Key> {
    if text.is_empty() {
        return vec![Key::Stop];
    }
    let mut chars = text.chars().peekable();
    let mut out = Vec::new();
    while let Some(c) = chars.next() {
        out.push(match c {
            '\x1b' if chars.peek().is_some_and(|next| matches!(next, '[' | 'O')) => {
                chars.next();
                let mut number = String::new();
                while let Some(digit) = chars.next_if(|c| c.is_ascii_digit() || *c == ';') {
                    number.push(digit);
                }
                match (chars.next(), number.split(';').next().unwrap_or_default()) {
                    (Some('A'), _) => Key::Up,
                    (Some('B'), _) => Key::Down,
                    (Some('C'), _) => Key::Right,
                    (Some('D'), _) => Key::Left,
                    (Some('H'), _) | (Some('~'), "1" | "7") => Key::Home,
                    (Some('F'), _) | (Some('~'), "4" | "8") => Key::End,
                    (Some('~'), "3") => Key::Delete,
                    (Some('~'), "5") => Key::PageUp,
                    (Some('~'), "6") => Key::PageDown,
                    _ => continue,
                }
            }
            '\x1b' => Key::Escape,
            '\r' | '\n' => {
                chars.next_if(|next| c == '\r' && *next == '\n');
                Key::Enter
            }
            '\x7f' | '\x08' => Key::Backspace,
            '\x15' => Key::Clear,
            '\x03' | '\x04' => Key::Stop,
            '\t' => Key::Char(' '),
            c if c.is_control() => continue,
            c => Key::Char(c),
        });
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Stay,
    Done,
    Back,
    Stop,
}

#[derive(Debug, Clone, Default)]
pub struct Item {
    pub label: String,
    pub hint: String,
    /// Words that find it in a search, besides the ones shown.
    pub words: String,
}

impl Item {
    pub fn new(label: impl Into<String>, hint: impl Into<String>) -> Item {
        Item { label: label.into(), hint: hint.into(), words: String::new() }
    }
}

/// A list with a cursor. `/` searches it, and also what is only found by searching.
#[derive(Debug)]
pub struct List {
    title: String,
    items: Vec<Item>,
    listed: usize,
    search: Option<String>,
    pub cursor: usize,
    /// The items that are shown, by their place in `items`.
    pub visible: Vec<usize>,
}

impl List {
    pub fn new(title: impl Into<String>, mut items: Vec<Item>, extra: Vec<Item>) -> List {
        let listed = items.len();
        items.extend(extra);
        List { title: title.into(), items, listed, search: None, cursor: 0, visible: (0..listed).collect() }
    }

    fn find(&mut self, search: Option<String>) {
        let text = search.as_deref().unwrap_or_default().to_lowercase();
        let words: Vec<&str> = text.split_whitespace().collect();
        let matches = |at: &usize| {
            let item = &self.items[*at];
            let all = format!("{} {} {}", item.label, item.hint, item.words).to_lowercase();
            words.iter().all(|word| all.contains(word))
        };
        let end = if words.is_empty() { self.listed } else { self.items.len() };
        self.visible = (0..end).filter(matches).collect();
        self.search = search;
        self.cursor = 0;
    }

    pub fn chosen(&self) -> Option<usize> {
        self.visible.get(self.cursor).copied()
    }

    /// `page` is how far Page Up and Page Down jump.
    pub fn key(&mut self, key: Key, page: usize) -> Step {
        let count = self.visible.len();
        let last = count.saturating_sub(1);
        let searching = self.search.is_some();
        match key {
            Key::Stop => return Step::Stop,
            Key::Escape if searching => self.find(None),
            Key::Escape => return Step::Back,
            Key::Enter if count > 0 => return Step::Done,
            Key::Up => self.cursor = if self.cursor == 0 { last } else { self.cursor - 1 },
            Key::Down => self.cursor = if self.cursor >= last { 0 } else { self.cursor + 1 },
            Key::Char('k') if !searching => return self.key(Key::Up, page),
            Key::Char('j') if !searching => return self.key(Key::Down, page),
            Key::Home => self.cursor = 0,
            Key::End => self.cursor = last,
            Key::PageUp => self.cursor = self.cursor.saturating_sub(page),
            Key::PageDown => self.cursor = (self.cursor + page).min(last),
            Key::Char('/') if !searching => self.find(Some(String::new())),
            Key::Char(digit @ '1'..='9') if !searching => {
                let at = digit as usize - '1' as usize;
                if at < count {
                    self.cursor = at;
                }
            }
            Key::Char(c) if searching => {
                let mut text = self.search.clone().unwrap_or_default();
                text.push(c);
                self.find(Some(text));
            }
            Key::Backspace if searching => {
                let mut text = self.search.clone().unwrap_or_default();
                text.pop();
                self.find(Some(text));
            }
            Key::Clear if searching => self.find(Some(String::new())),
            _ => {}
        }
        Step::Stay
    }

    /// The lines for a terminal of `w` columns with `rows` to use, and how many items they show.
    pub fn frame(&self, look: Look, w: usize, rows: usize) -> (Vec<String>, usize) {
        let w = w.clamp(12, 88);
        let count = self.visible.len();
        let at = if count == 0 { "0 matches".into() } else { format!("{} / {count}", self.cursor + 1) };
        let title = match &self.search {
            Some(text) => format!("/ {}▏", if text.is_empty() { "Search" } else { text }),
            None => self.title.clone(),
        };
        let room = w.saturating_sub(columns(&at) + 5);
        let title = look.tone(Tone::Strong, &pad(&title, room));
        let mut lines = vec![format!("  {title}  {}", look.tone(Tone::Quiet, &at))];
        if rows >= 8 {
            lines.push(format!("  {}", look.paint(Ink::Rule, &"─".repeat(w - 3))));
        }
        let narrow = w < 57;
        // The hint of the chosen item goes below the list when there is no column for it.
        let below = usize::from(narrow && rows >= 8);
        let limit = rows.saturating_sub(lines.len() + below + 1 + usize::from(rows >= 11)).clamp(1, 12);
        let start = self.cursor.saturating_sub(limit / 2).min(count.saturating_sub(limit));
        let page = &self.visible[start..count.min(start + limit)];
        let digits = count.max(9).to_string().len();
        let body = w - 6 - digits;
        let labels = page.iter().map(|i| columns(&self.items[*i].label)).max().unwrap_or(0);
        let split = labels.max(22).min(body * 3 / 5);
        for (n, item) in page.iter().enumerate().map(|(n, i)| (n + start, &self.items[*i])) {
            let number = format!("{:>digits$}", n + 1);
            let (label, hint) = match narrow || item.hint.is_empty() {
                true => (clip(&item.label, body), String::new()),
                false => (pad(&item.label, split), format!("  {}", clip(&item.hint, body - split - 2))),
            };
            lines.push(if n == self.cursor {
                let row = pad(&format!("{label}{hint}"), body);
                format!(" {}", look.paint(Ink::Chosen, &format!("› {number}  {row} ")))
            } else {
                let number = look.tone(Tone::Quiet, &number);
                format!("   {number}  {}{}", look.tone(Tone::Plain, &label), look.tone(Tone::Quiet, &hint))
            });
        }
        if count == 0 {
            lines.push(format!("  {}", look.tone(Tone::Warn, &clip("No matches. Press Esc.", w - 2))));
        }
        if below == 1 {
            let hint = self.chosen().map(|at| &self.items[at]).map_or(String::new(), |item| {
                let full = if columns(&item.label) > body { item.label.as_str() } else { "" };
                [full, &item.hint].into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" · ")
            });
            lines.push(format!("  {}", look.tone(Tone::Quiet, &clip(&hint, w - 3))));
        }
        if rows >= 11 {
            lines.push(String::new());
        }
        let help: &[&str] = match self.search {
            None => &[
                "↑↓ Move   1-9 Jump   Enter Choose   / Search   Esc Back",
                "↑↓  ↵ Pick  / Find  Esc Back",
                "↑↓ ↵ / Esc",
            ],
            Some(_) => &["↑↓ Move   Enter Choose   Esc Clear search", "↵ Pick   Esc Clear", "↵ Esc"],
        };
        let help = help.iter().find(|text| columns(text) <= w - 3).unwrap_or(&"Esc");
        lines.push(format!("  {}", look.tone(Tone::Quiet, help)));
        (lines, limit)
    }
}

/// One line of text being written.
#[derive(Debug, Default)]
pub struct Field {
    text: Vec<char>,
    at: usize,
}

impl Field {
    pub fn text(&self) -> String {
        self.text.iter().collect::<String>().trim().to_string()
    }

    pub fn key(&mut self, key: Key) -> Step {
        match key {
            Key::Stop => return Step::Stop,
            Key::Escape => return Step::Back,
            Key::Enter => return Step::Done,
            Key::Char(c) if self.text.len() < 4000 => {
                self.text.insert(self.at, c);
                self.at += 1;
            }
            Key::Backspace if self.at > 0 => {
                self.at -= 1;
                self.text.remove(self.at);
            }
            Key::Delete if self.at < self.text.len() => {
                self.text.remove(self.at);
            }
            Key::Left => self.at = self.at.saturating_sub(1),
            Key::Right => self.at = (self.at + 1).min(self.text.len()),
            Key::Home => self.at = 0,
            Key::End => self.at = self.text.len(),
            Key::Clear => (self.text, self.at) = (Vec::new(), 0),
            _ => {}
        }
        Step::Stay
    }

    /// The line with its cursor. A long text moves so that the cursor stays in sight.
    pub fn line(&self, look: Look, w: usize) -> String {
        let room = w.saturating_sub(6).max(4);
        let mut start = 0;
        while columns(&self.text[start..self.at].iter().collect::<String>()) >= room {
            start += 1;
        }
        let before: String = self.text[start..self.at].iter().collect();
        let under = self.text.get(self.at).copied().unwrap_or(' ').to_string();
        let after: String = self.text.iter().skip(self.at + 1).collect();
        let left = room.saturating_sub(columns(&before) + columns(&under));
        let after = if left == 0 { String::new() } else { clip(&after, left) };
        format!("  {} {before}\x1b[7m{under}\x1b[0m{after}", look.paint(Ink::Brand, "›"))
    }
}

/// The lines of one widget on the screen. They leave with it.
#[derive(Debug, Default)]
struct Screen {
    drawn: Vec<usize>,
}

fn print(text: &str) {
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(text.as_bytes()).and_then(|()| out.flush());
}

impl Screen {
    /// Back to the first line of what was drawn, also when a narrower window has wrapped it.
    fn erase(&self) -> String {
        if self.drawn.is_empty() {
            return String::new();
        }
        let w = fa_sys::term::size().map_or(92, |(columns, _)| columns);
        let rows: usize = self.drawn.iter().map(|used| used.div_ceil(w).max(1)).sum();
        let up = rows.min(height()) - 1;
        let up = if up > 0 { format!("\x1b[{up}A") } else { String::new() };
        format!("\r{up}\x1b[J")
    }

    fn draw(&mut self, lines: &[String]) {
        print(&format!("{}\x1b[?25l{}", self.erase(), lines.join("\n")));
        // Colors take no columns.
        let plain = |line: &String| columns(&line.split('\x1b').enumerate().map(uncolored).collect::<String>());
        self.drawn = lines.iter().map(plain).collect();
    }
}

/// A piece that followed an escape, without the rest of the color code.
fn uncolored((at, piece): (usize, &str)) -> &str {
    if at == 0 { piece } else { piece.split_once('m').map_or("", |(_, text)| text) }
}

impl Drop for Screen {
    fn drop(&mut self) {
        print(&format!("{}\x1b[?25h", self.erase()));
    }
}

pub fn stopped() -> anyhow::Error {
    Problem::error("cancelled", "Stopped.", "")
}

/// Draws, waits for keys and passes them on until one of them ends it.
fn interact<T>(
    state: &mut T,
    draw: impl Fn(&T) -> Vec<String>,
    mut key: impl FnMut(&mut T, Key) -> Step,
) -> Result<bool> {
    let mut input = fa_sys::term::Keys::start()?;
    let mut screen = Screen::default();
    loop {
        screen.draw(&draw(state));
        for pressed in keys(&input.read()?) {
            match key(state, pressed) {
                Step::Stay => {}
                Step::Done => return Ok(true),
                Step::Back => return Ok(false),
                Step::Stop => return Err(stopped()),
            }
        }
    }
}

/// Which of the items, counted over `items` and then `extra`. Nothing when the person goes back.
/// The notes stay above the list and leave with it.
pub fn choose(title: &str, items: Vec<Item>, extra: Vec<Item>, notes: &[String]) -> Result<Option<usize>> {
    let mut list = List::new(title, items, extra);
    // Notes that would push the list off the screen are printed once, whole.
    let notes = if notes.len() + 9 <= height() {
        notes
    } else {
        print(&format!("{}\n", notes.join("\n")));
        &[]
    };
    let page = std::cell::Cell::new(1);
    let done = interact(
        &mut list,
        |list| {
            let (lines, limit) = list.frame(look(), width(), height().saturating_sub(notes.len() + 1).max(4));
            page.set(limit);
            notes.iter().map(|note| clip_colored(note)).chain(lines).collect()
        },
        |list, key| list.key(key, page.get()),
    )?;
    Ok(if done { list.chosen() } else { None })
}

/// Notes are made to fit; a window that became narrower cuts them.
fn clip_colored(line: &str) -> String {
    let plain: String = line.split('\x1b').enumerate().map(uncolored).collect();
    if columns(&plain) <= width() { line.to_string() } else { clip(&plain, width()) }
}

pub fn confirm(question: &str, yes_first: bool, notes: &[String]) -> Result<Option<bool>> {
    let mut items = vec![Item::new("Yes", ""), Item::new("No", "")];
    if !yes_first {
        items.reverse();
    }
    Ok(choose(question, items, Vec::new(), notes)?.map(|at| (at == 0) == yes_first))
}

/// Asks for a line of text. `check` says what is wrong with it. Nothing when the person goes back.
pub fn ask(
    question: &str,
    hint: &str,
    default: &str,
    check: impl Fn(&str) -> Option<String>,
) -> Result<Option<String>> {
    let hint = if default.is_empty() { hint.to_string() } else { format!("Enter for {default}") };
    let mut state = (Field::default(), String::new(), String::new());
    let done = interact(
        &mut state,
        |(field, warning, _)| {
            let (look, w) = (look(), width());
            let part = |tone, text: &str| {
                wrap(text, w - 4).into_iter().map(move |line| format!("  {}", look.tone(tone, &line)))
            };
            let mut lines: Vec<String> = part(Tone::Strong, question).chain(part(Tone::Quiet, &hint)).collect();
            lines.push(field.line(look, w));
            lines.extend(part(Tone::Warn, warning));
            lines.truncate(height().max(2) - 1);
            lines
        },
        |(field, warning, answer), key| {
            let step = field.key(key);
            if step != Step::Done {
                if step == Step::Stay {
                    warning.clear();
                }
                return step;
            }
            *answer = if field.text().is_empty() { default.to_string() } else { field.text() };
            if answer.is_empty() {
                return Step::Back;
            }
            match check(answer) {
                Some(wrong) => {
                    *warning = wrong;
                    Step::Stay
                }
                None => Step::Done,
            }
        },
    )?;
    Ok(done.then_some(state.2))
}

#[cfg(test)]
mod tests {
    use super::*;

    const BARE: Look = Look { colors: false, light: false, moves: true };

    fn list() -> List {
        let items = (1..=20).map(|n| Item::new(format!("Entry number {n} with a long name"), "what it is for"));
        List::new("What would you like to do with it?", items.collect(), vec![Item::new("Doctor", "Check")])
    }

    fn press(list: &mut List, text: &str) -> Vec<Step> {
        keys(text).into_iter().map(|key| list.key(key, 5)).collect()
    }

    #[test]
    fn keys_are_read_as_terminals_send_them() {
        assert_eq!(
            keys("\x1b[A\x1bOB\x1b[5~\x1b[3~\x1b[1;5C"),
            [Key::Up, Key::Down, Key::PageUp, Key::Delete, Key::Right]
        );
        assert_eq!(keys("\x1b"), [Key::Escape]);
        assert_eq!(keys("a\r\n\x7f\x03"), [Key::Char('a'), Key::Enter, Key::Backspace, Key::Stop]);
        assert_eq!(keys(""), [Key::Stop]);
    }

    #[test]
    fn a_list_moves_searches_and_goes_back() {
        let mut list = list();
        press(&mut list, "\x1b[A");
        assert_eq!(list.chosen(), Some(19));
        press(&mut list, "3");
        assert_eq!(list.chosen(), Some(2));
        press(&mut list, "\x1b[6~");
        assert_eq!(list.chosen(), Some(7));
        press(&mut list, "/doctor");
        assert_eq!((list.chosen(), list.visible.len()), (Some(20), 1));
        assert_eq!(press(&mut list, "\x1b"), [Step::Stay]);
        assert_eq!(list.visible.len(), 20);
        assert_eq!(press(&mut list, "\x1b"), [Step::Back]);
        press(&mut list, "/zzz");
        assert_eq!((press(&mut list, "\r"), list.chosen()), (vec![Step::Stay], None));
    }

    #[test]
    fn a_frame_fits_every_terminal() {
        let mut list = list();
        press(&mut list, "\x1b[F");
        for (w, rows) in [(28, 10), (60, 20), (120, 40), (28, 4)] {
            for search in [false, true] {
                let (lines, limit) = list.frame(BARE, w - 2, rows - 1);
                assert!(lines.len() < rows.max(5), "{w}x{rows}: {}", lines.len());
                assert!(lines.iter().all(|line| columns(line) < w), "{w}x{rows}: {lines:#?}");
                assert!(lines.iter().any(|line| line.contains('›')) && limit >= 1);
                press(&mut list, if search { "\x1b\x1b[F" } else { "/entry" });
            }
        }
        let wide = list.frame(BARE, 100, 30).0.join("\n");
        assert!(wide.contains("/ 20") && wide.contains("what it is for") && wide.contains("Esc"), "{wide}");
    }

    #[test]
    fn a_line_is_edited_and_stays_in_sight() {
        let mut field = Field::default();
        for key in keys("node bnch.js\x1b[D\x1b[D\x1b[D\x1b[D\x1b[D\x1b[De\x1b[F!\x7f") {
            assert_eq!(field.key(key), Step::Stay);
        }
        assert_eq!(field.text(), "node bench.js");
        for key in keys(&"x".repeat(200)) {
            field.key(key);
        }
        for w in [28, 60, 120] {
            let line = field.line(BARE, w);
            let plain: String = line.split('\x1b').enumerate().map(uncolored).collect();
            assert!(columns(&plain) < w && line.contains("x\x1b[7m "), "{w}: {line}");
        }
        assert_eq!(field.key(Key::Enter), Step::Done);
    }
}
