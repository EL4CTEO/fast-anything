//! One walker for the compiled languages: symbols, calls, loops, effects and smells from a
//! tree-sitter parse. What differs between grammars (which node is a function, where its name is,
//! what a loop iterates) sits in the small functions that take a [`Dialect`]; the walk is shared.
//!
//! Names follow what the profilers of these languages report, so a measured function finds its
//! symbol: `Mesh::area`, `inner::Shape::corners`, `Mesh::area::helper` in Rust; `geom.Mesh.area`
//! in C++ and C#.

use crate::facts::Facts;
use crate::heavy::{FastMap, FastSet, field_child, for_each_child};
use crate::model::{
    Arg, AwaitFact, CallFact, ConcatFact, Container, FnSpan, IoKind, LoopFact, LoopKind, Scan, SearchFact,
};
use crate::smells::{SymCtx, evaluate};
use crate::text::{body_hash, end_line_of, line_of, one_line, push_unique, txt, u32_of};
use fa_core::graph::{CallSite, Effects, Import, LoopInfo, Param, Symbol, SymbolKind};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::num::NonZeroU16;
use tree_sitter::{LanguageRef, Node, TreeCursor};

#[derive(Clone, Copy)]
struct GenericFields {
    name: Option<NonZeroU16>,
    body: Option<NonZeroU16>,
    kind_type: Option<NonZeroU16>,
    value: Option<NonZeroU16>,
    argument: Option<NonZeroU16>,
    field: Option<NonZeroU16>,
    expression: Option<NonZeroU16>,
    operand: Option<NonZeroU16>,
    object: Option<NonZeroU16>,
    function: Option<NonZeroU16>,
    arguments: Option<NonZeroU16>,
    left: Option<NonZeroU16>,
    right: Option<NonZeroU16>,
    operator: Option<NonZeroU16>,
    condition: Option<NonZeroU16>,
    parameters: Option<NonZeroU16>,
    return_type: Option<NonZeroU16>,
    returns: Option<NonZeroU16>,
    receiver: Option<NonZeroU16>,
    result: Option<NonZeroU16>,
    declarator: Option<NonZeroU16>,
    pattern: Option<NonZeroU16>,
    macro_name: Option<NonZeroU16>,
    path: Option<NonZeroU16>,
}

impl GenericFields {
    fn new(lang: LanguageRef<'_>) -> Self {
        let f = |s: &str| lang.field_id_for_name(s);
        Self {
            name: f("name"),
            body: f("body"),
            kind_type: f("type"),
            value: f("value"),
            argument: f("argument"),
            field: f("field"),
            expression: f("expression"),
            operand: f("operand"),
            object: f("object"),
            function: f("function"),
            arguments: f("arguments"),
            left: f("left"),
            right: f("right"),
            operator: f("operator"),
            condition: f("condition"),
            parameters: f("parameters"),
            return_type: f("return_type"),
            returns: f("returns"),
            receiver: f("receiver"),
            result: f("result"),
            declarator: f("declarator"),
            pattern: f("pattern"),
            macro_name: f("macro"),
            path: f("path"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Dialect {
    Rust,
    C,
    Cpp,
    CSharp,
    Go,
    Java,
}
use Dialect::{C, CSharp, Cpp, Go, Java, Rust};

/// Adapters between a collection and the loop over it: `items.iter().enumerate()` walks `items`.
fn is_view(name: &str) -> bool {
    matches!(
        name,
        "iter"
            | "iter_mut"
            | "into_iter"
            | "enumerate"
            | "rev"
            | "chars"
            | "bytes"
            | "lines"
            | "keys"
            | "values"
            | "values_mut"
            | "copied"
            | "cloned"
            | "skip"
            | "step_by"
            | "windows"
            | "chunks"
            | "chunks_exact"
            | "par_iter"
            | "as_slice"
            | "as_ref"
            | "drain"
            | "peekable"
            | "zip"
            | "chain"
            | "stream"
            | "parallelStream"
            | "keySet"
            | "entrySet"
            | "ToList"
            | "ToArray"
            | "AsEnumerable"
            | "Skip"
            | "Reverse"
    )
}

fn is_function(d: Dialect, kind: &str) -> bool {
    match d {
        Rust => kind == "function_item",
        C | Cpp => kind == "function_definition",
        CSharp => matches!(kind, "method_declaration" | "constructor_declaration" | "local_function_statement"),
        Go => matches!(kind, "function_declaration" | "method_declaration"),
        Java => matches!(kind, "method_declaration" | "constructor_declaration"),
    }
}

fn is_closure(kind: &str) -> bool {
    matches!(kind, "closure_expression" | "lambda_expression" | "anonymous_method_expression" | "func_literal")
}

fn loop_kind(d: Dialect, kind: &str) -> Option<LoopKind> {
    match (d, kind) {
        (Rust, "for_expression") => Some(LoopKind::For),
        (Rust, "while_expression" | "loop_expression") => Some(LoopKind::While),
        (C | Cpp | CSharp | Go, "for_statement") => Some(LoopKind::For),
        (Cpp, "for_range_loop") | (CSharp, "foreach_statement") => Some(LoopKind::For),
        (C | Cpp | CSharp | Java, "while_statement" | "do_statement") => Some(LoopKind::While),
        (Java, "for_statement" | "enhanced_for_statement") => Some(LoopKind::For),
        _ => None,
    }
}

/// A type as it reads in a path: `Vec<T>` is `Vec`, `&mut Mesh` is `Mesh`.
fn type_name(text: &str) -> String {
    let text = text.trim().trim_start_matches('&').trim_start_matches("mut ").trim_start_matches("dyn ").trim();
    let end = text.find(['<', ' ', '\n']).unwrap_or(text.len());
    text[..end].rsplit("::").next().unwrap_or_default().to_string()
}

fn squeeze(text: &str) -> Cow<'_, str> {
    if text.bytes().any(|b| b.is_ascii_whitespace() || b >= 0x80) {
        Cow::Owned(text.chars().filter(|c| !c.is_whitespace()).collect())
    } else {
        Cow::Borrowed(text)
    }
}

/// A block that holds members, with the name it adds to theirs and whether they are methods.
fn container<'t>(d: Dialect, n: Node<'t>, src: &str, f: &GenericFields) -> Option<(Option<String>, Node<'t>, bool)> {
    let named = |id: Option<NonZeroU16>| field_child(n, id).map(|t| squeeze(txt(t, src)).into_owned());
    let (label, methods) = match (d, n.kind()) {
        (Rust, "impl_item") => (field_child(n, f.kind_type).map(|t| type_name(txt(t, src))), true),
        (Rust, "trait_item") => (named(f.name), true),
        (Rust, "mod_item") => (named(f.name), false),
        (Cpp, "class_specifier" | "struct_specifier") => (named(f.name), true),
        (Cpp, "namespace_definition") => (named(f.name).map(|n| n.replace("::", ".")), false),
        (CSharp, "class_declaration" | "struct_declaration" | "record_declaration" | "interface_declaration") => {
            (named(f.name), true)
        }
        (CSharp, "namespace_declaration") => (named(f.name), false),
        (Java, "class_declaration" | "interface_declaration" | "enum_declaration" | "record_declaration") => {
            (named(f.name), true)
        }
        _ => return None,
    };
    Some((label.filter(|l| !l.is_empty()), field_child(n, f.body)?, methods))
}

/// Nodes that never hold code of the project worth walking.
fn opaque(kind: &str) -> bool {
    matches!(kind, "macro_definition" | "line_comment" | "block_comment" | "comment" | "attribute_item")
}

fn separator(d: Dialect) -> &'static str {
    match d {
        Rust => "::",
        C | Cpp | CSharp | Go | Java => ".",
    }
}

fn identifiers(n: Node<'_>, src: &str, out: &mut Vec<String>) {
    if n.kind() == "identifier" {
        push_unique(out, txt(n, src).to_string());
    }
    for i in 0..n.named_child_count() {
        if let Some(child) = n.named_child(u32_of(i)) {
            identifiers(child, src, out);
        }
    }
}

/// `a`, `a.b`, `self.items`: a name or a path of fields, nothing computed.
fn plain_path(text: &str) -> bool {
    !text.is_empty()
        && text.split('.').all(|part| {
            !part.is_empty()
                && part.chars().all(|c| c.is_alphanumeric() || c == '_')
                && !part.starts_with(|c: char| c.is_ascii_digit())
        })
}

fn int_literal(text: &str) -> Option<i64> {
    let mut digits = String::new();
    for ch in text.chars() {
        if ch.is_ascii_digit() {
            digits.push(ch);
        } else if ch != '_' {
            break;
        }
    }
    (!digits.is_empty()).then(|| digits.parse().ok()).flatten()
}

/// The receiver and the member of `a.b`, `a->b`, `a.b` in each grammar.
fn member<'t>(n: Node<'t>, f: &GenericFields) -> Option<(Node<'t>, Node<'t>)> {
    match n.kind() {
        "field_expression" => {
            Some((field_child(n, f.value).or_else(|| field_child(n, f.argument))?, field_child(n, f.field)?))
        }
        "member_access_expression" => Some((field_child(n, f.expression)?, field_child(n, f.name)?)),
        "selector_expression" => Some((field_child(n, f.operand)?, field_child(n, f.field)?)),
        "field_access" => Some((field_child(n, f.object)?, field_child(n, f.field)?)),
        _ => None,
    }
}

/// What a loop walks.
#[derive(Default)]
struct Iterated {
    over: Option<String>,
    roots: Vec<String>,
    is_range: bool,
    small: bool,
}

