//! What a call means for the outside world: which calls touch files, network, databases or
//! processes, and which ones depend on the clock, randomness or the environment. The rules go by
//! the name as written, resolved through the file's imports, so `np.random.rand` and
//! `from random import choice; choice(x)` are both seen for what they are.

use crate::model::IoKind;
use fa_core::graph::Import;
use std::collections::{HashMap, HashSet};

/// What one call (or name) is classified as.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Verdict {
    pub io: Option<IoKind>,
    pub nondeterministic: bool,
}

/// The names a file binds with imports, mapped to the dotted name they stand for.
#[derive(Debug, Default, Clone)]
pub(crate) struct Aliases {
    map: HashMap<String, String>,
}

/// `node:fs/promises` and `fs/promises` are both `fs`; other module names keep their spelling.
pub(crate) fn js_module_tag(module: &str) -> String {
    let m = module.strip_prefix("node:").unwrap_or(module);
    match m {
        "fs/promises" | "graceful-fs" | "fs-extra" => "fs".to_string(),
        "https" | "http2" => "http".to_string(),
        "stream/promises" => "stream".to_string(),
        other => other.to_string(),
    }
}

/// Splits `orig as alias`.
pub(crate) fn split_alias(entry: &str) -> (&str, Option<&str>) {
    match entry.split_once(" as ") {
        Some((a, b)) => (a.trim(), Some(b.trim())),
        None => (entry.trim(), None),
    }
}

impl Aliases {
    /// Builds the alias table from a file's imports (Python or JavaScript style).
    pub(crate) fn from_imports(imports: &[Import], js: bool) -> Aliases {
        let mut map = HashMap::new();
        for imp in imports {
            if imp.module.starts_with('.') {
                continue;
            }
            let module = if js { js_module_tag(&imp.module) } else { imp.module.clone() };
            if imp.names.is_empty() {
                if !js && !imp.module.is_empty() {
                    let first = imp.module.split('.').next().unwrap_or("").to_string();
                    map.insert(first.clone(), first);
                }
                continue;
            }
            for entry in &imp.names {
                if entry.starts_with("export") {
                    continue;
                }
                let (orig, alias) = split_alias(entry);
                match (orig, alias) {
                    ("*", Some(a)) | ("default", Some(a)) => {
                        map.insert(a.to_string(), module.clone());
                    }
                    ("*", None) => {}
                    (o, a) => {
                        map.insert(a.unwrap_or(o).to_string(), format!("{module}.{o}"));
                    }
                }
            }
        }
        Aliases { map }
    }

    /// The same table without the names in `hidden` (a parameter or local that shadows an imported
    /// name); `None` when nothing would change.
    pub(crate) fn without(&self, hidden: &HashSet<String>) -> Option<Aliases> {
        if !self.map.keys().any(|k| hidden.contains(k)) {
            return None;
        }
        let map = self.map.iter().filter(|(k, _)| !hidden.contains(*k)).map(|(k, v)| (k.clone(), v.clone())).collect();
        Some(Aliases { map })
    }

    /// True when `name` was bound by an import.
    pub(crate) fn has(&self, name: &str) -> bool {
        self.map.contains_key(name)
    }

    /// The written name with its first part replaced by what the import says it is.
    pub(crate) fn canonical(&self, written: &str) -> String {
        let (first, rest) = match written.split_once('.') {
            Some((f, r)) => (f, Some(r)),
            None => (written, None),
        };
        match (self.map.get(first), rest) {
            (Some(full), Some(r)) => format!("{full}.{r}"),
            (Some(full), None) => full.clone(),
            (None, _) => written.to_string(),
        }
    }

    /// True when any imported module starts with one of `roots`.
    pub(crate) fn imports_any(&self, roots: &[&str]) -> bool {
        self.map.values().any(|v| roots.iter().any(|r| v == r || v.starts_with(&format!("{r}."))))
    }
}

fn last_segment(written: &str) -> &str {
    written.rsplit('.').next().unwrap_or(written)
}

/// Everything before the last `.`: the receiver of a method call as written.
fn receiver(written: &str) -> &str {
    written.rsplit_once('.').map_or("", |(r, _)| r)
}

/// The simple name a receiver ends with: `self.logger` gives `logger`, `a.b()` gives `b`.
fn receiver_name(recv: &str) -> &str {
    let r = recv.trim_end_matches("()");
    r.rsplit('.').next().unwrap_or(r)
}

