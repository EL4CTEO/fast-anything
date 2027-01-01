//! Why a function costs time, in words: the cause, what was seen, what to try and what to keep.
//!
//! Only measured facts and the code map go in. A pattern in the code is named as the cause only when the
//! profile does not rule its line out.

use std::sync::LazyLock;

use regex::Regex;
use serde::Serialize;

use crate::find::kinds::{self, is_wait};
use crate::find::languages::is_protected;
use crate::find::scan::{Facts, Hot, Issue, Level, Library, Pattern, Prefix, Scan, Site};
use crate::words::{count, list, percent, percent_1, plain};

/// A line of a function, the part of the run spent there or in the call it makes, and its text.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HotLine {
    pub line: u32,
    pub share: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub call: Option<String>,
    /// More than one call: the samples do not say which of them it was.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub calls: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub loop_depth: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Cause {
    pub kind: String,
    pub share: f64,
    pub evidence: Vec<String>,
    pub lines: Vec<HotLine>,
    pub attempt: String,
    pub keep: String,
}

/// The part of the run in a function and everything below it, on the scale of its lines.
fn whole(h: &Hot) -> f64 {
    let below = if h.own > 0.0 { h.share * (h.total / h.own).max(1.0) } else { h.share };
    let line = h.lines.as_deref().and_then(<[_]>::first).map_or(0.0, |(_, share)| *share);
    below.max(line)
}

/// Slow patterns of a function, the one that costs the most first. Where the profile knows the lines, a
/// pattern on a line that took next to nothing is left out: it is real, and it is not what is slow.
pub fn costly<'a>(h: &Hot, patterns: &'a [Pattern]) -> Vec<&'a Pattern> {
    let lines = h.lines.as_deref().unwrap_or_default();
    let mut found: Vec<&Pattern> = patterns.iter().collect();
    // A profile that places little of the time cannot rule a line out.
    if lines.is_empty() || lines.iter().map(|(_, share)| share).sum::<f64>() < whole(h) * 0.5 {
        return found;
    }
    let on = |at: u32| lines.iter().find(|(line, _)| *line == at).map_or(0.0, |(_, share)| *share);
    found.retain(|p| !kinds::on_its_line(&p.kind) || on(p.line) > 0.0);
    found.sort_by(|a, b| on(b.line).total_cmp(&on(a.line)));
    found
}

/// Whether the calls of a function are part of what the program does, so that leaving some out changes it.
fn calls_matter(scan: &Scan, h: &Hot) -> bool {
    (scan.level == Level::Replay && !scan.quick && !h.pure)
        || h.waits.as_ref().is_some_and(|waits| !waits.is_empty())
        || scan.facts(h).is_some_and(|facts| !facts.effects.is_empty() || !facts.io.is_empty())
        || scan.issues.iter().any(|issue| {
            (is_wait(&issue.kind) || (issue.kind == "repeated-call" && !issue.blockers.is_empty()))
                && issue.targets.iter().any(|t| h.symbol.same(t) || h.runtime.as_ref().is_some_and(|r| r.same(t)))
        })
}

fn reusable(scan: &Scan, h: &Hot) -> bool {
    h.pure && !scan.quick && !scan.output_changed() && !calls_matter(scan, h)
}

/// The worker's finding that says most about this function.
pub fn issue_for<'a>(scan: &'a Scan, h: &Hot) -> Option<&'a Issue> {
    let find = |wanted: &dyn Fn(&str) -> bool| {
        scan.issues.iter().find(|issue| wanted(&issue.kind) && issue.targets.iter().any(|t| t.same(&h.symbol)))
    };
    find(&is_wait)
        .or_else(|| find(&|kind| !matches!(kind, "hot-compute" | "repeated-call")))
        .or_else(|| find(&|kind| kind == "repeated-call" && h.distinct.is_some_and(|n| n > 0) && reusable(scan, h)))
        .or_else(|| find(&|kind| kind == "hot-compute"))
}

