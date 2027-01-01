//! `fast --help` and `fast COMMAND --help`, made from the tables of commands and options.

use serde_json::{Value, json};

use crate::cli::command::argument;
use crate::cli::commands::{self, COMMANDS, Command, TOOLS};
use crate::cli::options::{self, Field};
use crate::show::page::Tone;
use crate::show::terminal::{Ink, columns, look, pad, width, wrap};

/// Options that every command takes.
const EVERYWHERE: &[(&str, &str)] = &[
    ("--cwd PATH", "The project folder (default: this one)."),
    ("--details", "Show everything that was measured."),
    ("--json", "Print the answer as JSON."),
];

/// PowerShell takes a bare -- away, so examples show it quoted there.
fn typed(line: &str) -> String {
    format!("fast {}", line.replace(" -- ", &format!(" {} ", argument("--"))))
}

fn rows(items: &[(String, &str)]) -> String {
    let (look, w) = (look(), width());
    let column = items.iter().map(|(name, _)| columns(name)).max().unwrap_or(0).min(27) + 3;
    let mut out = String::new();
    for (name, about) in items {
        if w < 60 {
            out.push_str(&format!("  {}\n", look.tone(Tone::Plain, name)));
            for part in wrap(about, w - 6) {
                out.push_str(&format!("    {}\n", look.tone(Tone::Quiet, &part)));
            }
            continue;
        }
        for (at, part) in wrap(about, w - column - 4).iter().enumerate() {
            let name = pad(if at == 0 { name } else { "" }, column);
            out.push_str(&format!("  {}{}\n", look.tone(Tone::Plain, &name), look.tone(Tone::Quiet, part)));
        }
    }
    out
}

fn fields(command: &Command) -> impl Iterator<Item = &'static Field> {
    command.options.iter().filter_map(|key| options::find(key)).filter(|field| !field.flag.is_empty())
}

fn known(name: &str) -> anyhow::Result<&'static Command> {
    commands::find(name).ok_or_else(|| crate::problems::unknown_command(name))
}

pub fn text(name: Option<&str>) -> anyhow::Result<String> {
    let (look, w) = (look(), width());
    let strong = |text: &str| format!("\n  {}\n", look.tone(Tone::Strong, text));
    let Some(name) = name else {
        let list = |names: &[&str]| {
            let named = names.iter().filter_map(|name| commands::find(name));
            rows(&named.map(|command| (command.name.to_string(), command.title)).collect::<Vec<_>>())
        };
        let others: Vec<&str> =
            COMMANDS.iter().map(|command| command.name).filter(|name| !TOOLS.contains(name)).collect();
        let mut out = look.logo("Find what is slow, and know when it is fixed", None);
        out.push_str(&format!("\n{}{}{}", list(TOOLS), strong("Also"), list(&others)));
        out.push_str(&format!("{}  {}\n\n", strong("Start here"), typed("find -- python main.py")));
        let end = "You or your agent edit the code. Fast Anything measures it in private copies and never changes your files. fast COMMAND --help shows the options. fast alone opens the menu.";
        for part in wrap(end, w - 4) {
            out.push_str(&format!("  {}\n", look.tone(Tone::Quiet, &part)));
        }
        return Ok(out);
    };
    let command = known(name)?;
    let mut out = strong(&format!("fast {name}"));
    for part in wrap(&format!("{}{}", command.title, if command.title.ends_with('?') { "" } else { "." }), w - 4) {
        out.push_str(&format!("  {part}\n"));
    }
    if !command.about.is_empty() {
        out.push('\n');
        for part in wrap(command.about, w - 4) {
            out.push_str(&format!("  {}\n", look.tone(Tone::Quiet, &part)));
        }
    }
    out.push('\n');
    for line in command.usage {
        out.push_str(&format!("  {}\n", look.paint(Ink::Brand, &typed(line))));
    }
    let name = |field: &Field| format!("{} {}", field.typed(), field.value).trim_end().to_string();
    let mut own: Vec<_> = fields(command).map(|field| (name(field), field.about)).collect();
    own.extend(command.own.iter().map(|(name, about)| ((*name).to_string(), *about)));
    if !own.is_empty() {
        out.push_str(&format!("{}{}", strong("Options"), rows(&own)));
    }
    let everywhere: Vec<_> = EVERYWHERE.iter().map(|(name, about)| ((*name).to_string(), *about)).collect();
    out.push_str(&format!("{}{}", strong("Everywhere"), rows(&everywhere)));
    if !command.examples.is_empty() {
        out.push_str(&strong("Examples"));
        for line in command.examples {
            out.push_str(&format!("  {}\n", typed(line)));
        }
    }
    Ok(out)
}

pub fn data(name: Option<&str>) -> anyhow::Result<Value> {
    let one = |command: &Command| {
        let own = command.own.iter().map(|(name, about)| (name.split(' ').next().unwrap_or(name).to_string(), *about));
        let options: serde_json::Map<String, Value> = fields(command)
            .map(|field| (field.typed(), field.about))
            .chain(own)
            .map(|(name, about)| (name, about.into()))
            .collect();
        let usage: Vec<String> = command.usage.iter().map(|line| format!("fast {line}")).collect();
        json!({"command": command.name, "title": command.title, "usage": usage, "options": options})
    };
    let mut out = match name {
        Some(name) => one(known(name)?),
        None => json!({"commands": COMMANDS.iter().map(one).collect::<Vec<_>>()}),
    };
    out["version"] = env!("CARGO_PKG_VERSION").into();
    Ok(out)
}