fn iterated(mut n: Node<'_>, src: &str, f: &GenericFields) -> Iterated {
    let mut out = Iterated::default();
    identifiers(n, src, &mut out.roots);
    loop {
        match n.kind() {
            "reference_expression" | "pointer_expression" => {
                match field_child(n, f.value).or_else(|| field_child(n, f.argument)) {
                    Some(v) => n = v,
                    None => return out,
                }
            }
            "parenthesized_expression" => match n.named_child(0) {
                Some(v) => n = v,
                None => return out,
            },
            "call_expression" | "invocation_expression" => {
                let Some((receiver, name)) = field_child(n, f.function).and_then(|fn_node| member(fn_node, f)) else {
                    return out;
                };
                if !is_view(txt(name, src)) {
                    return out;
                }
                n = receiver;
            }
            // Java: `rows.stream()`, `byId.values()`.
            "method_invocation" => {
                let name = field_child(n, f.name).map(|m| txt(m, src)).unwrap_or_default();
                match field_child(n, f.object) {
                    Some(object) if is_view(name) => n = object,
                    _ => return out,
                }
            }
            "range_expression" => {
                out.is_range = true;
                let count = n.named_child_count();
                out.small = count == 2
                    && n.named_child(0).is_some_and(|b| b.kind() == "integer_literal")
                    && n.named_child(1)
                        .filter(|b| b.kind() == "integer_literal")
                        .and_then(|b| int_literal(txt(b, src)))
                        .is_some_and(|v| v <= 16);
                return out;
            }
            _ => {
                let raw = txt(n, src);
                let text = if raw.contains("->") { squeeze(raw).replace("->", ".") } else { squeeze(raw).into_owned() };
                if plain_path(&text) {
                    out.over = Some(text);
                }
                return out;
            }
        }
    }
}

/// A counting loop: `for (int i = 0; i < n; i++)`.
fn counted(node: Node<'_>, src: &str, f: &GenericFields) -> Iterated {
    let mut out = Iterated { is_range: true, ..Iterated::default() };
    if let Some(condition) = field_child(node, f.condition) {
        // What the count runs up to: `n` in `i < n`. The counter itself is the loop's own.
        let bound = field_child(condition, f.right);
        identifiers(bound.unwrap_or(condition), src, &mut out.roots);
        out.small = bound
            .filter(|b| b.kind().ends_with("_literal"))
            .and_then(|b| int_literal(txt(b, src)))
            .is_some_and(|v| v <= 16);
    }
    out
}

/// The callee as written, the name at its root and the method name of a method call.
fn callee(
    d: Dialect,
    call: Node<'_>,
    src: &str,
    f: &GenericFields,
) -> Option<(String, Option<String>, Option<String>)> {
    if call.kind() == "macro_invocation" {
        let name = field_child(call, f.macro_name)?;
        return Some((format!("{}!", txt(name, src)), None, None));
    }
    if call.kind() == "object_creation_expression" || call.kind() == "new_expression" {
        let raw = squeeze(txt(field_child(call, f.kind_type)?, src));
        let name = raw.split('<').next().unwrap_or(&raw).to_string();
        return Some((name.clone(), Some(name), None));
    }
    // Java: `orders.add(x)` and `helper(x)` are one kind of node.
    if call.kind() == "method_invocation" {
        let method = txt(field_child(call, f.name)?, src).to_string();
        let Some(object) = field_child(call, f.object) else {
            return Some((method.clone(), Some(method), None));
        };
        let receiver = squeeze(txt(object, src));
        let root = receiver.split('.').next().filter(|_| plain_path(&receiver)).map(str::to_string);
        let written = if plain_path(&receiver) { format!("{receiver}.{method}") } else { format!(".{method}") };
        return Some((written, root, Some(method)));
    }
    let fn_node = field_child(call, f.function)?;
    if let Some((value, field)) = member(fn_node, f) {
        let raw_method = squeeze(txt(field, src));
        let method = raw_method.split('<').next().unwrap_or(&raw_method).to_string();
        let raw_recv = squeeze(txt(value, src));
        let receiver = if raw_recv.contains("->") { raw_recv.replace("->", ".") } else { raw_recv.into_owned() };
        let root = receiver.split('.').next().filter(|_| plain_path(&receiver)).map(str::to_string);
        // A chain keeps only its last step: `rows.iter().map` reads `.map`.
        let written = if plain_path(&receiver) { format!("{receiver}.{method}") } else { format!(".{method}") };
        return Some((written, root, Some(method)));
    }
    let raw_text = squeeze(txt(fn_node, src));
    let text = match d {
        Rust => raw_text.split("::<").next().unwrap_or(&raw_text),
        _ => raw_text.split('<').next().unwrap_or(&raw_text),
    };
    let root = text.split("::").next().filter(|r| !r.is_empty()).map(str::to_string);
    (text.len() <= 120).then(|| (text.to_string(), root, None))
}

fn is_call(d: Dialect, kind: &str) -> bool {
    match d {
        Rust => matches!(kind, "call_expression" | "macro_invocation"),
        C | Go => kind == "call_expression",
        Cpp => matches!(kind, "call_expression" | "new_expression"),
        CSharp => matches!(kind, "invocation_expression" | "object_creation_expression"),
        Java => matches!(kind, "method_invocation" | "object_creation_expression"),
    }
}

/// How a callee touches the outside world. `name` has dots for every separator.
fn io_of(d: Dialect, name: &str) -> Option<IoKind> {
    let (quiet, read, heavy): (&[&str], &[&str], &[&str]) = match d {
        Rust => (
            &["println!", "print!", "eprintln!", "eprint!", "dbg!", "write!", "writeln!", ".flush", ".write_all"],
            &[
                "fs.read",
                "fs.read_to_string",
                "fs.read_dir",
                "fs.metadata",
                "File.open",
                ".read_to_string",
                ".read_to_end",
                ".read_line",
            ],
            &[
                "fs.write",
                "fs.remove_file",
                "fs.remove_dir_all",
                "fs.create_dir_all",
                "fs.create_dir",
                "fs.copy",
                "fs.rename",
                "File.create",
                "TcpStream.connect",
                "TcpListener.bind",
                "UdpSocket.bind",
                "Command.new",
                "reqwest.get",
                ".execute",
                ".send",
                ".spawn",
            ],
        ),
        C | Cpp => (
            &["printf", "fprintf", "puts", "putchar", "fputs", "fputc", "fwrite", "fflush", "perror"],
            &["fopen", "fread", "fgets", "fgetc", "getline", "fscanf", "scanf", "read", "stat"],
            &[
                "system",
                "popen",
                "send",
                "recv",
                "connect",
                "write",
                "remove",
                "rename",
                "sqlite3_exec",
                "sqlite3_step",
            ],
        ),
        Go => (
            &[
                "fmt.Println",
                "fmt.Printf",
                "fmt.Print",
                "fmt.Fprintf",
                "fmt.Fprintln",
                "log.Println",
                "log.Printf",
                ".Flush",
            ],
            &[
                "os.ReadFile",
                "os.Open",
                "os.ReadDir",
                "os.Stat",
                "ioutil.ReadFile",
                "ioutil.ReadAll",
                "io.ReadAll",
                ".ReadString",
                ".ReadLine",
            ],
            &[
                "os.WriteFile",
                "os.Create",
                "os.Remove",
                "os.RemoveAll",
                "os.Rename",
                "os.MkdirAll",
                "ioutil.WriteFile",
                "http.Get",
                "http.Post",
                ".Do",
                ".Query",
                ".QueryRow",
                ".Exec",
                ".QueryContext",
                ".ExecContext",
                "exec.Command",
            ],
        ),
        Java => (
            &[
                "System.out.println",
                "System.out.print",
                "System.out.printf",
                "System.err.println",
                ".println",
                ".flush",
            ],
            &[
                "Files.readString",
                "Files.readAllLines",
                "Files.readAllBytes",
                "Files.lines",
                "Files.exists",
                "Files.list",
                "Files.newBufferedReader",
                ".readLine",
                ".readAllBytes",
            ],
            &[
                "Files.write",
                "Files.writeString",
                "Files.delete",
                "Files.copy",
                "Files.move",
                "Files.createDirectories",
                ".executeQuery",
                ".executeUpdate",
                ".execute",
                ".send",
                ".exec",
                ".openConnection",
            ],
        ),
        CSharp => (
            &["Console.WriteLine", "Console.Write", "Debug.WriteLine", ".WriteLine", ".Flush"],
            &[
                "File.ReadAllText",
                "File.ReadAllLines",
                "File.ReadAllBytes",
                "File.ReadLines",
                "File.OpenRead",
                "File.Exists",
                "Directory.GetFiles",
                ".ReadToEnd",
                ".ReadLine",
            ],
            &[
                "File.WriteAllText",
                "File.WriteAllLines",
                "File.WriteAllBytes",
                "File.AppendAllText",
                "File.Delete",
                "File.Copy",
                "Process.Start",
                ".GetAsync",
                ".PostAsync",
                ".SendAsync",
                ".GetStringAsync",
                ".ExecuteReader",
                ".ExecuteNonQuery",
                ".ExecuteScalar",
                ".SaveChanges",
                ".SaveChangesAsync",
            ],
        ),
    };
    let hit = |list: &[&str]| {
        list.iter().any(|p| {
            name == *p
                || (p.starts_with('.') && name.ends_with(p))
                || name.strip_suffix(p).is_some_and(|rest| rest.ends_with('.'))
        })
    };
    if hit(quiet) {
        Some(IoKind::Quiet)
    } else if hit(read) {
        Some(IoKind::Read)
    } else if hit(heavy) {
        Some(IoKind::Heavy)
    } else {
        None
    }
}

fn nondeterministic(d: Dialect, name: &str) -> bool {
    let list: &[&str] = match d {
        Rust => &["Instant.now", "SystemTime.now", "env.var", "env.args", "env.vars", "thread_rng", "random"],
        C | Cpp => &["rand", "random", "time", "clock", "getenv", "gettimeofday", "clock_gettime", "now"],
        CSharp => &["Guid.NewGuid", "Stopwatch.StartNew", "Environment.GetEnvironmentVariable", ".Next", ".NextDouble"],
        Java => &[
            "System.currentTimeMillis",
            "System.nanoTime",
            "System.getenv",
            "Math.random",
            "Instant.now",
            "LocalDateTime.now",
            "LocalDate.now",
            "UUID.randomUUID",
            ".nextInt",
            ".nextDouble",
            ".nextLong",
        ],
        Go => &[
            "time.Now",
            "time.Since",
            "os.Getenv",
            "os.Args",
            "rand.Intn",
            "rand.Int",
            "rand.Float64",
            "rand.Perm",
            "rand.Shuffle",
        ],
    };
    name.starts_with("rand.")
        || list.iter().any(|p| {
            name == *p
                || (p.starts_with('.') && name.ends_with(p))
                || name.strip_suffix(p).is_some_and(|rest| rest.ends_with('.'))
        })
}