/// The part of the run in a function and in what it called outside the project. A Python function that only
/// calls built-ins has next to no time of its own, and still it is the one that asked for theirs.
pub fn charged_share(scan: &Scan, h: &Hot) -> f64 {
    let Some(charged) = h.charged.filter(|charged| *charged > h.own) else { return h.share };
    let known = |h: &&Hot| h.own > 0.0 && h.share > 0.0;
    if let Some(known) = Some(h).filter(known).or_else(|| scan.hot.iter().find(known)) {
        return (charged * known.share / known.own).max(h.share).min(1.0);
    }
    // Every sample can be in an external call. The clean run has a different clock than the profile.
    match scan.profile_seconds {
        Some(wall)
            if scan.level == Level::Replay && h.sampled == Some(true) && charged <= h.total && h.total <= wall =>
        {
            charged / wall
        }
        _ => h.share,
    }
}

/// What the function costs. Totals of a stack overlap, so the time below a function counts only where the
/// worker saw one region: when the samples are spread over many helpers, the algorithm around them is the
/// place to edit.
pub fn share_of(scan: &Scan, h: &Hot) -> f64 {
    let own = charged_share(scan, h);
    let Some(issue) = issue_for(scan, h) else { return own };
    if is_wait(&issue.kind) {
        return own.max(issue.share);
    }
    let region = issue.kind == "hot-compute"
        && h.sampled != Some(false)
        && issue.share >= 0.2
        && issue.share > h.share
        && h.total > h.own
        && issue.targets.len() == 1
        && !scan.hot.iter().any(|child| {
            !child.symbol.same(&h.symbol) && child.known && charged_share(scan, child) * 2.0 >= issue.share
        });
    if region { issue.share } else { own }
}

/// The functions of the project by what they cost, the most expensive first.
pub fn by_cost(scan: &Scan) -> Vec<&Hot> {
    let mut rows: Vec<(f64, &Hot)> = scan
        .hot
        .iter()
        .filter(|h| h.known && !h.symbol.name.starts_with(['<', '(']) && !is_protected(&h.symbol.file))
        .map(|h| (share_of(scan, h), h))
        .collect();
    let measured = |(share, h): &(f64, &Hot)| h.own > 0.0 || h.calls.is_some_and(|n| n > 0) || *share > 0.0;
    if rows.iter().any(measured) {
        rows.retain(measured);
    }
    rows.sort_by(|a, b| b.0.total_cmp(&a.0).then(b.1.own.total_cmp(&a.1.own)));
    rows.into_iter().map(|(_, h)| h).collect()
}

/// The one call outside the project that a function mostly waits for, as a profiler that sees the runtime
/// says it: "main.load spends 97% of its time in os.ReadFile". The note names no file, so it says nothing
/// about a name that two functions share.
pub fn mostly_in<'a>(scan: &'a Scan, h: &Hot) -> Option<(&'a str, &'a str)> {
    static NOTE: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r"^(\S+) spends (\d+)% of its time in (\S+)$").ok());
    if scan.hot.iter().filter(|other| other.symbol.name == h.symbol.name).count() != 1 {
        return None;
    }
    let mut found = scan.notes.iter().filter_map(|note| {
        let parts = NOTE.as_ref()?.captures(note)?;
        let same = parts.get(1)?.as_str().ends_with(&format!(".{}", h.symbol.name));
        same.then_some((parts.get(2)?.as_str(), parts.get(3)?.as_str()))
    });
    found.next().filter(|_| found.next().is_none())
}

/// The library this function's time goes to, when most of it does.
fn library<'a>(scan: &'a Scan, h: &Hot, share: f64) -> Option<(&'a Library, f64)> {
    scan.libraries.iter().find_map(|row| {
        let asked = row.callers.iter().find(|caller| caller.symbol.same(&h.symbol))?.share;
        (asked >= 0.1 && asked >= share * 0.6).then_some((row, asked))
    })
}

/// The three heaviest lines of the function.
pub fn hot_lines(scan: &Scan, h: &Hot) -> Vec<HotLine> {
    let sites = scan.facts(h).map(|facts| facts.sites.as_slice()).unwrap_or_default();
    let line = |&(line, share): &(u32, f64)| {
        let here: Vec<&Site> = sites.iter().filter(|site| site.line == line).collect();
        let mut row = HotLine { line, share, ..HotLine::default() };
        if let [only] = here[..] {
            row.call = Some(only.name.clone());
            row.loop_depth = Some(only.loop_depth);
        } else {
            for site in here {
                if row.calls.len() < 4 && !row.calls.contains(&site.name) {
                    row.calls.push(site.name.clone());
                }
            }
        }
        row
    };
    h.lines.iter().flatten().take(3).map(line).collect()
}