const PY_DB_MODULES: &[&str] = &[
    "sqlite3",
    "psycopg2",
    "psycopg",
    "pymysql",
    "MySQLdb",
    "mysql",
    "asyncpg",
    "aiosqlite",
    "cx_Oracle",
    "oracledb",
    "pyodbc",
    "sqlalchemy",
    "django",
    "peewee",
    "sqlmodel",
    "pymongo",
    "redis",
    "motor",
    "databases",
    "tortoise",
];

/// True when the file imports a database library (so `cursor.execute` is believable).
pub(crate) fn py_has_db_module(aliases: &Aliases) -> bool {
    aliases.imports_any(PY_DB_MODULES)
}

fn py_os_kind(member: &str) -> Option<IoKind> {
    Some(match member {
        "listdir" | "scandir" | "walk" | "stat" | "lstat" | "readlink" | "access" | "open" | "read" | "fdopen" => {
            IoKind::Read
        }
        "remove" | "unlink" | "rename" | "renames" | "replace" | "mkdir" | "makedirs" | "rmdir" | "removedirs"
        | "system" | "popen" | "startfile" | "kill" | "killpg" | "chdir" | "chmod" | "chown" | "symlink" | "link"
        | "utime" | "truncate" | "fsync" | "write" | "close" | "pipe" | "dup" | "dup2" | "execv" | "execve"
        | "execl" | "execvp" | "execlp" | "spawnl" | "spawnv" | "spawnlp" | "spawnvp" | "fork" | "wait" | "waitpid" => {
            IoKind::Heavy
        }
        _ => return None,
    })
}

fn py_os_path_kind(member: &str) -> Option<IoKind> {
    matches!(
        member,
        "exists"
            | "isfile"
            | "isdir"
            | "islink"
            | "ismount"
            | "getsize"
            | "getmtime"
            | "getatime"
            | "getctime"
            | "samefile"
    )
    .then_some(IoKind::Read)
}

