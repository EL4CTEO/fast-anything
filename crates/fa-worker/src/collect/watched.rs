//! C, C++ and Blood on Linux and macOS: the program is built with its symbols and runs with `watch.c` loaded into it,
//! which looks at its stacks and times its waits.

use anyhow::{Context, Result};
use fa_profiles::{Piece, cut};
use std::collections::HashMap;

use super::Seen;

/// What the watcher wrote: how long the program ran, what it was seen doing, and the addresses it was at.
#[derive(Debug, Default)]
struct Written<'a> {
    length: i64,
    pieces: Vec<(Piece, Option<&'a str>, Vec<u64>)>,
    /// Whether an address is in the program itself, its address there, and the name of what is outside.
    places: HashMap<u64, (bool, u64, &'a str)>,
}

fn read(text: &str) -> Option<Written<'_>> {
    let mut out = Written::default();
    for line in text.lines() {
        let mut words = line.split(' ');
        let hex = |word: &str| u64::from_str_radix(word, 16).ok();
        match words.next()? {
            "t" => out.length = words.next()?.parse().ok()?,
            "s" => {
                let what = Some(words.next()?).filter(|what| *what != "-");
                let mut number = || words.next()?.parse::<i64>().ok();
                let (thread, start, length) = (number()?, number()?, number()?);
                let piece = Piece { thread, start, length, sampled: what.is_none() };
                out.pieces.push((piece, what, words.filter_map(hex).collect()));
            }
            "n" => {
                let address = hex(words.next()?)?;
                let own = words.next()? == "m";
                out.places.insert(address, (own, hex(words.next()?)?, words.next().unwrap_or("")));
            }
            _ => return None,
        }
    }
    out.pieces.sort_by_key(|(piece, ..)| piece.start);
    Some(out)
}

/// A frame as the symbols of the program tell it: its function, its file and its line.
type Frame = (String, Option<(String, u32)>);

/// Adds one run to `seen`. `symbol` finds the functions at an address of the program, innermost first where one
/// was built into another.
fn add(
    seen: &mut Seen,
    places: &mut HashMap<String, (String, u32)>,
    text: &str,
    symbol: impl Fn(u64) -> Vec<Frame>,
) -> Result<()> {
    let written = read(text).context("the watcher wrote an incomplete result")?;
    let mut known: HashMap<u64, Vec<Frame>> = HashMap::new();
    for (address, (own, at, name)) in &written.places {
        let named = || if name.is_empty() { Vec::new() } else { vec![((*name).to_owned(), None)] };
        let frames = if *own { Some(symbol(*at)).filter(|found| !found.is_empty()) } else { None };
        known.insert(*address, frames.unwrap_or_else(named));
    }
    // Outermost first, and what is waited for last.
    let stacks: Vec<Vec<Frame>> = written
        .pieces
        .iter()
        .map(|(_, what, at)| {
            let frames = at.iter().rev().filter_map(|address| known.get(address));
            let mut stack: Vec<Frame> = frames.flat_map(|frames| frames.iter().rev().cloned()).collect();
            stack.extend(what.map(|what| (what.to_owned(), None)));
            stack
        })
        .collect();
    for (name, place) in stacks.iter().flatten().filter_map(|(name, place)| Some((name, place.as_ref()?))) {
        places.entry(name.clone()).or_insert_with(|| place.clone());
    }
    let names = |stack: &[Frame]| stack.iter().map(|(name, _)| name.clone()).collect::<Vec<_>>();
    #[allow(clippy::cast_possible_truncation)] // a run is far shorter than that many microseconds
    let micros = |seconds: f64| (seconds * 1e6).round() as u64;
    let pieces: Vec<Piece> = written.pieces.iter().map(|(piece, ..)| *piece).collect();
    let (mut ran, mut waited, mut covered) = (HashMap::new(), HashMap::new(), 0.0);
    // What a wait lasted, however many threads were in it together.
    let mut asked: HashMap<usize, f64> = HashMap::new();
    let mut first: HashMap<&[Frame], usize> = HashMap::new();
    let same: Vec<usize> = stacks.iter().enumerate().map(|(i, s)| *first.entry(s.as_slice()).or_insert(i)).collect();
    for tick in cut(&pieces, written.length) {
        let mut at: Vec<usize> = tick.samples.iter().map(|(_, piece)| same[*piece]).collect();
        let busy: Vec<usize> = at.iter().copied().filter(|i| pieces[*i].sampled).collect();
        at.sort_unstable();
        at.dedup();
        if at.is_empty() {
            continue;
        }
        covered += tick.weight;
        for i in &at {
            *asked.entry(*i).or_default() += tick.weight;
        }
        // While one thread works, that the others wait costs nothing.
        let (into, those) = if busy.is_empty() { (&mut waited, &at) } else { (&mut ran, &busy) };
        for i in those {
            *into.entry(*i).or_insert(0.0) += tick.weight / those.len() as f64;
        }
    }
    for (into, from) in [(&mut seen.stacks, &ran), (&mut seen.waits, &waited)] {
        for (i, seconds) in from {
            *into.entry(names(&stacks[*i])).or_default() += micros(*seconds);
        }
    }
    *seen.waits.entry(Vec::new()).or_default() += micros((written.length as f64 * 1e-9 - covered).max(0.0));
    for (i, seconds) in ran.iter().chain(&waited) {
        let mut told = Vec::new();
        for (name, place) in &stacks[*i] {
            if let Some(place) = place.as_ref().filter(|_| !told.contains(&name)) {
                told.push(name);
                *seen.lines.entry(name.clone()).or_default().entry(place.clone()).or_default() += micros(*seconds);
            }
        }
    }
    for (i, seconds) in asked {
        *seen.asked.entry(stacks[i].clone()).or_default() += micros(seconds);
    }
    seen.samples += pieces.len() as u64;
    Ok(())
}