/// What the work on a line is, what to try about it, and the kind of problem it makes of a function that
/// does little else. Empty when it is computing like any other.
type Deed = (&'static str, &'static str, &'static str);
const QUERY: Deed =
    ("runs a database query", "Ask for many rows in one query, or keep an answer that repeats.", "query");
const REQUEST: Deed =
    ("makes a web request", "Ask for many items in one request, or keep an answer that repeats.", "network");
const FILES: Deed = ("works with files", "Do it once and keep the result, or handle many files at once.", "disk");
const PROGRAM: Deed = ("starts a program", "Start it once and hand it many items.", "process");
const REGEX: Deed = (
    "compiles a regular expression",
    "Reuse a compiled expression only for fixed patterns and flags. Preserve match state.",
    "",
);
const ENCODE: Deed = ("converts data to or from text", "Convert once and pass the result on.", "");
const SORT: Deed = ("sorts", "Sort once and keep the order, or pick only the few items that are needed.", "");
const COPY: Deed = ("copies a whole structure", "Copy only what changes.", "");
const SEARCH: Deed =
    ("searches a list item by item", "Build a set or a map once when the same list is asked often.", "");
const MEMORY: Deed = ("allocates new memory", "Give it its full size once, or reuse a buffer.", "");
const FORMAT: Deed = ("builds text from a format", "Write the parts directly when the format is fixed.", "");
const LIST: Deed =
    ("builds a new list", "Keep the list while its input does not change, or do the work in one pass.", "");

/// Calls whose name leaves no doubt about what they do: the files they are written in, the name, the deed,
/// and whether the call is heavy. A heavy one says where the time is even next to other calls; a light one
/// only where the line calls no function of the project.
const BY_NAME: &[(&str, &str, Deed, bool)] = &[
    (
        "",
        r"(^|\.)(query_row|query_map|QueryRow|QueryRowContext|QueryContext|ExecContext|executemany|fetchone|fetchall)$",
        QUERY,
        true,
    ),
    (
        "",
        r"^(os\.(ReadFile|ReadDir|Open|OpenFile|Create|Stat|Lstat|WriteFile)|ioutil\.(ReadFile|ReadDir|WriteFile)|(fs\.)?(readFile|writeFile|appendFile|readdir|stat|lstat|exists|open)Sync|File\.(Read|Write|Open)\w*|(std::)?fs::(read|write|read_to_string|read_dir|metadata)|File::(open|create))$",
        FILES,
        true,
    ),
    (
        "py",
        r"^(open|os\.(stat|lstat|listdir|scandir|walk|remove|unlink|rename|replace|makedirs|mkdir)|os\.path\.(exists|lexists|isfile|isdir|getsize|getmtime)|shutil\.\w+)$",
        FILES,
        true,
    ),
    ("py", r"^subprocess\.(run|call|check_call|check_output|Popen)$", PROGRAM, true),
    (
        "",
        r"^(execSync|execFileSync|spawnSync|(child_process|cp)\.(exec|execFile|spawn)Sync|exec\.Command)$",
        PROGRAM,
        true,
    ),
    ("", r"^(requests\.(get|post|put|patch|delete|head|request)|fetch|http\.(Get|Post|PostForm|Head))$", REQUEST, true),
    ("", r"^(re\.compile|regexp\.(Must)?Compile(POSIX)?|RegExp|(regex::)?Regex::new)$", REGEX, true),
    (
        "",
        r"^(JSON\.(parse|stringify)|json\.(loads?|dumps?|Marshal|MarshalIndent|Unmarshal)|pickle\.(loads?|dumps?)|serde_json::(from|to)_\w+)$",
        ENCODE,
        true,
    ),
    ("", r"^(structuredClone|copy\.deepcopy|deepcopy|(_\.)?cloneDeep)$", COPY, true),
    (
        "",
        r"^(sorted|sort\.(Slice|SliceStable|Sort|Stable|Strings|Ints|Float64s)|slices\.Sort\w*)$|\.(sort|toSorted|sort_by|sort_by_key|sort_unstable\w*)$",
        SORT,
        false,
    ),
    ("", r"^slices\.(Contains|ContainsFunc|Index|IndexFunc)$", SEARCH, false),
    ("go", r"^make$", MEMORY, false),
    ("", r"^fmt\.(Sprintf|Sprint|Sprintln|Fprintf|Appendf|Errorf)$", FORMAT, false),
    (
        "js mjs cjs jsx ts mts cts tsx",
        r"^(Array\.from|Object\.(keys|values|entries))$|\.(map|filter|flatMap)$",
        LIST,
        false,
    ),
];

/// What the map and the run know a line does, and whether it does so in a loop.
fn deed_at(facts: Option<&Facts>, file: &str, line: u32) -> Option<(Deed, bool)> {
    static NAMES: LazyLock<Vec<Regex>> =
        LazyLock::new(|| BY_NAME.iter().filter_map(|(_, name, ..)| Regex::new(name).ok()).collect());
    let facts = facts?;
    let here = || facts.sites.iter().filter(|site| site.line == line);
    let in_loop = here().any(|site| site.loop_depth > 0);
    let seen = facts.io.iter().filter(|op| op.line == Some(line)).find_map(|op| match op.kind.as_str() {
        "sql" => Some(QUERY),
        "http" => Some(REQUEST),
        "file-read" | "file-write" => Some(FILES),
        "subprocess" => Some(PROGRAM),
        _ => None,
    });
    if let Some(deed) = seen {
        return Some((deed, in_loop));
    }
    // A function of the project is not what its name says, and it is likely where the line's time is.
    let own = here().any(|site| site.target.is_some());
    let extension = file.rsplit('.').next().unwrap_or_default();
    BY_NAME.iter().zip(NAMES.iter()).find_map(|((files, _, deed, heavy), name)| {
        let fits = (!own || *heavy) && (files.is_empty() || files.split(' ').any(|one| one == extension));
        (fits && here().any(|site| site.target.is_none() && name.is_match(&site.name))).then_some((*deed, in_loop))
    })
}

/// The one line of a function that waits for a file, a program, the network or a database.
fn only_deed(facts: &Facts, file: &str) -> Option<u32> {
    let waits = |line: &u32| deed_at(Some(facts), file, *line).is_some_and(|((.., kind), _)| !kind.is_empty());
    let mut lines: Vec<u32> = facts.sites.iter().map(|site| site.line).filter(waits).collect();
    lines.dedup();
    if let [line] = lines[..] { Some(line) } else { None }
}

/// One line that takes most of a function's time is where to look, whatever else the function holds.
fn line_advice(facts: Option<&Facts>, h: &Hot, lines: &[HotLine]) -> Option<String> {
    let first = lines.first().filter(|first| first.share >= whole(h) * 0.4)?;
    let place = format!("Start at line {}, {} of the run.", first.line, percent_1(first.share));
    if let Some(((does, instead, _), in_loop)) = deed_at(facts, &h.symbol.file, first.line) {
        let when = if in_loop { "on every pass of a loop" } else { "each time it runs" };
        return Some(format!("{place} It {does} {when}. {instead}"));
    }
    if let Some(call) = &first.call {
        let what = if first.loop_depth.is_some_and(|depth| depth > 0) {
            "can run less often inside the loop or do less each time."
        } else {
            "can do less, or be skipped when nothing changed."
        };
        return Some(format!("{place} Check whether {call} {what}"));
    }
    let mut text = place;
    if let Some(second) = lines.get(1).filter(|second| second.share >= whole(h) * 0.2) {
        text += &format!(" Line {} takes {}.", second.line, percent_1(second.share));
    }
    if !first.calls.is_empty() {
        text += &format!(" It calls {}.", list(&first.calls));
    }
    Some(text + " Check how often it runs and whether each pass is needed.")
}

/// The functions that call this one, by the time spent for them.
fn callers<'a>(facts: Option<&'a Facts>, h: &Hot) -> Vec<&'a crate::find::scan::Link> {
    let own = h.runtime.as_ref().unwrap_or(&h.symbol);
    let mut rows: Vec<_> = facts
        .iter()
        .flat_map(|facts| &facts.callers)
        .filter(|row| row.seconds > 0.0 && !row.symbol.same(own) && !is_protected(&row.symbol.file))
        .collect();
    rows.sort_by(|a, b| b.seconds.total_cmp(&a.seconds));
    rows
}