/// Classifies a Python call by its callee as written.
#[allow(clippy::if_same_then_else, reason = "each branch is one named rule; merging them would hide the rules")]
pub(crate) fn classify_py(written: &str, aliases: &Aliases, file_vars: &HashSet<String>, db_module: bool) -> Verdict {
    let canon = aliases.canonical(written);
    let mut v = Verdict::default();
    let first = written.split('.').next().unwrap_or("");
    let last = last_segment(written);
    let recv = receiver(written);

    // Builtins (only when the name was not imported over).
    if !written.contains('.') && !aliases.has(first) {
        match written {
            "open" => v.io = Some(IoKind::Read),
            "print" | "input" | "breakpoint" => v.io = Some(IoKind::Quiet),
            "id" => v.nondeterministic = true,
            _ => {}
        }
    }

    // Nondeterministic: clock, randomness, environment.
    // A dotted name whose first part was never imported is a local or a parameter, not a module.
    let c = if written.contains('.') && !aliases.has(first) { "" } else { canon.as_str() };
    if c.starts_with("time.")
        || c.starts_with("random.")
        || c.starts_with("secrets.")
        || c.starts_with("numpy.random.")
        || matches!(c, "os.getenv" | "os.urandom" | "os.getpid" | "os.getcwd" | "os.getlogin" | "socket.gethostname")
        || (c.starts_with("uuid.") && matches!(last_segment(c), "uuid1" | "uuid4" | "uuid6" | "uuid7" | "uuid8"))
        || (c.starts_with("datetime.") && matches!(last_segment(c), "now" | "utcnow" | "today"))
    {
        v.nondeterministic = true;
    }

    if v.io.is_some() {
        return v;
    }

    // Modules that are io all the way through, or in named members.
    let io = if c.starts_with("subprocess.") {
        Some(IoKind::Heavy)
    } else if let Some(m) = c.strip_prefix("os.path.") {
        py_os_path_kind(m)
    } else if let Some(m) = c.strip_prefix("os.") {
        py_os_kind(m)
    } else if c.starts_with("shutil.")
        || c.starts_with("tempfile.")
        || c.starts_with("smtplib.")
        || c.starts_with("ftplib.")
    {
        Some(IoKind::Heavy)
    } else if matches!(
        c,
        "glob.glob" | "glob.iglob" | "io.open" | "codecs.open" | "gzip.open" | "bz2.open" | "lzma.open"
    ) || c == "tarfile.open"
        || c == "zipfile.ZipFile"
    {
        Some(IoKind::Read)
    } else if matches!(c, "shelve.open" | "dbm.open" | "webbrowser.open" | "sqlite3.connect") {
        Some(IoKind::Heavy)
    } else if c.starts_with("socket.") || c.starts_with("websockets.") || c.starts_with("paramiko.") {
        (!matches!(
            last_segment(c),
            "gethostname"
                | "htons"
                | "ntohs"
                | "htonl"
                | "ntohl"
                | "inet_aton"
                | "inet_ntoa"
                | "inet_pton"
                | "inet_ntop"
        ))
        .then_some(IoKind::Heavy)
    } else if c.starts_with("requests.")
        || c.starts_with("httpx.")
        || c.starts_with("aiohttp.")
        || c.starts_with("urllib3.")
    {
        matches!(
            last_segment(c),
            "get"
                | "post"
                | "put"
                | "delete"
                | "patch"
                | "head"
                | "options"
                | "request"
                | "stream"
                | "urlopen"
                | "fetch"
        )
        .then(|| if matches!(last_segment(c), "get" | "head" | "options") { IoKind::Read } else { IoKind::Heavy })
    } else if c.starts_with("urllib.request.") || c == "urllib.urlopen" {
        Some(IoKind::Read)
    } else if c.starts_with("http.client.") {
        Some(IoKind::Heavy)
    } else if matches!(
        c,
        "sys.stdout.write"
            | "sys.stderr.write"
            | "sys.stdin.read"
            | "sys.stdin.readline"
            | "sys.stdout.flush"
            | "sys.stdin.readlines"
    ) {
        Some(IoKind::Quiet)
    } else {
        None
    };
    if io.is_some() {
        v.io = io;
        return v;
    }

    // Method names on receivers we cannot see the type of.
    if !recv.is_empty() {
        let rname = receiver_name(recv);
        let rlow = rname.to_ascii_lowercase();
        let root_low = first.to_ascii_lowercase();
        let is_logger =
            matches!(rlow.as_str(), "logger" | "log" | "logging" | "_logger" | "_log") || rlow.ends_with("logger");
        if is_logger
            && matches!(
                last,
                "debug" | "info" | "warning" | "warn" | "error" | "critical" | "exception" | "log" | "fatal"
            )
        {
            v.io = Some(IoKind::Quiet);
        } else if file_vars.contains(first)
            && matches!(
                last,
                "read" | "readline" | "readlines" | "write" | "writelines" | "flush" | "seek" | "close" | "truncate"
            )
        {
            v.io = Some(IoKind::Quiet);
        } else if matches!(last, "read_text" | "read_bytes") {
            v.io = Some(IoKind::Read);
        } else if matches!(
            last,
            "write_text" | "write_bytes" | "iterdir" | "mkdir" | "unlink" | "rmdir" | "touch" | "rglob"
        ) {
            v.io = Some(IoKind::Heavy);
        } else if matches!(
            last,
            "execute" | "executemany" | "executescript" | "commit" | "rollback" | "fetchone" | "fetchall" | "fetchmany"
        ) && (db_module
            || ["cur", "conn", "db", "sess", "engine", "sql", "transaction", "tx", "database"]
                .iter()
                .any(|h| rlow.contains(h)))
        {
            v.io = Some(IoKind::Heavy);
        } else if matches!(
            last,
            "query"
                | "add"
                | "add_all"
                | "get"
                | "merge"
                | "flush"
                | "delete"
                | "scalars"
                | "scalar"
                | "refresh"
                | "bulk_save_objects"
        ) && (root_low == "session"
            || root_low.ends_with("session")
            || root_low == "db"
            || root_low == "sess")
            && !(last == "get" && recv.contains('.') && !root_low.contains("session"))
        {
            v.io = Some(IoKind::Heavy);
        } else if recv.contains(".objects")
            && matches!(
                last,
                "get"
                    | "filter"
                    | "all"
                    | "create"
                    | "update"
                    | "delete"
                    | "count"
                    | "first"
                    | "exists"
                    | "bulk_create"
                    | "get_or_create"
            )
        {
            v.io = Some(IoKind::Heavy);
        } else if (root_low == "session" || root_low.ends_with("session") || root_low == "db")
            && matches!(last, "all" | "first" | "one" | "one_or_none" | "scalar" | "count" | "fetchall")
            && recv.contains("()")
        {
            v.io = Some(IoKind::Heavy);
        }
    }
    v
}

/// True when the written name is `os.environ` or `sys.std*` style state that is worth noting when
/// merely read (no call).
pub(crate) fn py_state_name(canon: &str) -> Verdict {
    let mut v = Verdict::default();
    if canon == "os.environ" {
        v.nondeterministic = true;
    } else if matches!(canon, "sys.stdin" | "sys.stdout" | "sys.stderr") {
        v.io = Some(IoKind::Quiet);
    }
    v
}