/// What a declared type or a constructor says a name holds.
fn container_of(text: &str) -> Option<Container> {
    let text = text.trim().trim_start_matches("const ").trim_start_matches('&').trim_start_matches("mut ").trim();
    if text.starts_with('[') || text.ends_with("[]") {
        return Some(Container::List);
    }
    let text = text.strip_prefix("new ").unwrap_or(text);
    let head = text.split(['<', '(', '!', '[', '{', ' ', '&', '*']).next().unwrap_or(text);
    let head = ["::new", "::with_capacity", "::default", "::from"].iter().fold(head, |h, s| h.trim_end_matches(s));
    match head.rsplit([':', '.']).next().unwrap_or(head) {
        "HashSet" | "BTreeSet" | "FxHashSet" | "IndexSet" | "unordered_set" | "set" | "SortedSet" | "Set"
        | "TreeSet" | "LinkedHashSet" => Some(Container::Set),
        "HashMap"
        | "BTreeMap"
        | "FxHashMap"
        | "IndexMap"
        | "unordered_map"
        | "map"
        | "Dictionary"
        | "SortedDictionary"
        | "ConcurrentDictionary"
        | "Map"
        | "TreeMap"
        | "LinkedHashMap"
        | "ConcurrentHashMap" => Some(Container::Dict),
        "VecDeque" | "deque" | "Queue" | "LinkedList" | "list" | "ArrayDeque" | "Deque" => Some(Container::Deque),
        "Vec" | "vec" | "vector" | "List" | "ArrayList" | "Collection" | "IList" | "IEnumerable" | "IReadOnlyList"
        | "array" | "span" => Some(Container::List),
        "String" | "str" | "string" | "string_view" => Some(Container::Str),
        _ => None,
    }
}

/// The parts of a function definition, whatever the grammar calls them.
struct Parts<'t> {
    name: String,
    /// Names in front of it when the definition sits outside its class: `Mesh` in `Mesh::area`.
    owner: Vec<String>,
    body: Node<'t>,
    parameters: Option<Node<'t>>,
    returns: Option<String>,
}

fn parts<'t>(d: Dialect, node: Node<'t>, src: &str, f: &GenericFields) -> Option<Parts<'t>> {
    match d {
        Rust | CSharp | Java => {
            let body = field_child(node, f.body).or_else(|| {
                (0..node.named_child_count())
                    .find_map(|i| node.named_child(u32_of(i)).filter(|n| n.kind() == "arrow_expression_clause"))
            })?;
            let returns = [f.return_type, f.returns, f.kind_type]
                .into_iter()
                .find_map(|id| field_child(node, id))
                .map(|t| one_line(txt(t, src), 120))
                .filter(|t| t != "void");
            Some(Parts {
                name: txt(field_child(node, f.name)?, src).to_string(),
                owner: Vec::new(),
                body,
                parameters: field_child(node, f.parameters),
                returns,
            })
        }
        Go => {
            // A method names its type in front: `func (s *Shop) Total()` is `Shop.Total`.
            let owner = field_child(node, f.receiver)
                .and_then(|list| {
                    (0..list.named_child_count())
                        .find_map(|i| list.named_child(u32_of(i)).and_then(|p| field_child(p, f.kind_type)))
                })
                .map(|t| squeeze(txt(t, src)).trim_start_matches('*').split('[').next().unwrap_or_default().to_string())
                .filter(|t| !t.is_empty());
            Some(Parts {
                name: txt(field_child(node, f.name)?, src).to_string(),
                owner: owner.into_iter().collect(),
                body: field_child(node, f.body)?,
                parameters: field_child(node, f.parameters),
                returns: field_child(node, f.result).map(|t| one_line(txt(t, src), 120)),
            })
        }
        C | Cpp => {
            let body = field_child(node, f.body)?;
            let mut at = field_child(node, f.declarator)?;
            while at.kind() != "function_declarator" {
                at = field_child(at, f.declarator).or_else(|| at.named_child(0))?;
            }
            let written = squeeze(txt(field_child(at, f.declarator)?, src));
            let mut path: Vec<String> =
                written.split("::").map(|p| p.split('<').next().unwrap_or(p).to_string()).collect();
            let name = path.pop().filter(|n| !n.is_empty())?;
            let returns = field_child(node, f.kind_type).map(|t| one_line(txt(t, src), 120)).filter(|t| t != "void");
            Some(Parts { name, owner: path, body, parameters: field_child(at, f.parameters), returns })
        }
    }
}

/// True when one of the words in front of the definition is `word` (`static`, `public`, `async`).
fn modifier(node: Node<'_>, src: &str, word: &str) -> bool {
    (0..node.child_count()).any(|i| {
        node.child(i).is_some_and(|n| {
            matches!(
                n.kind(),
                "modifier" | "modifiers" | "storage_class_specifier" | "function_modifiers" | "visibility_modifier"
            ) && txt(n, src).split_whitespace().any(|w| w == word || (word == "pub" && w.starts_with("pub")))
        })
    })
}

struct State<'t> {
    /// The counter of each counting loop, by loop index.
    counters: FastMap<usize, String>,
    scan: Scan,
    stack: Vec<usize>,
    effects: Effects,
    nested: Vec<Node<'t>>,
    params: Vec<String>,
    has_self: bool,
    /// The callee of each call as written, in the order of `scan.calls`.
    written: Vec<String>,
}

struct Walker<'a> {
    src: &'a str,
    d: Dialect,
    f: GenericFields,
    symbols: Vec<Symbol>,
    spans: Vec<FnSpan>,
}