/// Inputs that were counted for the first calls only.
fn first_inputs(scan: &Scan, h: &Hot) -> Option<Prefix> {
    h.input_prefix.filter(|p| {
        h.distinct.is_none()
            && h.known
            && !scan.quick
            && !scan.output_changed()
            && p.calls >= 64
            && h.calls.is_some_and(|calls| p.calls < calls)
            && (1..=p.calls).contains(&p.distinct)
    })
}

const MANY_CALLS: u64 = 20_000;
const SMALL_CALL: f64 = 3e-6;

/// The time of one call of a function that runs very often, and what to do about that many calls.
fn often(scan: &Scan, h: &Hot, share: f64, facts: Option<&Facts>) -> Option<(String, Option<String>)> {
    let calls = h.calls.filter(|calls| *calls >= MANY_CALLS && h.sampled != Some(false))?;
    #[allow(clippy::cast_precision_loss)]
    let each = h.charged.unwrap_or(0.0).max(h.own) / calls as f64;
    if each <= 0.0 {
        return None;
    }
    let time =
        if each >= 1e-6 { format!("{:.1} µs", each * 1e6) } else { format!("{} ns", (each * 1e9).round().max(1.0)) };
    // Where most of the time is spent below it, the work there is the thing to look at.
    if each > SMALL_CALL || share > charged_share(scan, h) * 1.5 {
        return Some((time, None));
    }
    let from = callers(facts, h);
    let reuse = reusable(scan, h);
    if reuse && first_inputs(scan, h).is_some_and(|p| p.distinct * 3 <= p.calls) {
        let place = from.first().map_or("at the caller".into(), |row| format!("in {}", row.symbol.id()));
        let text = format!(
            "Inputs repeat early. Check if that holds later. Try computing once per item {place} only if state and side effects allow it."
        );
        return Some((time, Some(text)));
    }
    let what = if reuse {
        "Check whether you can avoid repeated calls or reduce the work per call."
    } else {
        "Reduce the work within each call while preserving call order."
    };
    let mut text = format!("It runs {} times at about {time} each. {what}", count(calls));
    if !from.is_empty() {
        let names: Vec<&str> = from.iter().take(2).map(|row| row.symbol.subject()).collect();
        text += &format!(" Check calls from {}.", list(&names));
    }
    Some((time, Some(text)))
}

