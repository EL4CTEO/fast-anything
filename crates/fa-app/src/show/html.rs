//! The third drawing of a page: one HTML file that needs nothing else. Bars are SVG, so the policy of the
//! page can refuse every inline style and every script but the flame chart's own.

use crate::find::cause::HotLine;
use crate::sha256;
use crate::show::page::{Block, Problem, Table, Tone, written};
use crate::words::{clean, percent_1};

const STYLE: &str = "
:root{color-scheme:light dark;--bg:#f3f0e7;--card:#fbf9f3;--text:#121212;--quiet:#575a5f;--line:#d6d1c2;--brand:#ff6a2b;--ink:#a63a0b;--good:#057058;--warn:#855000}
@media(prefers-color-scheme:dark){:root{--bg:#121212;--card:#1b1b1c;--text:#f3f0e7;--quiet:#aaa9a4;--line:#353433;--ink:#ff8d5c;--good:#53d9ae;--warn:#ffc465}}
*{box-sizing:border-box}
body{margin:0 auto;padding:28px clamp(14px,5vw,56px) 72px;max-width:1080px;background:var(--bg);color:var(--text);font:15px/1.55 system-ui,-apple-system,'Segoe UI',sans-serif;overflow-wrap:break-word}
code,pre,.rank,.code td{font:13px/1.6 ui-monospace,'Cascadia Code',Consolas,monospace}
code{overflow-wrap:anywhere}
header{display:flex;flex-wrap:wrap;gap:12px;align-items:center;justify-content:space-between;padding-bottom:20px;border-bottom:1px solid var(--line)}
header svg{width:200px;max-width:60vw;height:auto}
h1{font-size:clamp(25px,5.2vw,48px);line-height:1.12;letter-spacing:-.035em;margin:36px 0 14px;font-weight:700}
h2{font-size:21px;letter-spacing:-.02em;margin:40px 0 12px;padding-top:18px;border-top:1px solid var(--line)}
h2 small{font-weight:400;font-size:14px;color:var(--quiet);margin-left:8px}
h3{margin:8px 0 2px;font-size:17px}
p{margin:7px 0}
.strong{font-weight:600}.quiet{color:var(--quiet)}.good{color:var(--good)}.warn{color:var(--warn)}.bad{color:var(--ink)}
dl{display:grid;grid-template-columns:minmax(0,9em) minmax(0,1fr);gap:4px 16px;margin:12px 0}dt{color:var(--quiet)}dd{margin:0}
pre{background:var(--card);border:1px solid var(--line);border-radius:8px;padding:12px 14px;white-space:pre-wrap;overflow-wrap:anywhere}
.problem{display:grid;grid-template-columns:2.2em minmax(0,1fr);gap:10px;background:var(--card);border:1px solid var(--line);border-radius:12px;padding:16px;margin:14px 0}
.rank{color:var(--ink);font-size:20px;margin:0}
.share b{font-size:28px;letter-spacing:-.03em;margin-right:10px}
.bar{display:block;width:100%;height:8px;border-radius:4px}.rail{fill:var(--line)}.fill{fill:var(--brand)}
.try{border-left:3px solid var(--brand);padding-left:10px}
.scroll{overflow-x:auto;margin:10px 0}
table{border-collapse:collapse;width:100%}
th,td{text-align:left;vertical-align:top;padding:7px 16px 7px 0;border-bottom:1px solid var(--line)}
th{font-size:12px;color:var(--quiet);font-weight:600}
td{min-width:6em;font-variant-numeric:tabular-nums}
td.of{width:9em;min-width:7em;white-space:nowrap}
.code{background:var(--card)}.code td{white-space:pre;padding:2px 12px;border:0;min-width:0}.code td:last-child{width:100%}
details{border-bottom:1px solid var(--line);padding:10px 0}summary{cursor:pointer;font-weight:600;padding:4px 0}
details h2{border:0;margin:20px 0 8px;padding:0;font-size:17px}
button{font:inherit;color:var(--text);background:var(--card);border:1px solid var(--line);border-radius:6px;padding:4px 12px;cursor:pointer}
#stack{display:flex;flex-direction:column-reverse;gap:2px;margin-top:10px}.level{position:relative;height:28px}
.frame{position:absolute;top:0;height:28px;overflow:hidden;white-space:nowrap;text-align:left;border:0;border-radius:3px;padding:3px 0;text-indent:5px;color:#1b100b;font-size:12px}
footer{margin-top:48px;color:var(--quiet);font-size:12px}
:focus-visible{outline:3px solid var(--brand);outline-offset:2px}
@media(max-width:520px){dl{grid-template-columns:minmax(0,1fr)}dd{margin-bottom:8px}.problem{display:block;padding:12px}}
@media print{:root{--bg:#fff;--card:#fff;--text:#121212;--quiet:#444;--line:#ccc;--ink:#a63a0b;--good:#057058;--warn:#855000}button{display:none}.bar{print-color-adjust:exact}.problem{break-inside:avoid}.scroll{overflow:visible}pre,.code td{white-space:pre-wrap}}
";

// Only sampled names and times enter the chart, and only as text.
const CHART: &str = "
const root={name:'All samples',time:0,kids:new Map()};
for(const [frames,time] of JSON.parse(document.getElementById('samples').textContent)){
 let node=root;node.time+=time;
 for(const name of frames){
  if(!node.kids.has(name))node.kids.set(name,{name,time:0,kids:new Map(),parent:node});
  node=node.kids.get(name);node.time+=time;
 }
}
const stack=document.getElementById('stack'),detail=document.getElementById('detail');
let current=root;
const show=node=>{detail.textContent=node.name+' / '+(node.time*1000).toFixed(2)+' ms / '+(100*node.time/root.time).toFixed(1)+'% of the samples'};
function draw(top){
 current=top;stack.replaceChildren();show(top);
 (function frame(node,left,depth){
  const width=node.time*100/top.time;if(!(width>=0.2))return;
  if(!stack.children[depth]){const level=document.createElement('div');level.className='level';stack.append(level)}
  const block=document.createElement('button');block.className='frame';block.style.left=left+'%';block.style.width=width+'%';
  block.style.background='hsl('+(14+depth*5%30)+' 92% '+(60+depth%4*5)+'%)';
  block.textContent=block.title=node.name;block.onfocus=block.onmouseenter=()=>show(node);block.onmouseleave=()=>show(current);block.onclick=()=>draw(node);
  stack.children[depth].append(block);
  for(const child of [...node.kids.values()].sort((a,b)=>b.time-a.time)){frame(child,left,depth+1);left+=child.time*100/top.time}
 })(top,0,0);
}
document.getElementById('reset').onclick=()=>draw(root);
document.getElementById('up').onclick=()=>draw(current.parent||root);
draw(root);
";

pub fn escape(text: &str) -> String {
    let mut out = String::new();
    for c in clean(text).chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

/// Our own sentences name code between backticks.
fn inline(text: &str) -> String {
    let part = |(at, part): (usize, &str)| match at % 2 {
        1 => format!("<code>{}</code>", escape(part)),
        _ => escape(part),
    };
    text.split('`').enumerate().map(part).collect()
}

fn class(tone: Tone) -> &'static str {
    match tone {
        Tone::Plain => "plain",
        Tone::Strong => "strong",
        Tone::Quiet => "quiet",
        Tone::Good => "good",
        Tone::Warn => "warn",
        Tone::Bad => "bad",
    }
}

fn bar(share: f64) -> String {
    let width = share.clamp(0.0, 1.0) * 100.0;
    format!(
        "<svg class=\"bar\" viewBox=\"0 0 100 8\" preserveAspectRatio=\"none\" aria-hidden=\"true\"><rect class=\"rail\" width=\"100\" height=\"8\"/><rect class=\"fill\" width=\"{width:.1}\" height=\"8\"/></svg>"
    )
}

/// A table that scrolls by itself, also with the keyboard.
fn scroll(class: &str, rows: &str) -> String {
    format!("<div class=\"scroll\" tabindex=\"0\"><table class=\"{class}\">{rows}</table></div>")
}

fn code(lines: &[HotLine]) -> String {
    if lines.is_empty() {
        return String::new();
    }
    let row = |line: &HotLine| {
        let (share, text) = (percent_1(line.share), escape(&written(line)));
        format!("<tr><td>{share}</td><td class=\"quiet\">{}</td><td>{text}</td></tr>", line.line)
    };
    scroll("code", &lines.iter().map(row).collect::<String>())
}

fn problem(p: &Problem) -> String {
    let attempt = match p.attempt.is_empty() {
        true => String::new(),
        false => format!("<p class=\"try\">Try: {}</p>", inline(&p.attempt)),
    };
    format!(
        "<article class=\"problem\"><p class=\"rank\">{}</p><div><p class=\"share\"><b>{}</b><span class=\"quiet\">{}</span></p>{}<h3>{}</h3><p class=\"quiet\"><code>{}</code></p>{}{attempt}</div></article>",
        p.number,
        percent_1(p.share),
        escape(&p.cost),
        bar(p.share),
        inline(&p.title),
        escape(&p.place),
        code(&p.code),
    )
}

fn table(table: &Table) -> String {
    let shares = table.rows.iter().any(|row| row.share.is_some());
    let mut rows = String::new();
    if !table.head.is_empty() {
        let share = if shares { "<th>Share</th>" } else { "" };
        let head: String = table.head.iter().map(|cell| format!("<th>{}</th>", escape(cell))).collect();
        rows.push_str(&format!("<tr>{share}{head}</tr>"));
    }
    for row in &table.rows {
        rows.push_str(&format!("<tr class=\"{}\">", class(row.tone)));
        if shares {
            let share = row.share.map(|share| percent_1(share) + &bar(share)).unwrap_or_default();
            rows.push_str(&format!("<td class=\"of\">{share}</td>"));
        }
        rows.extend(row.cells.iter().map(|cell| format!("<td>{}</td>", inline(cell))));
        rows.push_str("</tr>");
    }
    scroll("", &rows)
}

pub fn blocks(blocks: &[Block]) -> String {
    let mut out = String::new();
    let mut facts = false;
    for block in blocks {
        let fact = matches!(block, Block::Fact(..));
        if fact != facts {
            out.push_str(if fact { "<dl>" } else { "</dl>" });
            facts = fact;
        }
        out.push_str(&match block {
            Block::Head(title, about) => format!("<h2>{} <small>{}</small></h2>", escape(title), escape(about)),
            Block::Text(tone, text) => format!("<p class=\"{}\">{}</p>", class(*tone), inline(text)),
            Block::Verdict(tone, text) => format!("<h1 class=\"{}\">{}</h1>", class(*tone), inline(text)),
            Block::Command(text) | Block::Output(text) => format!("<pre><code>{}</code></pre>", escape(text)),
            Block::Fact(name, tone, text) => {
                format!("<dt>{}</dt><dd class=\"{}\">{}</dd>", escape(name), class(*tone), inline(text))
            }
            Block::Problem(p) => problem(p),
            Block::Code(lines) => code(lines),
            Block::Table(rows) => table(rows),
        });
        out.push('\n');
    }
    if facts {
        out.push_str("</dl>");
    }
    out
}

/// A part that opens on a click, without a script.
pub fn fold(summary: &str, open: bool, body: &str) -> String {
    let open = if open { " open" } else { "" };
    format!("<details{open}><summary>{}</summary>\n{body}</details>\n", inline(summary))
}

/// The clickable flame chart of the samples. Nothing when none were kept.
pub fn flame(samples: &[(Vec<String>, f64)]) -> String {
    if samples.is_empty() {
        return String::new();
    }
    let samples: Vec<(Vec<String>, f64)> =
        samples.iter().map(|(names, time)| (names.iter().map(|name| clean(name)).collect(), *time)).collect();
    // In a data block only `</script>` ends it, and JSON can write every `<` another way.
    let data = serde_json::to_string(&samples).unwrap_or_default().replace('<', "\\u003c");
    format!(
        "<h2>Flame graph</h2><p class=\"quiet\">Click a block to look inside it. Its width is its part of the run.</p><p><button id=\"up\">Up</button> <button id=\"reset\">Reset</button></p><div id=\"stack\"></div><p id=\"detail\" role=\"status\"></p><script type=\"application/json\" id=\"samples\">{data}</script><script>{CHART}</script>\n"
    )
}

/// `'sha256-...'` of what stands between two tags.
fn hash(text: &str) -> String {
    let hex = sha256::hex(text.as_bytes());
    let bytes: Vec<u8> =
        (0..hex.len()).step_by(2).filter_map(|at| u8::from_str_radix(&hex[at..at + 2], 16).ok()).collect();
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let three = chunk.iter().enumerate().fold(0_u32, |all, (at, byte)| all | u32::from(*byte) << (16 - 8 * at));
        for at in 0..4 {
            let digit = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/"
                [(three >> (18 - 6 * at)) as usize & 63];
            out.push(if at <= chunk.len() { char::from(digit) } else { '=' });
        }
    }
    format!("'sha256-{out}'")
}

/// The whole file around `body`, which `blocks`, `fold` and `flame` made.
pub fn document(title: &str, body: &str) -> String {
    // The white letters of the wordmark take the color of the text, so it reads on ivory too.
    let mark = include_str!("../../../../docs/assets/wordmark-gap.svg").replace("#F3F0E7", "currentColor");
    let script = if body.contains("<script>") { format!("; script-src {}", hash(CHART)) } else { String::new() };
    let title = escape(title);
    format!(
        "<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; style-src {}{script}; base-uri 'none'; form-action 'none'\">\n<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\n<title>{title} · Fast Anything</title>\n<style>{STYLE}</style>\n</head>\n<body>\n<header>{mark}<span class=\"quiet\">{title}</span></header>\n<main>\n{body}</main>\n<footer>Fast Anything {} · Measured on one computer. This page works offline.</footer>\n</body>\n</html>\n",
        hash(STYLE),
        env!("CARGO_PKG_VERSION"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::show::page::{Page, Row};

    #[test]
    fn nothing_of_the_project_becomes_markup() {
        let mut page = Page::new("x");
        page.say(Tone::Plain, "a `<img src=x>` \"b\"");
        page.fact("<k>", "</dl><script>");
        page.table(&["<h>"], [Row::part(2.0, ["<td>"])]);
        let flame = flame(&[(vec!["</script><b>".into()], 1.0)]);
        let html = document("<t>", &(blocks(&page.blocks) + &flame));
        for bad in ["<img", "<k>", "<h>", "<b>", "<t>", "style=", "http:", "https:"] {
            // The wordmark names its namespace with a link that nothing follows.
            let found = html.replace("http://www.w3.org/2000/svg", "").contains(bad);
            assert!(!found, "{bad}");
        }
        assert_eq!(html.matches("</script>").count(), 2);
        assert!(html.contains("width=\"100.0\"") && html.contains("script-src 'sha256-"));
        // The digest of nothing, as browsers write it.
        assert_eq!(hash(""), "'sha256-47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU='");
    }
}
