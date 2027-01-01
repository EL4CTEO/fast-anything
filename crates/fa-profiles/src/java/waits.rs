//! What the threads of a JVM did, out of its flight recording: computing, or waiting and for what.

use crate::backend::WaitKind;
use crate::ticks::{Piece, Tick, cut};
use serde::Deserialize;
use std::collections::HashMap;

/// What Recording.java writes.
#[derive(Deserialize)]
pub(super) struct Recorded {
    pub runs: Vec<Run>,
    /// `package.Class.method:line`
    pub frames: Vec<String>,
    /// The innermost frame first.
    pub stacks: Vec<Vec<usize>>,
    pub paths: Vec<String>,
    pub unreadable: Vec<String>,
}

/// One JVM: a build starts more than one.
#[derive(Deserialize)]
pub(super) struct Run {
    pub seconds: f64,
    /// Seconds the collector stopped the program.
    pub collecting: f64,
    pub spans: Vec<Span>,
}

/// What a thread was seen doing: what, thread, start and length in nanoseconds, stack, path or -1, and 1 when a
/// read came to the end of the file.
#[derive(Deserialize, Clone, Copy)]
pub(super) struct Span(pub u8, pub i64, pub i64, pub i64, pub usize, pub i64, pub u8);

pub(super) const SAMPLE: u8 = 0;
pub(super) const NATIVE: u8 = 1;
pub(super) const ENTER: u8 = 3;
pub(super) const READ: u8 = 5;
pub(super) const START: u8 = 8;

/// A frame as its class, method and line.
pub(super) fn parts(frame: &str) -> (&str, &str, u32) {
    let (name, line) = frame.rsplit_once(':').unwrap_or((frame, "0"));
    let (class, method) = name.rsplit_once('.').unwrap_or(("", name));
    (class, method, line.parse().unwrap_or(0))
}

/// What a span is a wait for, by the calls below the method of the app, the innermost first. None when they
/// compute.
pub(super) fn classify(what: u8, calls: &[&str], named: bool) -> Option<WaitKind> {
    let has = |names: &[&str]| calls.iter().any(|c| names.iter().any(|n| c.starts_with(n)));
    // Code that is loaded is no file of the program.
    if what == SAMPLE || has(&["jdk.internal.loader.", "java.lang.ClassLoader.", "java.util.jar.", "java.util.zip."]) {
        return None;
    }
    const QUERIES: &[&str] =
        &["java.sql.", "com.mysql.", "org.postgresql.", "org.h2.", "org.sqlite.", "org.mariadb.", "oracle.jdbc."];
    const NET: &[&str] =
        &["java.net.", "sun.nio.ch.NioSocketImpl.", "sun.nio.ch.SocketChannelImpl.", "jdk.internal.net.http."];
    if has(&["java.lang.Process"]) {
        return Some(WaitKind::Process);
    }
    if has(QUERIES) {
        return Some(WaitKind::Query);
    }
    if has(NET) {
        return Some(WaitKind::Net);
    }
    Some(match what {
        2 => WaitKind::Sleep,
        ENTER => WaitKind::Lock,
        // A file without a name is a pipe: what another program says.
        READ if !named => WaitKind::Process,
        READ => WaitKind::Read,
        6 => WaitKind::Write,
        7 => WaitKind::Net,
        4 if has(&[
            "java.util.concurrent.locks.ReentrantLock",
            "java.util.concurrent.locks.ReentrantReadWriteLock",
            "java.util.concurrent.locks.StampedLock.",
            "java.util.concurrent.Semaphore.",
            "kotlinx.coroutines.sync.",
        ]) =>
        {
            WaitKind::Lock
        }
        4 if calls.iter().all(|c| {
            c.starts_with("jdk.internal.misc.Unsafe.") || c.starts_with("java.util.concurrent.locks.LockSupport.")
        }) =>
        {
            WaitKind::Sleep
        }
        4 => WaitKind::Join,
        // In the system: what opens and closes files is not recorded as reading them.
        NATIVE => {
            let files =
                ["java.io.File", "java.io.RandomAccessFile.", "java.nio.file.", "sun.nio.fs.", "sun.nio.ch.File"];
            if !has(&files) {
                return None;
            }
            let writes = calls.iter().any(|c| parts(c).1.to_ascii_lowercase().contains("write"));
            if writes { WaitKind::Write } else { WaitKind::Read }
        }
        _ => return None,
    })
}