impl<'a> Walker<'a> {
    fn collect<'t>(&mut self, _node: Node<'t>, scope: &[String], member: bool, walk: &mut TreeCursor<'t>) {
        let mut attributes: Vec<Node<'t>> = Vec::new();
        for_each_child(walk, true, |child, walk| {
            let kind = child.kind();
            if kind == "attribute_item" {
                attributes.push(child);
                return;
            }
            if is_function(self.d, kind) {
                self.function(child, scope, member, &attributes);
            } else if let Some((label, body, methods)) = container(self.d, child, self.src, &self.f) {
                let mut inner = scope.to_vec();
                inner.extend(label);
                let mut body_walk = body.walk();
                self.collect(body, &inner, methods, &mut body_walk);
            } else if !opaque(kind) {
                self.collect(child, scope, member, walk);
            }
            attributes.clear();
        });
    }

    fn params(&self, list: Option<Node<'_>>) -> (Vec<Param>, bool) {
        let mut out = Vec::new();
        let mut has_self = false;
        let Some(list) = list else { return (out, false) };
        let src = self.src;
        let f = &self.f;
        for i in 0..list.named_child_count() {
            let Some(p) = list.named_child(u32_of(i)) else { continue };
            match p.kind() {
                "self_parameter" => has_self = true,
                // Rust, C# and Java.
                "parameter" | "formal_parameter" | "spread_parameter" => {
                    let name = field_child(p, f.pattern).or_else(|| field_child(p, f.name));
                    let name = name.map(|n| txt(n, src)).unwrap_or_default();
                    let name = name.trim_start_matches("mut ").trim().to_string();
                    let type_hint = field_child(p, f.kind_type).map(|t| one_line(txt(t, src), 120));
                    if name == "self" {
                        has_self = true;
                    } else if !name.is_empty() {
                        out.push(Param { name, type_hint, ..Param::default() });
                    }
                }
                // Go: `a, b []Order` gives one type to several names.
                "parameter_declaration" | "variadic_parameter_declaration" if self.d == Go => {
                    let type_hint = field_child(p, f.kind_type).map(|t| one_line(txt(t, src), 120));
                    let mut names = p.walk();
                    for name in p.children_by_field_name("name", &mut names) {
                        let name = txt(name, src).to_string();
                        if name != "_" {
                            out.push(Param { name, type_hint: type_hint.clone(), ..Param::default() });
                        }
                    }
                }
                // C and C++: the name is the innermost identifier of the declarator.
                "parameter_declaration" | "optional_parameter_declaration" => {
                    let mut names = Vec::new();
                    if let Some(declarator) = field_child(p, f.declarator) {
                        identifiers(declarator, src, &mut names);
                    }
                    let Some(name) = names.pop() else { continue };
                    let whole = one_line(txt(p, src), 160);
                    let type_hint = whole.rfind(&name).map(|at| whole[..at].trim().to_string());
                    out.push(Param { name, type_hint, ..Param::default() });
                }
                _ => {}
            }
        }
        (out, has_self)
    }

    fn function<'t>(&mut self, node: Node<'t>, scope: &[String], member: bool, attributes: &[Node<'t>]) {
        let src = self.src;
        let Some(found) = parts(self.d, node, src, &self.f) else { return };
        let simple = found.name.clone();
        let mut path = scope.to_vec();
        path.extend(found.owner.iter().cloned());
        path.push(simple.clone());
        let qualified = path.join(separator(self.d));
        let (params, receiver) = self.params(found.parameters);
        let is_static = modifier(node, src, "static");
        let member = member || !found.owner.is_empty();
        let has_self = match self.d {
            Rust => receiver,
            C => false,
            Cpp | CSharp | Java => member && !is_static,
            Go => member,
        };
        let exported = match self.d {
            Rust => modifier(node, src, "pub"),
            C | Cpp => !is_static,
            CSharp | Java => modifier(node, src, "public"),
            Go => simple.starts_with(char::is_uppercase),
        };
        let mut decorators: Vec<String> = attributes.iter().map(|a| one_line(txt(*a, src), 120)).collect();
        for i in 0..node.named_child_count() {
            if let Some(a) = node.named_child(u32_of(i))
                && a.kind() == "attribute_list"
            {
                decorators.push(one_line(txt(a, src), 120));
            }
        }
        let outer_start = attributes.first().map_or(node.start_byte(), |a| a.start_byte());

        let mut st = State {
            scan: Scan::default(),
            stack: Vec::new(),
            effects: Effects::default(),
            nested: Vec::new(),
            params: params.iter().map(|p| p.name.clone()).collect(),
            has_self,
            written: Vec::new(),
            counters: FastMap::default(),
        };
        for p in &params {
            if let Some(kind) = p.type_hint.as_deref().and_then(container_of) {
                st.scan.note_container(&p.name, Some(kind));
                if kind == Container::Str {
                    st.scan.string_vars.insert(p.name.clone(), line_of(node));
                }
            }
        }
        let mut fn_walk = found.body.walk();
        self.scan(found.body, &mut fn_walk, &mut st);
        st.scan.has_return_value = found.returns.is_some();

        let mut sym = Symbol {
            name: qualified.clone(),
            kind: match (member, has_self) {
                (true, true) => SymbolKind::Method,
                (true, false) => SymbolKind::StaticMethod,
                _ => SymbolKind::Function,
            },
            line: line_of(node),
            end_line: end_line_of(node),
            returns: found.returns,
            is_async: modifier(node, src, "async"),
            exported,
            body_hash: body_hash(txt(node, src)),
            ..Symbol::default()
        };
        let no_containers = HashMap::new();
        let ctx = SymCtx {
            js: false,
            simple_name: &simple,
            decorators: &decorators,
            params: &params,
            self_name: has_self.then_some(if self.d == Rust { "self" } else { "this" }),
            line: sym.line,
            module_containers: &no_containers,
            // The repeated-work rule needs to know every call is pure: not known here.
            stateless: false,
        };
        sym.smells = evaluate(&st.scan, &ctx);
        sym.calls = std::mem::take(&mut st.written)
            .into_iter()
            .zip(std::mem::take(&mut st.scan.calls))
            .map(|(written, c)| CallSite {
                callee: written,
                line: c.line,
                loop_depth: u8::try_from(c.loops.len()).unwrap_or(u8::MAX),
                awaited: c.awaited,
                resolved: None,
            })
            .collect();
        sym.loops = std::mem::take(&mut st.scan.loops)
            .into_iter()
            .map(|l| LoopInfo {
                line: l.line,
                end_line: l.end_line,
                depth: l.depth,
                over: l.over,
                polls: l.kind == LoopKind::While || l.exits_early,
            })
            .collect();
        sym.params = params;
        sym.decorators = decorators;
        sym.effects = st.effects;
        self.symbols.push(sym);
        self.spans.push(FnSpan {
            name: qualified,
            line: line_of(node),
            node: node.byte_range(),
            outer: outer_start..node.end_byte(),
        });

        // Functions written inside this one.
        for function in st.nested {
            self.function(function, &path, false, &[]);
        }
    }

    fn push_loop(&self, st: &mut State<'_>, node: Node<'_>, kind: LoopKind, it: Iterated, bound: &[String]) -> usize {
        let bound_set: HashSet<String> = bound.iter().cloned().collect();
        let parent = st.stack.last().copied();
        let depth = u8::try_from(st.stack.len() + 1).unwrap_or(u8::MAX);
        let header = one_line(txt(node, self.src).lines().next().unwrap_or(""), 120);
        st.scan.loops.push(LoopFact {
            kind,
            line: line_of(node),
            end_line: end_line_of(node),
            depth,
            parent,
            over: it.over,
            over_roots: it.roots,
            small_range: it.small,
            is_range: it.is_range,
            bound: bound_set,
            exits_early: false,
            header,
        });
        st.scan.loops.len() - 1
    }

    fn bind(st: &mut State, names: &[String]) {
        for name in names {
            *st.scan.bound.entry(name.clone()).or_insert(0) += 1;
            for &i in &st.stack {
                if let Some(l) = st.scan.loops.get_mut(i) {
                    l.bound.insert(name.clone());
                }
            }
        }
    }

    /// The name at the root of an assigned or mutated place: `rows` in `rows[i].x`.
    fn place_root(&self, mut n: Node<'_>) -> Option<(String, String)> {
        let whole = one_line(txt(n, self.src), 80);
        loop {
            match n.kind() {
                "identifier" | "self" | "this" | "this_expression" => {
                    return Some((txt(n, self.src).to_string(), whole));
                }
                "field_expression"
                | "index_expression"
                | "unary_expression"
                | "parenthesized_expression"
                | "reference_expression"
                | "try_expression"
                | "subscript_expression"
                | "pointer_expression"
                | "member_access_expression"
                | "field_access"
                | "array_access"
                | "selector_expression"
                | "element_access_expression" => {
                    let f = &self.f;
                    n = [f.value, f.argument, f.expression, f.operand]
                        .into_iter()
                        .find_map(|id| field_child(n, id))
                        .or_else(|| n.named_child(0))?;
                }
                _ => return None,
            }
        }
    }

    fn written(&self, st: &mut State<'_>, place: Node<'_>) {
        let Some((root, whole)) = self.place_root(place) else { return };
        if (root == "self" || root == "this") && st.has_self {
            push_unique(&mut st.effects.writes_self, whole);
        } else if st.params.contains(&root) && !st.scan.bound.contains_key(&root) {
            // Assigning the parameter itself changes a local copy; writing through it does not.
            if whole != root || self.d == Rust {
                push_unique(&mut st.effects.mutates_params, whole);
            }
        } else if root.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_') && root.len() > 1 {
            push_unique(&mut st.effects.writes_global, root);
        }
    }

    /// Names a declaration binds, with what each holds when the type or the value says so.
    fn declared(&self, node: Node<'_>, st: &mut State<'_>) {
        let src = self.src;
        let f = &self.f;
        let mut names = Vec::new();
        let type_text = field_child(node, f.kind_type).map(|t| txt(t, src));
        match node.kind() {
            // Go: `seen := make(map[int]bool)` and `var found []Order`.
            "short_var_declaration" | "var_spec" => {
                for field in ["left", "name"] {
                    let mut c = node.walk();
                    for target in node.children_by_field_name(field, &mut c) {
                        identifiers(target, src, &mut names);
                    }
                }
                let value = field_child(node, f.right).or_else(|| field_child(node, f.value));
                let value = value.map(|v| txt(v, src).trim());
                if let [name] = names.as_slice() {
                    let text = value.map(|v| v.strip_prefix("make(").unwrap_or(v));
                    let kind = type_text
                        .and_then(container_of)
                        .or_else(|| text.and_then(container_of))
                        .or_else(|| value.filter(|v| v.starts_with('"') || v.starts_with('`')).map(|_| Container::Str));
                    self.holds(st, name, kind, node);
                }
            }
            "let_declaration" => {
                if let Some(pattern) = field_child(node, f.pattern) {
                    identifiers(pattern, src, &mut names);
                }
                let value = field_child(node, f.value).map(|v| txt(v, src));
                if let [name] = names.as_slice() {
                    self.holds(
                        st,
                        name,
                        type_text.and_then(container_of).or_else(|| value.and_then(container_of)),
                        node,
                    );
                }
            }
            // C, C++ and C#: one type, then one or more declarators.
            _ => {
                for i in 0..node.named_child_count() {
                    let Some(declarator) = node.named_child(u32_of(i)) else { continue };
                    let (target, value) = match declarator.kind() {
                        "init_declarator" => (field_child(declarator, f.declarator), field_child(declarator, f.value)),
                        "variable_declarator" => {
                            let name = field_child(declarator, f.name).or_else(|| declarator.named_child(0));
                            let count = declarator.named_child_count();
                            (name, (count > 1).then(|| declarator.named_child(u32_of(count - 1))).flatten())
                        }
                        "identifier" | "pointer_declarator" | "array_declarator" | "reference_declarator" => {
                            (Some(declarator), None)
                        }
                        _ => continue,
                    };
                    let mut found = Vec::new();
                    if let Some(target) = target {
                        identifiers(target, src, &mut found);
                    }
                    let Some(name) = found.first().cloned() else { continue };
                    let is_array = target.is_some_and(|t| t.kind() == "array_declarator");
                    let kind = if is_array {
                        Some(Container::List)
                    } else {
                        type_text
                            .filter(|t| *t != "var" && *t != "auto")
                            .and_then(container_of)
                            .or_else(|| value.map(|v| txt(v, src)).and_then(container_of))
                    };
                    self.holds(st, &name, kind, node);
                    names.push(name);
                }
            }
        }
        Self::bind(st, &names);
    }

    fn holds(&self, st: &mut State<'_>, name: &str, kind: Option<Container>, at: Node<'_>) {
        st.scan.note_container(name, kind);
        if kind == Some(Container::Str) {
            st.scan.string_vars.insert(name.to_string(), line_of(at));
        }
    }

    fn scan<'t>(&self, node: Node<'t>, walk: &mut TreeCursor<'t>, st: &mut State<'t>) {
        let src = self.src;
        let f = &self.f;
        let kind = node.kind();
        if matches!(kind, "line_comment" | "block_comment" | "comment") {
            return;
        }
        if is_function(self.d, kind) {
            st.nested.push(node);
            return;
        }
        if let Some(lk) = loop_kind(self.d, kind) {
            let mut bound = Vec::new();
            // Go writes every loop `for`: the clause tells a walk over a collection, a count
            // and a loop on a condition apart.
            let clause = if self.d == Go {
                (0..node.named_child_count()).find_map(|i| {
                    node.named_child(u32_of(i)).filter(|n| matches!(n.kind(), "range_clause" | "for_clause"))
                })
            } else {
                None
            };
            let lk = if self.d == Go && clause.is_none() { LoopKind::While } else { lk };
            let outer = node;
            let node = clause.unwrap_or(node);
            let counting = if self.d == Go { node.kind() == "for_clause" } else { kind == "for_statement" };
            let source = field_child(node, f.value).or_else(|| field_child(node, f.right));
            let it = match source {
                Some(value) => {
                    let mut vw = value.walk();
                    self.scan(value, &mut vw, st);
                    iterated(value, src, f)
                }
                None if counting => {
                    // `j < i` under `for i`: the outer counter is a size here, not an item, so the
                    // pair of loops still visits every pair.
                    let mut it = counted(node, src, f);
                    it.roots.retain(|root| !st.stack.iter().any(|l| st.counters.get(l) == Some(root)));
                    it
                }
                None => Iterated::default(),
            };
            let counter = (source.is_none() && counting)
                .then(|| field_child(node, f.condition).and_then(|c| field_child(c, f.left)))
                .flatten()
                .filter(|left| left.kind() == "identifier")
                .map(|left| txt(left, src).to_string());
            for field in ["pattern", "left", "declarator", "initializer", "name", "init"] {
                if let Some(pattern) = node.child_by_field_name(field) {
                    identifiers(pattern, src, &mut bound);
                }
            }
            let i = self.push_loop(st, outer, lk, it, &bound);
            if let Some(counter) = counter {
                st.counters.insert(i, counter);
            }
            st.stack.push(i);
            Self::bind(st, &bound);
            let mut clause_walk = (outer.id() != node.id()).then(|| node.walk());
            for_each_child(walk, true, |part, walk| {
                if part.id() == node.id()
                    && outer.id() != node.id()
                    && let Some(inner) = clause_walk.as_mut()
                {
                    // The clause of a Go loop: everything in it but what is walked.
                    for_each_child(inner, true, |piece, _w| {
                        if source.is_none_or(|s| s.id() != piece.id()) {
                            let mut pw = piece.walk();
                            self.scan(piece, &mut pw, st);
                        }
                    });
                } else if source.is_none_or(|s| s.id() != part.id()) {
                    self.scan(part, walk, st);
                }
            });
            st.stack.pop();
            return;
        }
        match kind {
            "break_expression" | "break_statement" => {
                if let Some(l) = st.stack.last().and_then(|&i| st.scan.loops.get_mut(i)) {
                    l.exits_early = true;
                }
            }
            "return_expression" | "return_statement" => {
                for &i in &st.stack {
                    if let Some(l) = st.scan.loops.get_mut(i) {
                        l.exits_early = true;
                    }
                }
            }
            "let_declaration"
            | "declaration"
            | "variable_declaration"
            | "local_variable_declaration"
            | "short_var_declaration"
            | "var_spec" => self.declared(node, st),
            "inc_statement" | "dec_statement" => {
                if let Some(place) = node.named_child(0) {
                    self.written(st, place);
                }
            }
            "assignment_expression" | "compound_assignment_expr" | "assignment_statement" => {
                if let Some(left) = field_child(node, f.left) {
                    // Go assigns a list: `a, b = b, a`.
                    if left.kind() == "expression_list" {
                        for i in 0..left.named_child_count() {
                            if let Some(place) = left.named_child(u32_of(i)) {
                                self.written(st, place);
                            }
                        }
                    } else {
                        self.written(st, left);
                    }
                    // Text built piece by piece: every `+=` copies what is already there.
                    let name = txt(left, src);
                    let adds = field_child(node, f.operator).is_some_and(|o| txt(o, src) == "+=");
                    if matches!(self.d, CSharp | Go | Java)
                        && adds
                        && st.scan.string_vars.contains_key(name)
                        && !st.stack.is_empty()
                    {
                        st.scan.concats.push(ConcatFact {
                            line: line_of(node),
                            loops: st.stack.clone(),
                            name: name.to_string(),
                            source: one_line(txt(node, src), 120),
                        });
                    }
                }
            }
            "update_expression" | "postfix_unary_expression" | "prefix_unary_expression" => {
                let place = field_child(node, f.argument).or_else(|| node.named_child(0));
                let text = txt(node, src);
                if let Some(place) = place.filter(|_| text.contains("++") || text.contains("--")) {
                    self.written(st, place);
                }
            }
            "field_expression" | "member_access_expression" | "field_access" => {
                let on_self =
                    member(node, f).is_some_and(|(v, _)| matches!(v.kind(), "self" | "this" | "this_expression"));
                if on_self && st.has_self {
                    push_unique(&mut st.effects.reads_self, one_line(txt(node, src), 80));
                }
            }
            "await_expression" if !st.stack.is_empty() => st.scan.awaits.push(AwaitFact {
                line: line_of(node),
                loops: st.stack.clone(),
                source: one_line(txt(node, src), 120),
            }),
            _ => {}
        }
        if is_call(self.d, kind) {
            self.call(node, walk, st);
            return;
        }
        if node.named_child_count() > 0 {
            for_each_child(walk, true, |child, walk| {
                self.scan(child, walk, st);
            });
        }
    }

    fn call<'t>(&self, node: Node<'t>, walk: &mut TreeCursor<'t>, st: &mut State<'t>) {
        let src = self.src;
        let f = &self.f;
        let Some((written, root, method)) = callee(self.d, node, src, f) else {
            for_each_child(walk, true, |child, walk| {
                self.scan(child, walk, st);
            });
            return;
        };
        let per_item = method.as_deref().is_some_and(is_callback_method);
        let mut args: Vec<Arg> = Vec::new();
        let mut closures: Vec<usize> = Vec::new();
        let list = field_child(node, f.arguments);
        if let Some(list) = list {
            let count = list.named_child_count();
            if count <= 16 {
                for i in 0..count {
                    let Some(outer) = list.named_child(u32_of(i)) else { continue };
                    // C# wraps each argument in a node of its own.
                    let a = if outer.kind() == "argument" { outer.named_child(0).unwrap_or(outer) } else { outer };
                    let text = one_line(txt(a, src), 80);
                    let mut roots = Vec::new();
                    identifiers(a, src, &mut roots);
                    let func = is_closure(a.kind());
                    if per_item && func {
                        closures.push(a.id());
                    }
                    args.push(Arg {
                        literal: a.kind().ends_with("_literal"),
                        is_str: matches!(a.kind(), "string_literal" | "raw_string_literal" | "verbatim_string_literal"),
                        int: matches!(a.kind(), "integer_literal" | "number_literal" | "decimal_integer_literal")
                            .then(|| int_literal(&text))
                            .flatten(),
                        text,
                        roots,
                        func,
                    });
                }
            } else {
                let mut c = list.walk();
                for outer in list.named_children(&mut c) {
                    let a = if outer.kind() == "argument" { outer.named_child(0).unwrap_or(outer) } else { outer };
                    let text = one_line(txt(a, src), 80);
                    let mut roots = Vec::new();
                    identifiers(a, src, &mut roots);
                    let func = is_closure(a.kind());
                    if per_item && func {
                        closures.push(a.id());
                    }
                    args.push(Arg {
                        literal: a.kind().ends_with("_literal"),
                        is_str: matches!(a.kind(), "string_literal" | "raw_string_literal" | "verbatim_string_literal"),
                        int: matches!(a.kind(), "integer_literal" | "number_literal" | "decimal_integer_literal")
                            .then(|| int_literal(&text))
                            .flatten(),
                        text,
                        roots,
                        func,
                    });
                }
            }
        }
        let dotted = if written.contains("::") { written.replace("::", ".") } else { written.clone() };
        let io = io_of(self.d, &dotted);
        if io.is_some() {
            push_unique(&mut st.effects.io, written.clone());
        }
        if nondeterministic(self.d, &dotted) {
            push_unique(&mut st.effects.nondeterministic, written.clone());
        }
        let function = field_child(node, f.function);
        let receiver = function
            .and_then(|fn_node| member(fn_node, f))
            .map(|(value, _)| value)
            .or_else(|| field_child(node, f.object));
        if let (Some(m), Some(receiver)) = (method.as_deref(), receiver)
            && is_mutating_method(m)
        {
            self.written(st, receiver);
        }
        // `list.contains(x)` in a loop walks the list every time; so does `std::find` over it.
        let searched: Option<String> = match method.as_deref() {
            // Go: the collection is the first argument.
            _ if matches!(dotted.as_str(), "slices.Contains" | "slices.Index") => args.first().map(|a| a.text.clone()),
            Some("contains" | "Contains" | "IndexOf" | "indexOf") => {
                written.rsplit_once('.').map(|(r, _)| r.to_string())
            }
            None if matches!(dotted.as_str(), "std.find" | "find" | "std.count" | "std.find_if") => args
                .first()
                .and_then(|a| a.text.strip_suffix(".begin()").or_else(|| a.text.strip_suffix(".cbegin()")))
                .map(str::to_string),
            _ => None,
        };
        if let Some(collection) = searched.filter(|c| !c.is_empty() && plain_path(c) && !st.stack.is_empty()) {
            let first = collection.split('.').next().unwrap_or_default().to_string();
            let known = st.scan.containers.get(&first).copied();
            if known == Some(Container::List) && !st.scan.mixed.contains(&first) && collection == first {
                st.scan.searches.push(SearchFact {
                    line: line_of(node),
                    loops: st.stack.clone(),
                    collection,
                    collection_root: first,
                    needle_is_str: args.last().is_some_and(|a| a.is_str),
                    source: one_line(txt(node, src), 120),
                });
            }
        }
        // The rules spell a sort `x.sort`.
        let sorts = method.as_deref().is_some_and(is_sort_method) || is_sort_method(&dotted);
        let for_rules = if sorts { format!("{}.sort", root.as_deref().unwrap_or("it")) } else { written.clone() };
        st.scan.calls.push(CallFact {
            canon: if sorts { for_rules.clone() } else { dotted },
            callee: for_rules,
            line: line_of(node),
            loops: st.stack.clone(),
            awaited: node.parent().is_some_and(|p| p.kind() == "await_expression"),
            args,
            root: if sorts { root.clone().or(Some("it".to_string())) } else { root },
            recv_literal: false,
            io,
            is_new: matches!(node.kind(), "object_creation_expression" | "new_expression"),
            source: one_line(txt(node, src), 120),
            once: false,
        });
        st.written.push(written);

        // The receiver and the plain arguments run where the call is; a function handed to a
        // per-item method runs once per item.
        for_each_child(walk, true, |child, walk| {
            if child.kind() == "token_tree" {
                return;
            }
            if list.is_none_or(|l| l.id() != child.id()) {
                self.scan(child, walk, st);
                return;
            }
            for_each_child(walk, true, |outer, walk| {
                if outer.kind() == "argument" {
                    for_each_child(walk, true, |arg, walk| {
                        self.scan_call_arg(node, arg, receiver, per_item, &closures, walk, st);
                    });
                } else {
                    self.scan_call_arg(node, outer, receiver, per_item, &closures, walk, st);
                }
            });
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn scan_call_arg<'t>(
        &self,
        node: Node<'t>,
        arg: Node<'t>,
        receiver: Option<Node<'t>>,
        per_item: bool,
        closures: &[usize],
        walk: &mut TreeCursor<'t>,
        st: &mut State<'t>,
    ) {
        let src = self.src;
        let f = &self.f;
        if !(per_item && closures.contains(&arg.id())) {
            self.scan(arg, walk, st);
            return;
        }
        let it = receiver.map(|r| iterated(r, src, f)).unwrap_or_default();
        let mut bound = Vec::new();
        if let Some(parameters) = field_child(arg, f.parameters) {
            identifiers(parameters, src, &mut bound);
        }
        let i = self.push_loop(st, node, LoopKind::Callback, it, &bound);
        st.stack.push(i);
        Self::bind(st, &bound);
        if let Some(body) = field_child(arg, f.body) {
            let mut bw = body.walk();
            self.scan(body, &mut bw, st);
        }
        st.stack.pop();
    }
}

#[inline]
fn is_mutating_method(m: &str) -> bool {
    matches!(
        m,
        "push"
            | "push_str"
            | "push_front"
            | "pop"
            | "pop_front"
            | "insert"
            | "remove"
            | "swap_remove"
            | "extend"
            | "extend_from_slice"
            | "append"
            | "clear"
            | "truncate"
            | "resize"
            | "retain"
            | "dedup"
            | "drain"
            | "sort"
            | "sort_by"
            | "sort_by_key"
            | "sort_unstable"
            | "sort_unstable_by"
            | "sort_unstable_by_key"
            | "reverse"
            | "fill"
            | "swap"
            | "copy_from_slice"
            | "clone_from"
            | "entry"
            | "get_mut"
            | "iter_mut"
            | "as_mut"
            | "take"
            | "replace"
            | "set"
            | "push_back"
            | "emplace_back"
            | "emplace"
            | "pop_back"
            | "erase"
            | "assign"
            | "add"
            | "addAll"
            | "put"
            | "putAll"
            | "removeIf"
            | "offer"
            | "poll"
            | "Add"
            | "AddRange"
            | "Remove"
            | "RemoveAt"
            | "RemoveAll"
            | "Clear"
            | "Insert"
            | "Sort"
            | "Reverse"
            | "Enqueue"
            | "Dequeue"
            | "Push"
            | "Pop"
            | "Append"
    )
}

#[inline]
fn is_callback_method(m: &str) -> bool {
    matches!(
        m,
        "for_each"
            | "map"
            | "filter"
            | "filter_map"
            | "flat_map"
            | "fold"
            | "any"
            | "all"
            | "find"
            | "find_map"
            | "position"
            | "take_while"
            | "skip_while"
            | "inspect"
            | "retain"
            | "sort_by"
            | "sort_by_key"
            | "max_by_key"
            | "min_by_key"
            | "try_for_each"
            | "forEach"
            | "anyMatch"
            | "allMatch"
            | "noneMatch"
            | "removeIf"
            | "Select"
            | "SelectMany"
            | "Where"
            | "Any"
            | "All"
            | "First"
            | "FirstOrDefault"
            | "Single"
            | "SingleOrDefault"
            | "Count"
            | "Sum"
            | "Max"
            | "Min"
            | "OrderBy"
            | "OrderByDescending"
            | "GroupBy"
            | "ForEach"
            | "Aggregate"
            | "RemoveAll"
            | "FindAll"
            | "Find"
            | "Exists"
    )
}

#[inline]
fn is_sort_method(m: &str) -> bool {
    matches!(
        m,
        "sort_by"
            | "sort_by_key"
            | "sort_unstable"
            | "sort_unstable_by"
            | "sort_unstable_by_key"
            | "Sort"
            | "OrderBy"
            | "OrderByDescending"
            | "std.sort"
            | "std.stable_sort"
            | "qsort"
            | "Array.Sort"
            | "Collections.sort"
            | "Arrays.sort"
            | "sorted"
            | "sort.Slice"
            | "sort.SliceStable"
            | "sort.Ints"
            | "sort.Strings"
            | "sort.Float64s"
            | "sort.Sort"
            | "sort.Stable"
            | "slices.Sort"
            | "slices.SortFunc"
            | "slices.SortStableFunc"
    )
}

fn imports(d: Dialect, root: Node<'_>, src: &str, f: &GenericFields) -> Vec<Import> {
    let mut out = Vec::new();
    for i in 0..root.named_child_count() {
        let Some(n) = root.named_child(u32_of(i)) else { continue };
        let (module, names) = match (d, n.kind()) {
            (Rust, "use_declaration") => {
                let Some(arg) = field_child(n, f.argument) else { continue };
                let text = squeeze(txt(arg, src));
                match text.split_once("::{") {
                    Some((m, rest)) => (
                        m.to_string(),
                        rest.trim_end_matches('}').split(',').filter(|s| !s.is_empty()).map(str::to_string).collect(),
                    ),
                    None => match text.rsplit_once("::") {
                        Some((m, name)) => (m.to_string(), vec![name.to_string()]),
                        None => (text.into_owned(), Vec::new()),
                    },
                }
            }
            (C | Cpp, "preproc_include") => {
                let Some(path) = field_child(n, f.path) else { continue };
                (txt(path, src).trim_matches(['"', '<', '>']).to_string(), Vec::new())
            }
            (Go, "import_declaration") => {
                let mut specs = Vec::new();
                paths(n, src, f, &mut specs);
                for module in specs {
                    out.push(Import {
                        module,
                        names: Vec::new(),
                        line: line_of(n),
                        top_level: true,
                        ..Import::default()
                    });
                }
                continue;
            }
            (Java, "import_declaration") => {
                let text =
                    txt(n, src).trim_start_matches("import").trim().trim_start_matches("static ").trim_end_matches(';');
                (squeeze(text).into_owned(), Vec::new())
            }
            (CSharp, "using_directive") => {
                let text = txt(n, src).trim_start_matches("global ").trim_start_matches("using ").trim_end_matches(';');
                (squeeze(text.trim_start_matches("static ")).into_owned(), Vec::new())
            }
            _ => continue,
        };
        out.push(Import { module, names, line: line_of(n), top_level: true, ..Import::default() });
    }
    out
}

/// The packages a Go import names: `"fmt"` or each line of an import block.
fn paths(n: Node<'_>, src: &str, f: &GenericFields, out: &mut Vec<String>) {
    if n.kind() == "import_spec" {
        if let Some(path) = field_child(n, f.path) {
            out.push(txt(path, src).trim_matches(['"', '`']).to_string());
        }
        return;
    }
    for i in 0..n.named_child_count() {
        if let Some(child) = n.named_child(u32_of(i)) {
            paths(child, src, f, out);
        }
    }
}

/// The symbols and imports of one parsed file, and where each function sits in the text.
pub(crate) fn extract(root: Node<'_>, src: &str, d: Dialect) -> (Vec<Symbol>, Vec<Import>, Vec<FnSpan>) {
    let f = GenericFields::new(root.language());
    let mut w = Walker { src, d, f, symbols: Vec::new(), spans: Vec::new() };
    let mut walk = root.walk();
    w.collect(root, &[], false, &mut walk);
    let mut imports = imports(d, root, src, &w.f);
    imports.push(Facts::default().into_import());
    // A name can be defined twice (overloads, cfg variants): ids must stay unique, so the first one wins.
    let mut seen = FastSet::with_capacity_and_hasher(w.symbols.len(), std::hash::BuildHasherDefault::default());
    let mut keep: Vec<bool> = Vec::with_capacity(w.symbols.len());
    for s in &w.symbols {
        if seen.contains(s.name.as_str()) {
            keep.push(false);
        } else {
            seen.insert(s.name.clone());
            keep.push(true);
        }
    }
    let mut k = keep.iter();
    w.symbols.retain(|_| k.next().copied().unwrap_or(true));
    let mut k = keep.iter();
    w.spans.retain(|_| k.next().copied().unwrap_or(true));
    (w.symbols, imports, w.spans)
}

#[cfg(test)]
mod tests {
    use fa_core::graph::{SmellKind, SymbolKind};
    use fa_core::lang::Language;

    const SOURCE: &str = r#"
use std::collections::{HashMap, HashSet};
use crate::mesh::Mesh;

pub struct Shop { orders: Vec<Order>, seen: HashSet<u32> }

impl Shop {
    /// Tags that appear in `wanted`, once each.
    #[inline]
    pub fn duplicates(&mut self, wanted: &Vec<String>) -> Vec<String> {
        let mut found: Vec<String> = Vec::new();
        for o in &self.orders {
            for t in o.tags.iter() {
                if wanted.contains(t) && !found.contains(t) {
                    found.push(t.clone());
                }
            }
        }
        self.seen.insert(1);
        found
    }

    fn new() -> Self {
        fn helper(n: usize) -> usize { n + 1 }
        Shop { orders: Vec::new(), seen: HashSet::with_capacity(helper(3)) }
    }
}

mod inner {
    pub(crate) fn pairs(rows: &[u32], others: &[u32], out: &mut Vec<(u32, u32)>) {
        rows.iter().for_each(|a| {
            for b in others {
                out.push((*a, *b));
            }
        });
        for i in 0..4 {
            println!("{i}");
        }
    }
}

fn fib(n: u64) -> u64 {
    if n < 2 { return n }
    fib(n - 1) + fib(n - 2)
}

fn lookup(keys: &[u32], index: &HashMap<u32, u32>, set: &HashSet<u32>) -> u32 {
    let mut total = 0;
    for k in keys {
        if set.contains(k) { total += index[k]; }
        let mut sorted = keys.to_vec();
        sorted.sort();
    }
    total + std::fs::read_to_string("a.txt").map(|s| s.len() as u32).unwrap_or(0)
}
"#;

    #[test]
    fn rust_functions_methods_loops_calls_and_patterns() {
        let index = crate::index_file("src/shop.rs", SOURCE, Language::Rust);
        assert_eq!(index.parse_errors, 0);
        let names: Vec<&str> = index.symbols.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["Shop::duplicates", "Shop::new", "Shop::new::helper", "inner::pairs", "fib", "lookup"]);
        let get = |name: &str| index.symbols.iter().find(|s| s.name == name).unwrap();
        let kinds = |name: &str| get(name).smells.iter().map(|s| (s.kind, s.line)).collect::<Vec<_>>();

        let d = get("Shop::duplicates");
        assert_eq!((d.kind, d.line, d.end_line, d.exported), (SymbolKind::Method, 10, 21, true));
        assert_eq!(d.decorators, ["#[inline]"]);
        assert_eq!(d.params.len(), 1);
        assert_eq!((d.params[0].name.as_str(), d.params[0].type_hint.as_deref()), ("wanted", Some("&Vec<String>")));
        assert_eq!(d.returns.as_deref(), Some("Vec<String>"));
        assert_eq!(
            d.loops.iter().map(|l| (l.line, l.depth, l.over.as_deref())).collect::<Vec<_>>(),
            [(12, 1, Some("self.orders")), (13, 2, Some("o.tags"))]
        );
        // The inner loop walks the outer item's own tags: not a nested loop over two collections.
        // `wanted` is a list from outside the loops; `found` is one too.
        // (one report per line).
        assert_eq!(kinds("Shop::duplicates"), [(SmellKind::LinearSearchInLoop, 14)]);
        assert_eq!(d.effects.writes_self, ["self.seen"]);
        assert!(d.effects.reads_self.contains(&"self.orders".to_string()));
        assert!(d.calls.iter().any(|c| c.callee == "found.push" && c.loop_depth == 2));
        assert!(d.calls.iter().any(|c| c.callee == "Vec::new" && c.loop_depth == 0));

        assert_eq!(get("Shop::new").kind, SymbolKind::StaticMethod);
        assert_eq!(get("Shop::new::helper").kind, SymbolKind::Function);

        // A closure handed to `for_each` runs once per item, so the loop in it is nested.
        let p = get("inner::pairs");
        assert_eq!(kinds("inner::pairs"), [(SmellKind::NestedLoop, 32), (SmellKind::IoInLoop, 37)]);
        assert_eq!(p.effects.mutates_params, ["out"]);
        assert_eq!(p.effects.io, ["println!"]);
        assert!(!p.effects.is_pure() && get("fib").effects.is_pure());

        assert_eq!(kinds("fib"), [(SmellKind::RecursionWithoutMemo, 42)]);
        // A set answers without walking; sorting in a loop and reading a fixed file are reported.
        assert_eq!(kinds("lookup"), [(SmellKind::SortInLoop, 52), (SmellKind::RepeatedWork, 54)]);
        assert_eq!(index.imports[0].module, "std::collections");
        assert_eq!(index.imports[0].names, ["HashMap", "HashSet"]);
        assert_eq!(
            (index.imports[1].module.as_str(), index.imports[1].names.as_slice()),
            ("crate::mesh", &["Mesh".to_string()][..])
        );
    }

    #[test]
    fn broken_rust_never_panics() {
        let index = crate::index_file("a.rs", "fn a( { for x in { fn b() {} } impl", Language::Rust);
        assert!(index.parse_errors > 0);
    }
    fn smells(index: &fa_core::graph::FileIndex, name: &str) -> Vec<(SmellKind, u32)> {
        let s = index.symbols.iter().find(|s| s.name == name).unwrap_or_else(|| panic!("no {name}"));
        s.smells.iter().map(|s| (s.kind, s.line)).collect()
    }

    const C_SOURCE: &str = r#"
#include <stdio.h>
#include "mesh.h"

static int find(const int *items, int n, int wanted) {
    for (int i = 0; i < n; i++) {
        if (items[i] == wanted) return i;
    }
    return -1;
}

double *pairs(const double *a, size_t n, const double *b, size_t m, double *out) {
    for (size_t i = 0; i < n; i++) {
        for (size_t j = 0; j < m; j++) {
            out[i] += a[i] * b[j];
        }
        for (int k = 0; k < 4; k++) printf("%d\n", k);
    }
    return out;
}

unsigned long fib(unsigned long n) {
    if (n < 2) return n;
    return fib(n - 1) + fib(n - 2);
}
"#;

    #[test]
    fn c_functions_loops_and_patterns() {
        let index = crate::index_file("src/mesh.c", C_SOURCE, Language::C);
        assert_eq!(index.parse_errors, 0);
        let names: Vec<&str> = index.symbols.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["find", "pairs", "fib"]);
        let get = |name: &str| index.symbols.iter().find(|s| s.name == name).unwrap();
        assert!(!get("find").exported && get("pairs").exported);
        assert_eq!(get("find").params.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["items", "n", "wanted"]);
        assert_eq!(get("find").params[0].type_hint.as_deref(), Some("const int *"));
        assert_eq!((get("pairs").line, get("pairs").end_line, get("pairs").kind), (12, 20, SymbolKind::Function));
        assert_eq!(
            get("pairs").loops.iter().map(|l| (l.line, l.depth)).collect::<Vec<_>>(),
            [(13, 1), (14, 2), (17, 2)]
        );
        // The loop of four steps is too short to matter; printing in it is still reported.
        assert_eq!(smells(&index, "pairs"), [(SmellKind::NestedLoop, 14), (SmellKind::IoInLoop, 17)]);
        assert_eq!(get("pairs").effects.mutates_params, ["out[i]"]);
        assert_eq!(get("pairs").effects.io, ["printf"]);
        assert!(get("find").effects.is_pure());
        assert_eq!(smells(&index, "fib"), [(SmellKind::RecursionWithoutMemo, 22)]);
        assert_eq!(index.imports.iter().map(|i| i.module.as_str()).take(2).collect::<Vec<_>>(), ["stdio.h", "mesh.h"]);
    }

    #[test]
    fn c_loop_bounded_by_the_outer_counter_is_nested() {
        let source = "#include \"shop.h\"\nReport duplicates(const Order *orders, size_t n) {\n    Report r = {0, 0.0};\n    size_t i, j;\n    for (i = 0; i < n; i++) {\n        for (j = 0; j < i; j++) {\n            if (orders[j].id == orders[i].id) { r.count++; break; }\n        }\n    }\n    return r;\n}\n";
        let index = crate::index_file("shop.c", source, Language::C);
        assert_eq!(index.parse_errors, 0);
        assert_eq!(index.symbols.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["duplicates"]);
        assert_eq!(smells(&index, "duplicates"), [(SmellKind::NestedLoop, 6)]);
    }

    const GO_SOURCE: &str = r#"package shop