#[cfg(unix)]
pub use run::{profile, program, watch};

#[cfg(unix)]
mod run {
    use super::super::native;
    use super::*;
    use anyhow::ensure;
    use serde_json::{Value, json};
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    const WATCH: &str = include_str!("watch.c");
    /// Fewer looks than this cannot rank functions. A short program runs again until there are `GOOD`.
    const ENOUGH: u64 = 20;
    const GOOD: u64 = 300;
    const RUNS: u32 = 8;
    /// Seconds of running that are enough, whatever was seen.
    const LONG: f64 = 1.0;

    /// The watcher, built with the compiler of the program.
    fn watcher(compiler: &str, root: &Path, dir: &Path) -> Result<PathBuf> {
        let (source, library) = (dir.join("fa_watch.c"), dir.join("fa_watch.so"));
        std::fs::write(&source, WATCH)?;
        let run = fa_sys::proc::Command::new(compiler, root)
            .args(["-x", "c", "-std=gnu11", "-w", "-O2", "-fPIC", "-shared", "-fno-omit-frame-pointer", "-o"])
            .arg(&library)
            .arg(&source)
            .args(["-lpthread", "-ldl"])
            .timeout(Duration::from_secs(60))
            .run()?;
        ensure!(run.success(), "the watcher did not compile. {}", run.failure_summary(6));
        Ok(library)
    }

    fn symbols(program: &Path) -> Result<addr2line::Loader> {
        addr2line::Loader::new(program).map_err(|e| anyhow::anyhow!("reading the symbols: {e}"))
    }

    /// The program a workload starts, when it was built with its symbols.
    pub fn program(program: &str, folder: &Path) -> Option<PathBuf> {
        let path = folder.join(program);
        let text = std::fs::read(&path).ok()?;
        // On macOS they lie in the object files or beside the program, and are looked for when they are needed.
        let told = text.starts_with(b"\x7fELF") && text.windows(11).any(|w| w == b".debug_line");
        (told || text.starts_with(&[0xcf, 0xfa, 0xed, 0xfe])).then_some(path)
    }

    fn frames(loader: &addr2line::Loader, address: u64) -> Vec<Frame> {
        let mut out = Vec::new();
        let Ok(mut found) = loader.find_frames(address) else { return out };
        while let Ok(Some(frame)) = found.next() {
            let Some(name) = frame.function.as_ref().and_then(|f| f.demangle().ok().map(|n| n.into_owned())) else {
                continue;
            };
            let place = frame.location.and_then(|l| Some((l.file?.to_owned(), l.line?)));
            out.push((name, place));
        }
        if out.is_empty()
            && let Some(name) = loader.find_symbol(address)
        {
            out.push((name.to_owned(), None));
        }
        out
    }

    /// What was seen, where each function is, and how long a run took.
    type Watched = (Seen, HashMap<String, (String, u32)>, f64);

    /// Runs `start` under the watcher until enough was seen. `built` is the program with its symbols, and `clean`
    /// puts the project back to where a run starts from.
    pub fn watch(
        start: fa_sys::proc::Command,
        built: &Path,
        compiler: &str,
        root: &Path,
        clean: impl Fn() -> Result<()>,
    ) -> Result<Watched> {
        let dir = tempfile::tempdir().context("a folder for the profile")?;
        let (library, out) = (watcher(compiler, root, dir.path())?, dir.path().join("watched"));
        let preload = if cfg!(target_os = "macos") { "DYLD_INSERT_LIBRARIES" } else { "LD_PRELOAD" };
        let start = start.env(preload, &library).env("FAST_ANYTHING_WATCH", &out);
        let loader = symbols(built)?;
        let (mut seen, mut places) = (Seen::default(), HashMap::new());
        let (mut runs, mut wall) = (0u32, 0.0);
        // A program that mostly waits is seen seldom, however long it runs.
        while runs == 0 || (seen.samples < GOOD && runs < RUNS && wall < LONG) {
            clean()?;
            let run = start.run()?;
            ensure!(run.success(), "the profiling run failed. {}", run.failure_summary(6));
            let text = std::fs::read_to_string(&out).context("the watcher wrote no result")?;
            std::fs::remove_file(&out).ok();
            add(&mut seen, &mut places, &text, |address| frames(&loader, address))?;
            wall += run.sample.wall_s;
            runs += 1;
        }
        ensure!(
            seen.samples >= ENOUGH || wall >= LONG,
            "only {} looks at the stack, too few to tell functions apart. Give the workload more to do",
            seen.samples
        );
        Ok((seen, places, wall / f64::from(runs)))
    }