/// Classifies a JavaScript or TypeScript call (or `new` expression) by its callee as written.
#[allow(clippy::if_same_then_else, reason = "each branch is one named rule; merging them would hide the rules")]
pub(crate) fn classify_js(written: &str, aliases: &Aliases, is_new: bool, no_args: bool) -> Verdict {
    let canon = aliases.canonical(written).replace(".promises.", ".");
    let c = canon.as_str();
    let first = written.split('.').next().unwrap_or("");
    let last = last_segment(written);
    let recv = receiver(written);
    let mut v = Verdict::default();

    // The global object spellings all name the same Web Crypto entry points.
    // Borrow the member name: this classifier runs for every JS call.
    let crypto = ["globalThis.", "self.", "window."].iter().find_map(|p| c.strip_prefix(p)).unwrap_or(c);
    let crypto = crypto.strip_prefix("crypto.webcrypto.").or_else(|| crypto.strip_prefix("crypto."));

    // Nondeterministic.
    let builtin = c.strip_prefix("globalThis.").unwrap_or(c);
    if matches!(builtin, "Date.now" | "Math.random" | "process.uptime" | "process.cpuUsage" | "process.memoryUsage")
        || (builtin == "Date" && (!is_new || no_args))
        || builtin.starts_with("process.hrtime")
        || crypto.is_some_and(|m| m.starts_with("random") || m == "getRandomValues")
        || c.ends_with("performance.now")
        || (c.starts_with("uuid.") && matches!(last_segment(c), "v1" | "v4" | "v6" | "v7"))
        || c.starts_with("nanoid.")
    {
        v.nondeterministic = true;
    }

    // Io.
    let io = if let Some(m) = c.strip_prefix("fs.") {
        let member = m.rsplit('.').next().unwrap_or(m);
        let read = member.starts_with("read")
            || member.starts_with("exists")
            || member.starts_with("stat")
            || member.starts_with("lstat")
            || member.starts_with("access")
            || member.starts_with("opendir")
            || member == "realpath"
            || member == "createReadStream";
        Some(if read { IoKind::Read } else { IoKind::Heavy })
    } else if c.starts_with("child_process.") {
        Some(IoKind::Heavy)
    } else if matches!(c, "fetch" | "window.fetch" | "globalThis.fetch" | "node-fetch" | "undici.fetch")
        && !(is_new && c == "fetch")
    {
        Some(IoKind::Read)
    } else if matches!(
        c,
        "http.request"
            | "http.get"
            | "http.createServer"
            | "http2.connect"
            | "net.connect"
            | "net.createConnection"
            | "tls.connect"
            | "dgram.createSocket"
            | "undici.request"
    ) {
        Some(IoKind::Heavy)
    } else if ["axios", "got", "ky", "superagent", "needle"].contains(&c.split('.').next().unwrap_or(""))
        && (c.contains('.') || !is_new)
        && !matches!(last, "create" | "extend" | "CancelToken" | "isAxiosError" | "interceptors")
        && !c.contains("interceptors")
    {
        Some(IoKind::Heavy)
    } else if matches!(written, "XMLHttpRequest" | "WebSocket" | "EventSource") && is_new {
        Some(IoKind::Heavy)
    } else if first == "console" && recv == "console" {
        Some(IoKind::Quiet)
    } else if matches!(
        c,
        "process.stdout.write"
            | "process.stderr.write"
            | "process.stdin.read"
            | "process.stdin.on"
            | "process.stdout.end"
    ) {
        Some(IoKind::Quiet)
    } else if !recv.is_empty() {
        let root = first.to_ascii_lowercase();
        let rname = receiver_name(recv).to_ascii_lowercase();
        let dbish = |s: &str| {
            [
                "db",
                "sql",
                "pool",
                "conn",
                "knex",
                "prisma",
                "sequelize",
                "stmt",
                "statement",
                "cursor",
                "database",
                "client",
                "mongo",
                "redis",
                "collection",
            ]
            .iter()
            .any(|h| s.contains(h))
        };
        if matches!(
            last,
            "query" | "exec" | "prepare" | "execute" | "raw" | "transaction" | "$queryRaw" | "$executeRaw"
        ) && (dbish(&root) || dbish(&rname))
        {
            Some(IoKind::Heavy)
        } else if matches!(
            last,
            "findMany"
                | "findUnique"
                | "findFirst"
                | "findOne"
                | "findAll"
                | "createMany"
                | "updateMany"
                | "upsert"
                | "deleteMany"
                | "insertOne"
                | "insertMany"
                | "run"
                | "all"
                | "get"
                | "each"
        ) && ["prisma", "knex", "sequelize", "mongoose", "db", "database"].iter().any(|h| root.contains(h))
        {
            Some(IoKind::Heavy)
        } else {
            None
        }
    } else {
        None
    };
    v.io = io;
    v
}