import (
	"fmt"
	"sort"
)

type Shop struct {
	orders []Order
	calls  int
}

// Orders whose id appeared before.
func (s *Shop) Duplicates(min float64) []Order {
	var found []Order
	s.calls++
	for i := 0; i < len(s.orders); i++ {
		for j := 0; j < i; j++ {
			if s.orders[j].ID == s.orders[i].ID {
				found = append(found, s.orders[i])
				break
			}
		}
	}
	return found
}

func tags(orders []Order, wanted []string) string {
	out := ""
	for _, o := range orders {
		for _, t := range o.Tags {
			if slices.Contains(wanted, t) {
				out += t
			}
		}
		sort.Strings(o.Tags)
		fmt.Println(o.ID)
	}
	for len(out) > 10 {
		out = out[1:]
	}
	return out
}
"#;

    const JAVA_SOURCE: &str = r#"package shop;

import java.util.ArrayList;
import java.util.HashSet;
import java.util.List;

public class Shop {
    private final List<Order> orders = new ArrayList<>();
    private int calls;

    public Report duplicates(double minimum) {
        Report report = new Report();
        for (int i = 0; i < orders.size(); i++) {
            for (int j = 0; j < i; j++) {
                if (orders.get(j).id == orders.get(i).id) {
                    report.count++;
                }
            }
        }
        return report;
    }