    pub fn profile(
        start: fa_sys::proc::Command,
        built: &Path,
        compiler: &str,
        root: &Path,
        measured: f64,
        clean: impl Fn() -> Result<()>,
    ) -> Result<Value> {
        let (seen, places, took) = watch(start, built, compiler, root, clean)?;
        let mut answer = native::answer(&seen, &places, root, took);
        if let (Some(note), Some(notes)) = (native::shorter(took, measured), answer["notes"].as_array_mut()) {
            notes.push(json!(note));
        }
        Ok(answer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_watched_run_becomes_stacks_and_waits() {
        // one thread computes for 20 ms, then two wait for a lock for 30 ms while a third sleeps
        let mut text = String::from("t 50000000 0\n");
        for at in 0..10 {
            text += &format!("s - 1 {} 0 a1 b1\n", at * 2_000_000);
        }
        text += "s nanosleep 1 20000000 30000000 a2 b2\ns pthread_mutex_lock 2 20000000 30000000 a3\n";
        text += "s pthread_mutex_lock 3 20000000 30000000 a3\nn a1 m 1 \nn a2 m 2 \nn a3 m 3 \nn b1 m 9 \nn b2 m 9 \n";
        let symbol = |at: u64| {
            let (name, line) = match at {
                1 => ("work", 4),
                2 => ("hold", 9),
                3 => ("hold", 8),
                _ => ("main", 20),
            };
            vec![(name.to_owned(), Some(("/p/a.c".to_owned(), line)))]
        };
        let (mut seen, mut places) = (Seen::default(), HashMap::new());
        add(&mut seen, &mut places, &text, symbol).unwrap();
        let path = |names: &[&str]| names.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>();
        assert_eq!(seen.stacks[&path(&["main", "work"])], 20_000);
        assert_eq!(seen.waits[&path(&["main", "hold", "nanosleep"])], 15_000);
        assert_eq!(seen.waits[&path(&["hold", "pthread_mutex_lock"])], 15_000);
        assert_eq!(seen.waits[&path(&[])], 0);
        let lock = seen.asked.iter().find(|(stack, _)| stack.last().unwrap().0 == "pthread_mutex_lock").unwrap();
        assert_eq!((lock.0[0].1.as_ref().unwrap().1, *lock.1), (8, 30_000));
        assert_eq!(places["main"], ("/p/a.c".to_owned(), 20));
        assert!(add(&mut seen, &mut places, "what", symbol).is_err());
    }

    /// The whole way: a real program, its symbols, its waits and its work.
    #[cfg(unix)]
    #[test]
    fn a_real_program_tells_its_work_its_lock_and_its_pause() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let source = r#"#include <pthread.h>
#include <unistd.h>
static pthread_mutex_t gate = PTHREAD_MUTEX_INITIALIZER;
__attribute__((noinline)) static void row(void) {
    pthread_mutex_lock(&gate);
    usleep(20000);
    pthread_mutex_unlock(&gate);
}
static void *work(void *arg) {
    for (int i = 0; i < 5; i++) row();
    return arg;
}
__attribute__((noinline)) static unsigned mix(unsigned n) {
    volatile unsigned x = 1;
    for (unsigned i = 0; i < n; i++) x = x * 31 + i;
    return x;
}
int main(void) {
    pthread_t all[4];
    for (int i = 0; i < 4; i++) pthread_create(&all[i], 0, work, 0);
    for (int i = 0; i < 4; i++) pthread_join(all[i], 0);
    return mix(200000000) == 7;
}
"#;
        std::fs::write(root.join("a.c"), source).unwrap();
        let built = fa_sys::proc::Command::new("cc", &root).args(["-g", "-O1", "a.c", "-o", "app", "-pthread"]).run();
        assert!(built.unwrap().success());
        let app = program("./app", &root).unwrap();
        let start = fa_sys::proc::Command::new(&app, &root);
        let found = profile(start, &app, "cc", &root, 0.0, || Ok(())).unwrap();
        let waits: Vec<fa_profiles::Wait> = serde_json::from_value(found["waits"].clone()).unwrap();
        for (kind, line) in [(fa_profiles::WaitKind::Lock, 5), (fa_profiles::WaitKind::Sleep, 6)] {
            let wait = waits.iter().find(|wait| wait.kind == kind).unwrap();
            assert_eq!((wait.name.as_str(), wait.line), ("row", line), "{waits:?}");
            assert!(wait.seconds > 0.2, "{waits:?}");
        }
        let rows = found["functions"].as_array().unwrap();
        let mix = rows.iter().find(|row| row["name"] == "mix").unwrap();
        assert!(mix["self"].as_f64().unwrap() > 0.05, "{found}");
    }
}