/// A function below this one that takes much of its time. A fast inner call is sometimes the wrong scale for
/// an edit: the caller decides how often it runs.
struct Operation<'a> {
    share: f64,
    callee: &'a str,
    callee_share: f64,
    /// Line and loop depth, when one line only makes the call.
    site: Option<(u32, u32)>,
}

fn operation<'a>(
    scan: &Scan,
    h: &Hot,
    issue: Option<&Issue>,
    facts: Option<&'a Facts>,
    share: f64,
) -> Option<Operation<'a>> {
    let facts = facts.filter(|facts| facts.io.is_empty() && !facts.is_async)?;
    let computes = scan.level != Level::Workload
        && h.known
        && h.sampled != Some(false)
        && h.own > 0.0
        && h.share > 0.0
        && h.total >= h.own
        && !scan.output_changed()
        && issue.is_none_or(|issue| issue.kind == "hot-compute");
    // A thin wrapper can contain the whole profile. It counts only when the worker saw one computation there.
    if !computes || (h.share < 0.05 && share < 0.2) {
        return None;
    }
    let wall = h.own / h.share;
    let below = h.total / wall;
    if !(0.25..=1.000_001).contains(&below) {
        return None;
    }
    let own = h.runtime.as_ref().unwrap_or(&h.symbol);
    let callee = facts
        .callees
        .iter()
        .filter(|row| {
            row.seconds > 0.0
                && row.seconds <= h.total
                && !row.symbol.same(own)
                && !is_protected(&row.symbol.file)
                && !row.symbol.name.starts_with(['<', '('])
        })
        .max_by(|a, b| a.seconds.total_cmp(&b.seconds))
        .filter(|row| row.seconds / wall >= 0.05)?;
    let id = callee.symbol.id();
    let mut sites = facts.sites.iter().filter(|site| site.target.as_ref() == Some(&id));
    let site = sites.next().filter(|_| sites.next().is_none()).map(|site| (site.line, site.loop_depth));
    Some(Operation {
        share: below.min(1.0),
        callee: &callee.symbol.name,
        callee_share: (callee.seconds / wall).min(1.0),
        site,
    })
}