    public List<Order> pairs(List<Order> others) {
        List<Order> found = new ArrayList<>();
        for (Order order : orders) {
            for (Order other : others) {
                if (order.id == other.id) found.add(order);
            }
        }
        return found;
    }

    List<Integer> known(List<Integer> ids, List<Integer> wanted) {
        List<Integer> out = new ArrayList<>();
        for (int w : wanted) {
            if (ids.contains(w)) out.add(w);
        }
        return out;
    }

    String fine(List<Integer> wanted, List<String> log) {
        HashSet<Integer> seen = new HashSet<>();
        String text = "";
        for (int w : wanted) {
            if (!seen.contains(w)) continue;
            text += w;
            this.calls++;
        }
        for (int n = 0; n < 3; n++) System.out.println(n);
        log.add(text);
        return text;
    }

    static Shop load(String path) throws Exception {
        Shop shop = new Shop();
        java.nio.file.Files.readAllLines(java.nio.file.Path.of(path));
        return shop;
    }
}
"#;

    #[test]
    fn java_methods_loops_and_patterns() {
        let index = crate::index_file("src/shop/Shop.java", JAVA_SOURCE, Language::Java);
        assert_eq!(index.parse_errors, 0);
        let all = &index.symbols;
        let names: Vec<(&str, SymbolKind)> = all.iter().map(|s| (s.name.as_str(), s.kind)).collect();
        assert_eq!(
            names,
            [
                ("Shop.duplicates", SymbolKind::Method),
                ("Shop.pairs", SymbolKind::Method),
                ("Shop.known", SymbolKind::Method),
                ("Shop.fine", SymbolKind::Method),
                ("Shop.load", SymbolKind::StaticMethod),
            ]
        );
        let by = |name: &str| all.iter().find(|s| s.name == name).unwrap();
        let smells = |name: &str| by(name).smells.iter().map(|s| (s.kind, s.line)).collect::<Vec<(SmellKind, u32)>>();
        // A counting loop inside another: every pair is visited.
        assert_eq!(smells("Shop.duplicates"), [(SmellKind::NestedLoop, 14)]);
        assert_eq!(smells("Shop.pairs"), [(SmellKind::NestedLoop, 26)]);
        assert_eq!(smells("Shop.known"), [(SmellKind::LinearSearchInLoop, 36)]);
        // A set answers at once, a short count is no loop to worry about.
        assert_eq!(smells("Shop.fine"), [(SmellKind::StringConcatInLoop, 46), (SmellKind::IoInLoop, 49)]);
        assert!(by("Shop.duplicates").exported && !by("Shop.known").exported);
        assert_eq!(by("Shop.duplicates").returns.as_deref(), Some("Report"));
        assert_eq!(by("Shop.fine").effects.writes_self, ["this.calls"]);
        assert!(by("Shop.fine").effects.io.contains(&"System.out.println".to_string()));
        assert!(by("Shop.load").effects.io.iter().any(|c| c.ends_with("Files.readAllLines")));
        assert!(by("Shop.pairs").calls.iter().any(|c| c.callee == "found.add"));
        let modules: Vec<&str> = index.imports.iter().map(|i| i.module.as_str()).collect();
        assert!(modules.contains(&"java.util.ArrayList"), "{modules:?}");
    }

    #[test]
    fn go_methods_loops_and_patterns() {
        let index = crate::index_file("shop/shop.go", GO_SOURCE, Language::Go);
        assert_eq!(index.parse_errors, 0);
        let names: Vec<&str> = index.symbols.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["Shop.Duplicates", "tags"]);
        let get = |name: &str| index.symbols.iter().find(|s| s.name == name).unwrap();
        assert_eq!(get("Shop.Duplicates").kind, SymbolKind::Method);
        assert!(get("Shop.Duplicates").exported && !get("tags").exported);
        assert_eq!((get("Shop.Duplicates").line, get("Shop.Duplicates").end_line), (14, 26));
        assert_eq!(get("Shop.Duplicates").params.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["min"]);
        assert_eq!(
            get("tags").params.iter().map(|p| (p.name.as_str(), p.type_hint.as_deref())).collect::<Vec<_>>(),
            [("orders", Some("[]Order")), ("wanted", Some("[]string"))]
        );
        assert_eq!(
            get("Shop.Duplicates").loops.iter().map(|l| (l.line, l.depth)).collect::<Vec<_>>(),
            [(17, 1), (18, 2)]
        );
        assert_eq!(smells(&index, "Shop.Duplicates"), [(SmellKind::NestedLoop, 18)]);
        assert_eq!(
            smells(&index, "tags"),
            [
                (SmellKind::LinearSearchInLoop, 32),
                (SmellKind::StringConcatInLoop, 33),
                (SmellKind::SortInLoop, 36),
                (SmellKind::IoInLoop, 37)
            ]
        );
        assert_eq!(get("tags").effects.io, ["fmt.Println"]);
        assert_eq!(index.imports.iter().map(|i| i.module.as_str()).take(2).collect::<Vec<_>>(), ["fmt", "sort"]);
    }

    const CPP_SOURCE: &str = r#"
