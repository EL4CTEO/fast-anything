//! What is happening now, on the last lines of the terminal.

use std::io::{IsTerminal as _, Write as _};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::cli::options::Options;
use crate::show::page::Tone;
use crate::show::terminal::{Ink, Look, clip, columns, height, look, width};
use crate::words::sentence;

/// What a command is about to do, in a few words.
pub fn job(command: &str, options: &Options) -> &'static str {
    let any = |keys: &[&str]| keys.iter().any(|key| options.0.contains_key(*key));
    match command {
        "find" if any(&["leaks"]) => "Check whether memory keeps growing",
        "find" if any(&["sizes"]) => "Measure what grows with the input",
        "find" if any(&["resources"]) => "Measure memory, CPU, disk and GPU",
        "find" if any(&["scenario"]) => "Measure the local service",
        "find" => "Find what is slow",
        "explain" => "Explain a problem",
        "compare" if any(&["findCommit"]) => "Find the commit that slowed it",
        "compare" => "Compare two versions",
        "check" if any(&["noise"]) => "Measure how steady this computer is",
        "check" if any(&["plan", "only", "dryRun"]) => "Run the project checks",
        "check" if any(crate::cli::options::LIMITS) => "Check the limits",
        "check" => "Check your edit",
        "report" => "Write the report",
        "doctor" => "Look for the installed programs",
        _ => "Read the saved runs",
    }
}

/// `3/12` or `3 of 12` in a message.
fn counter(message: &str) -> Option<(u32, u32)> {
    let words: Vec<&str> = message.split_whitespace().collect();
    let number = |word: &str| word.trim_matches(|c: char| !c.is_ascii_digit()).parse::<u32>().ok();
    let pair = |a: &str, b: &str| Some((number(a)?, number(b)?)).filter(|(at, of)| *of > 1 && at <= of);
    let joined = words.iter().find_map(|word| word.split_once('/').and_then(|(a, b)| pair(a, b)));
    joined.or_else(|| words.windows(3).find_map(|w| if w[1] == "of" { pair(w[0], w[2]) } else { None }))
}

fn elapsed(time: Duration) -> String {
    match time.as_secs() {
        ..60 => format!("{:.1}s", time.as_secs_f64()),
        seconds => format!("{}m {:02}s", seconds / 60, seconds % 60),
    }
}

fn lines(look: Look, w: usize, job: &str, message: &str, time: Duration, tick: usize) -> Vec<String> {
    let spin = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"][tick % 10];
    let time = elapsed(time);
    let quiet = |text: &str| look.tone(Tone::Quiet, text);
    if w < 50 {
        let room = w.saturating_sub(time.len() + 7);
        return vec![format!("  {} {}  {}", look.paint(Ink::Brand, spin), clip(message, room), quiet(&time))];
    }
    let tip = format!("{time}   ·   Ctrl+C Stop");
    let job = clip(job, w.saturating_sub(columns(&tip) + 8));
    let gap = " ".repeat(w.saturating_sub(columns(&job) + columns(&tip) + 6));
    let first = format!("  {} {}{gap}{}", look.paint(Ink::Brand, spin), look.tone(Tone::Strong, &job), quiet(&tip));
    let meter = match counter(message) {
        Some((at, of)) => look.bar(f64::from(at) / f64::from(of), (w / 5).min(18), Ink::Tone(Tone::Good)) + "  ",
        None => String::new(),
    };
    let room = w.saturating_sub(6 + if meter.is_empty() { 0 } else { (w / 5).min(18) + 2 });
    vec![first, format!("    {meter}{}", clip(message, room))]
}

#[derive(Debug)]
struct State {
    message: String,
    done: bool,
}

/// The moving lines. They leave the screen when it is dropped.
#[derive(Debug)]
pub struct Spinner {
    shared: Arc<(Mutex<State>, Condvar)>,
    painter: Option<std::thread::JoinHandle<()>>,
}

impl Spinner {
    pub fn start(job: &'static str) -> Spinner {
        let shared = Arc::new((Mutex::new(State { message: "Starting".into(), done: false }), Condvar::new()));
        let look = look();
        let painter = (look.moves && std::io::stderr().is_terminal()).then(|| {
            let shared = shared.clone();
            std::thread::spawn(move || paint(&shared, look, job))
        });
        Spinner { shared, painter }
    }

    pub fn update(&self, message: &str) {
        self.shared.0.lock().unwrap_or_else(PoisonError::into_inner).message = sentence(message);
    }
}

impl Drop for Spinner {
    fn drop(&mut self) {
        self.shared.0.lock().unwrap_or_else(PoisonError::into_inner).done = true;
        self.shared.1.notify_all();
        if let Some(painter) = self.painter.take() {
            let _ = painter.join();
        }
    }
}

fn paint(shared: &(Mutex<State>, Condvar), look: Look, job: &str) {
    let started = Instant::now();
    let mut rows = 0;
    let erase = |rows: usize| {
        if rows == 0 { String::new() } else { "\r\x1b[2K".to_string() + &"\x1b[1A\x1b[2K".repeat(rows - 1) }
    };
    let show = |text: &str| {
        let mut error = std::io::stderr().lock();
        let _ = error.write_all(text.as_bytes()).and_then(|()| error.flush());
    };
    let mut state = shared.0.lock().unwrap_or_else(PoisonError::into_inner);
    for tick in 0.. {
        if state.done {
            break;
        }
        let message = if fa_sys::proc::cancelled() { "Stopping and cleaning up".into() } else { state.message.clone() };
        // Nothing waits for the terminal while it is drawn.
        drop(state);
        let mut drawn = lines(look, width(), job, &message, started.elapsed(), tick);
        drawn.truncate(height().saturating_sub(1).max(1));
        show(&format!("{}{}{}", if rows == 0 { "\x1b[?25l" } else { "" }, erase(rows), drawn.join("\n")));
        rows = drawn.len();
        state = shared.0.lock().unwrap_or_else(PoisonError::into_inner);
        if !state.done {
            let waited = shared.1.wait_timeout(state, Duration::from_millis(110));
            state = waited.unwrap_or_else(PoisonError::into_inner).0;
        }
    }
    if rows > 0 {
        show(&format!("{}\x1b[?25h", erase(rows)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_step_shows_how_far_it_is() {
        assert_eq!(counter("measuring run 3/12 of the original"), Some((3, 12)));
        assert_eq!(counter("Version 2 of 5"), Some((2, 5)));
        assert_eq!(counter("copying src/a/b.py"), None);
        let look = Look { colors: false, light: false, moves: false };
        for w in [30, 60, 104] {
            for line in lines(look, w, "Find what is slow", "run 3/12", Duration::from_secs(75), 3) {
                assert!(columns(&line) <= w, "{line}");
            }
        }
    }
}