impl Operation<'_> {
    fn advice(&self) -> (String, String) {
        let place = self.site.map_or(String::new(), |(line, _)| format!(" at line {line}"));
        if self.site.is_some_and(|(_, depth)| depth >= 2) {
            (
                format!(
                    "Check which pairs can affect the result before calling {}{place}. Try skipping impossible pairs or visiting only matches.",
                    self.callee
                ),
                "Compare every result, including missing matches, ordering, ties, offsets and boundary cases.".into(),
            )
        } else {
            (
                format!(
                    "Trace the work passed to {}{place}. Check whether one pass can replace repeated traversals.",
                    self.callee
                ),
                "Check order, duplicates, empty inputs and shared state. Compare output and peak memory.".into(),
            )
        }
    }
}

/// Everything the measurement says about one function.
pub fn cause(scan: &Scan, h: &Hot) -> Cause {
    let facts = scan.facts(h);
    let issue = issue_for(scan, h);
    let outside = mostly_in(scan, h);
    // The shape of a function's own loops says little when its time is in one call outside the project.
    let said = |kind: &str| !(outside.is_some() && kind == "nested-loop");
    let pattern = facts.and_then(|facts| {
        costly(h, &facts.patterns).into_iter().find(|p| kinds::advice(&p.kind).is_some() && said(&p.kind))
    });
    let specific =
        issue.filter(|issue| !matches!(issue.kind.as_str(), "hot-compute" | "repeated-call") && said(&issue.kind));
    let kind = specific
        .map(|issue| issue.kind.as_str())
        .or(pattern.map(|p| p.kind.as_str()))
        .or(issue.map(|issue| issue.kind.as_str()).filter(|kind| said(kind)))
        .unwrap_or("hot-compute");
    let share = share_of(scan, h);
    let charged = charged_share(scan, h);
    let mut lines = hot_lines(scan, h);
    // No sample told a line: the pattern has one, and so has the only call that waits.
    let known = || pattern.map(|p| p.line).or_else(|| only_deed(facts?, &h.symbol.file));
    if lines.is_empty()
        && charged >= 0.05
        && let Some(line) = known()
    {
        lines.push(HotLine { line, share, ..HotLine::default() });
    }
    // A function that computes little itself is as slow as what its busiest line asks for. Only a replay tells
    // its own code from the built-ins it calls.
    let light = scan.level != Level::Replay || h.share <= share * 0.5;
    let asks = lines.first().filter(|first| light && first.share >= share * 0.6);
    let asks = asks.and_then(|first| deed_at(facts, &h.symbol.file, first.line)).map(|((.., kind), _)| kind);
    let kind = asks.filter(|asks| kind == "hot-compute" && !asks.is_empty()).unwrap_or(kind).to_string();
    let operation = operation(scan, h, issue, facts, share);
    let often = often(scan, h, share, facts);
    let advice = often.as_ref().and_then(|(_, text)| text.clone());
    let library = library(scan, h, share).filter(|_| outside.is_none() && advice.is_none());
    // The region the worker saw is larger than the function: its cost is below it.
    let region = issue.is_some_and(|issue| issue.kind == "hot-compute") && share > charged;

    let mut evidence = Vec::new();
    if let Some(operation) = &operation {
        evidence.push(format!("{} of samples including callees", percent_1(operation.share)));
    } else if region {
        evidence.push(format!("{} in this operation including the functions it calls", percent_1(share)));
    }
    if h.sampled == Some(false) {
        evidence.push("No CPU samples".into());
    } else if (share - h.share).abs() > 0.02 {
        // The share of the finding itself is in its title.
        evidence.push(format!("{} of the run in its own code", percent_1(h.share)));
    }
    if charged >= h.share + 0.01 {
        evidence.push(format!("{} with the library calls it makes", percent_1(charged)));
    }
    if let Some((part, call)) = outside {
        evidence.push(format!("{part}% of it in {call}"));
    }
    if let Some(operation) = &operation {
        evidence.push(format!("{} through {}", percent_1(operation.callee_share), operation.callee));
    }
    match (specific, pattern) {
        (Some(issue), _) if is_wait(&kind) => {
            evidence.push(format!("{} in the measured wait pattern", percent_1(issue.share)));
        }
        (None, Some(pattern)) => evidence.push(format!("{} at line {}", plain(&pattern.kind), pattern.line)),
        _ => {}
    }
    if let Some(calls) = h.calls.filter(|calls| *calls > 1) {
        evidence.push(match h.distinct.filter(|n| (1..calls).contains(n)) {
            Some(1) => format!("{} calls, all with the same input", count(calls)),
            Some(n) => format!("{} calls with about {} different inputs", count(calls), count(n)),
            None => format!("{} calls", count(calls)),
        });
    }
    if let Some(p) = first_inputs(scan, h) {
        evidence.push(format!("~{} distinct inputs in first {} calls", count(p.distinct), count(p.calls)));
    }
    if let Some((each, _)) = &often {
        evidence.push(format!("about {each} each"));
    }
    if let Some((library, share)) = library {
        evidence.push(format!("{} of the run in {}", percent_1(share), library.name));
    }
    if let Some(wait) = h.waits.iter().flatten().max_by(|a, b| a.seconds.total_cmp(&b.seconds)) {
        let runs = if wait.count > 1 { format!(" in {} runs of it", count(wait.count)) } else { String::new() };
        evidence.push(format!("waits {} ms for {}{runs}", (wait.seconds * 1000.0).round(), wait.command));
    }
    if let Some(allocation) = facts.and_then(|facts| facts.allocation) {
        evidence.push(format!("{} bytes attributed", count(allocation.bytes)));
    }
    if let Some(op) = facts.and_then(|facts| facts.io.first()) {
        evidence.push(format!("{} {} operations", count(op.count), op.kind));
        evidence.push(format!("{} ms", (op.seconds * 1000.0).round()));
    }

    let site = facts.and_then(|facts| facts.sites.iter().find(|site| site.loop_depth > 0));
    let (attempt, keep) = if !is_wait(&kind) && kind != "memory-churn" && calls_matter(scan, h) {
        // Its calls have effects: the advice may not be to leave some out.
        let text = keep_calls(facts, h, share, &lines, site, advice.as_deref());
        (text, "Preserve the number and order of calls, state changes and errors.".into())
    } else {
        let subject = h.symbol.subject();
        let start = line_advice(facts, h, &lines);
        let paused = facts.is_some_and(|f| !f.io.is_empty() && f.io.iter().all(|op| op.kind == "sleep"));
        let plain_cost = specific.is_none() && pattern.is_none();
        let known = kinds::advice(&kind).map(|(attempt, keep)| (attempt.to_string(), keep.to_string()));
        if kind == "sequential-waits" && paused {
            (
                "Check why each iteration waits. Overlap only independent work if the delay is incidental.".into(),
                "Keep deliberate pacing, backoff and rate limits. Preserve cancellation and completion order.".into(),
            )
        } else if let Some(operation) = &operation {
            let (attempt, keep) = operation.advice();
            (attempt, known.filter(|_| !plain_cost).map_or(keep, |(_, keep)| keep))
        } else if let Some((library, _)) = library.filter(|_| plain_cost) {
            let from = lines.first().map_or(String::new(), |first| format!(", from line {}", first.line));
            (
                format!(
                    "Most of its time is inside {}{from}. Ask less of it: fewer calls, one call for many items, or a cheaper request.",
                    library.name
                ),
                known.map_or(COMPARE.into(), |(_, keep)| keep),
            )
        } else if let Some((_, call)) = outside.filter(|_| plain_cost) {
            (
                format!("Check whether {subject} can call {call} less often or keep its result."),
                "Reuse a result only while what it was read from cannot change.".into(),
            )
        } else if region && advice.is_none() {
            let start = start.map_or(String::new(), |start| start + " ");
            (
                format!(
                    "{start}Trace the work below {subject}. Look for repeated passes over the same data before changing a single helper."
                ),
                known.map_or(COMPARE.into(), |(_, keep)| keep),
            )
        } else {
            known.unwrap_or_else(|| {
                let text = advice.or(start).unwrap_or_else(|| match site {
                    Some(site) => {
                        format!("Check whether {} at line {} can run less often inside the loop.", site.name, site.line)
                    }
                    None => format!(
                        "Trace the work in {subject} and compare the number of passes on small and large inputs."
                    ),
                });
                (text, COMPARE.into())
            })
        }
    };
    Cause { kind, share, evidence, lines, attempt, keep }
}