#include <vector>
#include <algorithm>
#include <unordered_set>

namespace geom {
class Shop {
public:
    std::vector<int> duplicates(const std::vector<int>& wanted) const {
        std::vector<int> found;
        for (const auto& o : orders_) {
            for (int t : o.tags) {
                if (std::find(wanted.begin(), wanted.end(), t) != wanted.end()) found.push_back(t);
            }
        }
        return found;
    }
    static int count() { return 0; }
    void add(int id);
private:
    std::vector<Order> orders_;
    int total_ = 0;
};

void Shop::add(int id) {
    this->total_ += id;
    orders_.push_back(Order{id});
}

template <typename T>
T sum(const std::vector<T>& rows, const std::unordered_set<T>& skip) {
    T out{};
    for (const auto& a : rows) {
        if (skip.count(a)) continue;
        std::vector<T> copy = rows;
        std::sort(copy.begin(), copy.end());
        out += a;
    }
    return out;
}
}
"#;

    #[test]
    fn cpp_classes_namespaces_and_patterns() {
        let index = crate::index_file("src/shop.cpp", CPP_SOURCE, Language::Cpp);
        assert_eq!(index.parse_errors, 0);
        let names: Vec<&str> = index.symbols.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["geom.Shop.duplicates", "geom.Shop.count", "geom.Shop.add", "geom.sum"]);
        let get = |name: &str| index.symbols.iter().find(|s| s.name == name).unwrap();
        assert_eq!(get("geom.Shop.duplicates").kind, SymbolKind::Method);
        assert_eq!(get("geom.Shop.count").kind, SymbolKind::StaticMethod);
        assert_eq!(get("geom.Shop.add").kind, SymbolKind::Method);
        assert_eq!(get("geom.sum").kind, SymbolKind::Function);
        assert_eq!(
            get("geom.Shop.duplicates").loops.iter().map(|l| (l.line, l.over.as_deref())).collect::<Vec<_>>(),
            [(11, Some("orders_")), (12, Some("o.tags"))]
        );
        assert_eq!(smells(&index, "geom.Shop.duplicates"), [(SmellKind::LinearSearchInLoop, 13)]);
        assert_eq!(get("geom.Shop.add").effects.writes_self, ["this->total_"]);
        assert_eq!(smells(&index, "geom.sum"), [(SmellKind::SortInLoop, 36)]);
    }

    const CS_SOURCE: &str = r#"