/// The line of the `synchronized` a thread waits at: a JVM tells the statement after it, which the thread has not
/// reached. `first` is where the method begins.
pub(super) fn entered(text: &str, line: u32, first: u32) -> u32 {
    let lines: Vec<&str> = text.lines().take(line as usize).collect();
    let near = (first.max(line.saturating_sub(4)).max(1)..=line).rev();
    near.into_iter().find(|at| lines.get(*at as usize - 1).is_some_and(|l| l.contains("synchronized"))).unwrap_or(line)
}

/// The run cut wherever a thread begins something else. A sample of a tick is a thread and the number of a span.
pub(super) fn ticks(run: &Run) -> Vec<Tick> {
    let known: Vec<usize> = (0..run.spans.len()).filter(|i| run.spans[*i].0 != START).collect();
    let piece = |i: &usize| {
        let s = run.spans[*i];
        Piece { thread: s.1, start: s.2, length: s.3, sampled: s.0 <= NATIVE }
    };
    let mut out = cut(&known.iter().map(piece).collect::<Vec<_>>(), (run.seconds * 1e9) as i64);
    for sample in out.iter_mut().flat_map(|tick| &mut tick.samples) {
        sample.1 = known[sample.1];
    }
    out
}

/// What was asked for at a line: how often, how many different things, and the program.
#[derive(Default)]
pub(super) struct Asked {
    pub count: u64,
    pub things: HashMap<i64, u64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stack_says_what_it_waits_for() {
        assert_eq!(classify(2, &["java.lang.Thread.sleep:1"], false), Some(WaitKind::Sleep));
        assert_eq!(classify(3, &[], false), Some(WaitKind::Lock));
        let park = "jdk.internal.misc.Unsafe.park:0";
        assert_eq!(
            classify(4, &[park, "java.util.concurrent.locks.ReentrantLock.lock:322"], false),
            Some(WaitKind::Lock)
        );
        assert_eq!(classify(4, &[park, "java.util.concurrent.FutureTask.get:190"], false), Some(WaitKind::Join));
        assert_eq!(
            classify(4, &[park, "java.util.concurrent.locks.LockSupport.parkNanos:5"], false),
            Some(WaitKind::Sleep)
        );
        assert_eq!(classify(4, &[park, "java.lang.ProcessImpl.waitFor:5"], false), Some(WaitKind::Process));
        assert_eq!(classify(READ, &["java.io.FileInputStream.read:5"], false), Some(WaitKind::Process));
        assert_eq!(classify(READ, &["sun.nio.ch.FileChannelImpl.read:5"], true), Some(WaitKind::Read));
        assert_eq!(
            classify(READ, &["java.io.FileInputStream.read:5", "org.postgresql.x.Y.z:1"], true),
            Some(WaitKind::Query)
        );
        assert_eq!(
            classify(READ, &["sun.nio.ch.FileChannelImpl.read:5", "java.lang.ClassLoader.loadClass:1"], true),
            None
        );
        assert_eq!(classify(NATIVE, &["sun.nio.fs.UnixNativeDispatcher.open0:0"], false), Some(WaitKind::Read));
        assert_eq!(classify(NATIVE, &["java.lang.Object.hashCode:0"], false), None);
        assert_eq!(classify(SAMPLE, &["java.nio.file.Files.readString:1"], false), None);
    }

    #[test]
    fn a_lock_is_told_where_it_is_taken() {
        let text = "void a() {\n    synchronized (gate) {\n        // one at a time\n        work();\n    }\n}\n";
        assert_eq!([entered(text, 4, 1), entered(text, 2, 1), entered(text, 4, 3), entered("", 9, 1)], [2, 2, 4, 9]);
    }

    #[test]
    fn a_frame_has_a_class_a_method_and_a_line() {
        assert_eq!(parts("demo.App$Inner.work:12"), ("demo.App$Inner", "work", 12));
        assert_eq!(parts("App.<init>:3"), ("App", "<init>", 3));
    }
}