const COMPARE: &str = "Compare outputs and side effects on empty, repeated and boundary inputs.";

/// Where to look in a function whose calls all have to stay.
fn keep_calls(
    facts: Option<&Facts>,
    h: &Hot,
    share: f64,
    lines: &[HotLine],
    site: Option<&Site>,
    often: Option<&str>,
) -> String {
    let first = lines.first();
    // A line is told with what it calls. Much more than the function's own time is the time of others.
    if let Some(first) = first.filter(|first| first.share > share * 2.0) {
        return format!(
            "The time is in what line {} calls, not in this function itself. Start with those.",
            first.line
        );
    }
    let mut parts = Vec::new();
    if let Some(first) = first {
        parts.push(format!("Line {} accounts for {} of the run.", first.line, percent_1(first.share)));
    } else if let Some(site) = site {
        parts.push(format!("Inspect {} at line {}.", site.name, site.line));
    }
    let known = parts.len();
    let deed = first.and_then(|first| deed_at(facts, &h.symbol.file, first.line));
    if let Some(((does, ..), _)) = deed {
        parts.push(format!("It {does}."));
    }
    let simple =
        |call: &&String| call.len() <= 80 && call.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '.' | '$'));
    if first.is_some_and(|first| !first.calls.is_empty()) {
        parts.push("Measure the calls on this line separately.".into());
    } else if let Some((first, call)) = first.and_then(|first| Some((first, first.call.as_ref().filter(simple)?))) {
        parts.push(if first.loop_depth.is_some_and(|depth| depth > 0) {
            format!("Trace {call} inside the loop. Separate setup from per-item work.")
        } else {
            format!("Check how often it has to call {call}, and how large its inputs are.")
        });
    } else if deed.is_some() {
        parts.push("Check how much data each call handles.".into());
    }
    parts.extend(often.map(String::from));
    if parts.len() == known {
        parts.push("Reduce the work within each call.".into());
    }
    parts.join(" ")
}

/// What the compared outputs of the runs say about how far the measurement can be trusted.
pub fn output_warnings(scan: &Scan) -> Vec<String> {
    let changed = |run: &str| scan.stdout_checks.get(run) == Some(&false);
    let mut out = Vec::new();
    if changed("baseline") {
        out.push("The original command produced different output across runs. Choose a repeatable result.".into());
    }
    if changed("profile") {
        out.push("Output changed during profiling. Check that the run followed the same code path.".into());
    }
    if changed("census") {
        out.push("Output changed while counting calls. Those counts were discarded.".into());
    }
    if let Some(policy) = &scan.stdout_policy {
        match (policy.mode.as_str(), policy.patterns) {
            ("ignore", _) => out.push("Standard output is ignored by fast.toml. Review the other checks.".into()),
            ("filtered", Some(n)) => out.push(format!(
                "Standard output excludes lines matching {n} {} in fast.toml.",
                if n == 1 { "pattern" } else { "patterns" }
            )),
            _ => {}
        }
    }
    out
}

/// `95%`, for titles.
pub fn takes(subject: &str, share: f64) -> String {
    format!("{subject} takes {} of the run", percent(share))
}