using System;
using System.Collections.Generic;
using System.Linq;

namespace Shop.Core
{
    public class Store
    {
        private readonly List<Order> orders = new List<Order>();

        public List<string> Duplicates(List<string> wanted)
        {
            var found = new List<string>();
            foreach (var o in orders)
            {
                foreach (var t in o.Tags)
                {
                    if (wanted.Contains(t) && !found.Contains(t)) found.Add(t);
                }
            }
            return found;
        }

        public static string Join(string[] parts, HashSet<string> skip)
        {
            string text = "";
            for (int i = 0; i < parts.Length; i++)
            {
                if (skip.Contains(parts[i])) continue;
                text += parts[i];
                Console.WriteLine(text);
            }
            return text;
        }

        public async System.Threading.Tasks.Task<int> Load(IEnumerable<string> urls)
        {
            int n = 0;
            foreach (var u in urls) { n += (await client.GetStringAsync(u)).Length; }
            int Local(int x) => x + 1;
            return Local(n) + urls.Count(u => orders.Any(o => o.Id == u.Length));
        }
    }
}
"#;

    #[test]
    fn csharp_classes_linq_and_patterns() {
        let index = crate::index_file("Store.cs", CS_SOURCE, Language::CSharp);
        assert_eq!(index.parse_errors, 0);
        let names: Vec<&str> = index.symbols.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "Shop.Core.Store.Duplicates",
                "Shop.Core.Store.Join",
                "Shop.Core.Store.Load",
                "Shop.Core.Store.Load.Local"
            ]
        );
        let get = |name: &str| index.symbols.iter().find(|s| s.name == name).unwrap();
        let d = get("Shop.Core.Store.Duplicates");
        assert_eq!((d.kind, d.exported, d.line, d.end_line), (SymbolKind::Method, true, 12, 23));
        assert_eq!((d.params[0].name.as_str(), d.params[0].type_hint.as_deref()), ("wanted", Some("List<string>")));
        assert_eq!(d.returns.as_deref(), Some("List<string>"));
        assert_eq!(
            d.loops.iter().map(|l| (l.line, l.over.as_deref())).collect::<Vec<_>>(),
            [(15, Some("orders")), (17, Some("o.Tags"))]
        );
        assert_eq!(smells(&index, "Shop.Core.Store.Duplicates"), [(SmellKind::LinearSearchInLoop, 19)]);
        assert_eq!(get("Shop.Core.Store.Join").kind, SymbolKind::StaticMethod);
        assert_eq!(
            smells(&index, "Shop.Core.Store.Join"),
            [(SmellKind::StringConcatInLoop, 31), (SmellKind::IoInLoop, 32)]
        );
        let load = get("Shop.Core.Store.Load");
        assert!(load.is_async && load.effects.io == ["client.GetStringAsync"]);
        assert_eq!(
            smells(&index, "Shop.Core.Store.Load"),
            [(SmellKind::AwaitInLoop, 40), (SmellKind::IoInLoop, 40), (SmellKind::NestedLoop, 42)]
        );
        assert_eq!(
            index.imports.iter().map(|i| i.module.as_str()).take(3).collect::<Vec<_>>(),
            ["System", "System.Collections.Generic", "System.Linq"]
        );
    }

    #[test]
    fn squeeze_strips_unicode_whitespace_and_borrows_clean_ascii() {
        use std::borrow::Cow;
        assert!(matches!(super::squeeze("plain_path"), Cow::Borrowed("plain_path")));
        assert_eq!(super::squeeze("int\u{3000}foo\u{a0}bar"), "intfoobar");
    }
}