/// True for a JavaScript or TypeScript member expression that reads the environment or the
/// standard streams without calling anything.
pub(crate) fn js_state_name(written: &str) -> Verdict {
    let mut v = Verdict::default();
    if written == "process.env" {
        v.nondeterministic = true;
    } else if matches!(written, "process.stdin" | "process.stdout" | "process.stderr") {
        v.io = Some(IoKind::Quiet);
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn py_aliases(pairs: &[(&str, &[&str])]) -> Aliases {
        let imports: Vec<Import> = pairs
            .iter()
            .map(|(m, n)| Import {
                module: (*m).into(),
                names: n.iter().map(|s| (*s).into()).collect(),
                ..Import::default()
            })
            .collect();
        Aliases::from_imports(&imports, false)
    }

    #[test]
    fn aliases_follow_imports() {
        let a = py_aliases(&[("numpy", &["* as np"]), ("time", &["time as t"]), ("os.path", &[])]);
        assert_eq!(a.canonical("np.random.rand"), "numpy.random.rand");
        assert_eq!(a.canonical("t"), "time.time");
        assert_eq!(a.canonical("os.path.join"), "os.path.join");
        assert_eq!(a.canonical("other.x"), "other.x");
    }

    #[test]
    fn python_calls_are_classified() {
        let a = py_aliases(&[("time", &[]), ("requests", &[]), ("os", &[]), ("socket", &[]), ("random", &["choice"])]);
        let none = HashSet::new();
        assert_eq!(classify_py("open", &a, &none, false).io, Some(IoKind::Read));
        assert_eq!(classify_py("requests.post", &a, &none, false).io, Some(IoKind::Heavy));
        for pure in ["htons", "ntohs", "htonl", "ntohl", "inet_aton", "inet_ntoa", "inet_pton", "inet_ntop"] {
            assert_eq!(classify_py(&format!("socket.{pure}"), &a, &none, false).io, None, "{pure}");
        }
        assert_eq!(classify_py("socket.create_connection", &a, &none, false).io, Some(IoKind::Heavy));
        assert!(classify_py("time.time", &a, &none, false).nondeterministic);
        assert!(classify_py("choice", &a, &none, false).nondeterministic);
        assert_eq!(classify_py("os.path.join", &a, &none, false).io, None);
        assert_eq!(classify_py("os.path.exists", &a, &none, false).io, Some(IoKind::Read));
        assert_eq!(classify_py("cur.execute", &a, &none, true).io, Some(IoKind::Heavy));
        assert_eq!(classify_py("self.logger.info", &a, &none, false).io, Some(IoKind::Quiet));
        assert_eq!(classify_py("handler.info", &a, &none, false).io, None);
        assert_eq!(classify_py("data.append", &a, &none, false).io, None);
    }

    #[test]
    fn js_calls_are_classified() {
        let imports = vec![Import { module: "node:fs".into(), names: vec!["* as fs".into()], ..Import::default() }];
        let a = Aliases::from_imports(&imports, true);
        assert_eq!(classify_js("fs.readFileSync", &a, false, false).io, Some(IoKind::Read));
        assert_eq!(classify_js("fs.writeFileSync", &a, false, false).io, Some(IoKind::Heavy));
        assert_eq!(classify_js("console.log", &a, false, false).io, Some(IoKind::Quiet));
        for date in ["Date", "globalThis.Date"] {
            assert!(classify_js(date, &a, false, false).nondeterministic);
            assert!(classify_js(date, &a, true, true).nondeterministic);
            assert!(!classify_js(date, &a, true, false).nondeterministic);
        }
        for call in ["Date.now", "Math.random", "process.uptime", "process.hrtime.bigint", "performance.now"] {
            assert!(classify_js(call, &a, false, true).nondeterministic, "{call}");
            assert!(classify_js(&format!("globalThis.{call}"), &a, false, true).nondeterministic, "{call}");
        }
        assert!(!classify_js("Math.sqrt", &a, false, false).nondeterministic);
        for call in [
            "crypto.randomUUID",
            "window.crypto.randomUUID",
            "globalThis.crypto.randomUUID",
            "globalThis.crypto.getRandomValues",
            "self.crypto.getRandomValues",
            "crypto.webcrypto.getRandomValues",
        ] {
            assert!(classify_js(call, &a, false, false).nondeterministic, "{call}");
        }
        assert!(!classify_js("crypto.createHash", &a, false, false).nondeterministic);
        assert_eq!(classify_js("db.prepare", &a, false, false).io, Some(IoKind::Heavy));
        assert_eq!(classify_js("map.get", &a, false, false).io, None);
    }
}
