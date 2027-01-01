//! Where the time of a C# run went: computing, or waiting and for what, by the frames of each stack.

use crate::backend::WaitKind;
use crate::ticks::Tick;
use serde::Deserialize;

/// A stack that was seen, the innermost frame first, as the helper writes it.
#[derive(Deserialize)]
pub(super) struct Stack {
    pub frames: Vec<String>,
    /// The source line of each frame, 0 when it has none.
    pub lines: Vec<u32>,
    /// An `await` that had to wait: no thread is blocked here.
    pub awaited: bool,
}

#[derive(Deserialize)]
pub(super) struct Trace {
    pub stacks: Vec<Stack>,
    pub ticks: Vec<Tick>,
}

/// What the calls below a method of the app wait for, the innermost first. None when they compute.
pub(super) fn classify(calls: &[String]) -> Option<WaitKind> {
    let has = |names: &[&str]| calls.iter().any(|c| names.iter().any(|n| c.starts_with(n)));
    const FILES: &[&str] = &[
        "System.IO.File.",
        "System.IO.FileStream.",
        "System.IO.Strategies.",
        "System.IO.RandomAccess.",
        "System.IO.Enumeration.",
        "System.IO.FileSystem",
        "Microsoft.Win32.SafeHandles.SafeFileHandle.",
        // not all of the console: opening it is not a wait
        "System.ConsolePal+WindowsConsoleStream.",
        "System.ConsolePal+UnixConsoleStream.",
    ];
    Some(if has(&["System.Diagnostics.Process."]) {
        WaitKind::Process
    } else if has(&["System.Data.", "Microsoft.Data.", "Npgsql.", "MySqlConnector."]) {
        WaitKind::Query
    } else if has(&[
        "System.Net.Sockets.",
        "System.Net.Security.",
        "System.Net.Dns.",
        "System.Net.HttpWebRequest.",
        "System.Net.Http.HttpClient.Send",
    ]) {
        WaitKind::Net
    } else if has(&["System.Threading.Thread.Sleep("]) {
        WaitKind::Sleep
    } else if has(&[
        "System.Threading.Monitor.Enter",
        "System.Threading.Monitor.ReliableEnter",
        "System.Threading.Lock.",
        "System.Threading.SemaphoreSlim.Wait",
        "System.Threading.ReaderWriterLockSlim.",
        "System.Threading.Mutex.",
    ]) {
        WaitKind::Lock
    } else if has(FILES) {
        // only a call that works with a file says which way: decoding what was read appends to texts too
        let writes = calls.iter().any(|c| {
            let method = c.split('(').next().unwrap_or(c);
            (c.starts_with("System.IO.") || c.starts_with("System.ConsolePal+"))
                && ["Write", "Flush", "Append"].iter().any(|w| method.contains(w))
        });
        if writes { WaitKind::Write } else { WaitKind::Read }
    } else if has(&[
        "System.Threading.Thread.Join",
        "System.Threading.Tasks.Task.InternalWait",
        "System.Threading.Tasks.Task.SpinThenBlockingWait",
        "System.Threading.ManualResetEventSlim.Wait",
        "System.Threading.WaitHandle.Wait",
        "System.Threading.Monitor.Wait",
        "System.Threading.CountdownEvent.Wait",
        "System.Threading.Barrier.",
    ]) {
        WaitKind::Join
    } else {
        return None;
    })
}

/// What an `await` waits for, by the call written on its line. A task of the app's own is a Join.
pub(super) fn awaited(line: &str) -> WaitKind {
    const CALLS: &[(WaitKind, &[&str])] = &[
        (WaitKind::Process, &["WaitForExitAsync", "StandardOutput.", "StandardError."]),
        (
            WaitKind::Query,
            &[
                "ExecuteReaderAsync",
                "ExecuteNonQueryAsync",
                "ExecuteScalarAsync",
                "ToListAsync",
                "SaveChangesAsync",
                "QueryAsync",
            ],
        ),
        (
            WaitKind::Net,
            &[
                "GetAsync(",
                "GetStringAsync(",
                "GetByteArrayAsync(",
                "GetStreamAsync(",
                "GetFromJsonAsync",
                "PostAsync(",
                "PostAsJsonAsync(",
                "PutAsync(",
                "DeleteAsync(",
                "SendAsync(",
                "ConnectAsync(",
                "ReceiveAsync(",
            ],
        ),
        (WaitKind::Lock, &[".WaitAsync("]),
        (WaitKind::Sleep, &["Task.Delay("]),
        (WaitKind::Write, &["File.Write", "File.Append", "WriteAsync(", "WriteLineAsync(", "FlushAsync("]),
        (WaitKind::Read, &["File.Read", "ReadAsync(", "ReadLineAsync(", "ReadToEndAsync("]),
    ];
    let line = line.split("//").next().unwrap_or(line);
    CALLS.iter().find(|(_, calls)| calls.iter().any(|c| line.contains(c))).map_or(WaitKind::Join, |(kind, _)| *kind)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kind(calls: &[&str]) -> Option<WaitKind> {
        classify(&calls.iter().map(|c| (*c).to_owned()).collect::<Vec<_>>())
    }

    #[test]
    fn a_stack_says_what_it_waits_for() {
        assert_eq!(kind(&["System.Threading.Thread.Sleep(int32)"]), Some(WaitKind::Sleep));
        let enter = ["System.Threading.Monitor.Enter_Slowpath(object)", "System.Threading.Monitor.Enter(object,bool&)"];
        assert_eq!(kind(&enter), Some(WaitKind::Lock));
        let read = ["System.IO.Strategies.OSFileStreamStrategy.Read(int32)", "System.IO.StreamReader.ReadBuffer()"];
        assert_eq!(kind(&read), Some(WaitKind::Read));
        assert_eq!(
            kind(&["System.IO.RandomAccess.WriteAtOffset()", "System.IO.File.WriteAllText()"]),
            Some(WaitKind::Write)
        );
        assert_eq!(
            kind(&["Interop+Kernel32.ReadFile()", "System.Diagnostics.Process.WaitForExit()"]),
            Some(WaitKind::Process)
        );
        assert_eq!(kind(&["System.Net.Sockets.Socket.Receive()"]), Some(WaitKind::Net));
        assert_eq!(kind(&["System.Threading.Thread.Join()"]), Some(WaitKind::Join));
        assert_eq!(kind(&["System.Net.WebUtility.HtmlEncode()"]), None);
        assert_eq!(kind(&["System.Collections.Generic.List`1.Contains(!0)"]), None);
        assert_eq!(kind(&[]), None);
    }

    #[test]
    fn an_await_says_it_on_its_line() {
        assert_eq!(awaited("        await Task.Delay(40);"), WaitKind::Sleep);
        assert_eq!(awaited("var s = await http.GetStringAsync(url);"), WaitKind::Net);
        assert_eq!(awaited("await gate.WaitAsync();"), WaitKind::Lock);
        assert_eq!(awaited("var t = await File.ReadAllTextAsync(path);"), WaitKind::Read);
        assert_eq!(awaited("t += await Fetch(i); // not Task.Delay("), WaitKind::Join);
    }
}
