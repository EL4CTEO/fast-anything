//! The causes Fast Anything knows: their names, what to try, and what must stay the same.

use serde::Serialize;

/// What kind of cost a problem is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Type {
    Compute,
    Wait,
    Lock,
    Repeat,
    Startup,
    Memory,
    Disk,
    Process,
    Library,
    Runtime,
}

pub fn type_of(kind: &str) -> Type {
    match kind {
        "n-plus-one" | "repeated-io" | "repeated-call" => Type::Repeat,
        "io-in-loop" | "disk" => Type::Disk,
        "sequential-waits" | "polling" | "idle-wait" | "await-in-loop" | "idle" | "network" | "query" => Type::Wait,
        "lock-wait" => Type::Lock,
        "slow-startup" => Type::Startup,
        "memory-churn" => Type::Memory,
        "library-hotspot" | "library" => Type::Library,
        "process" => Type::Process,
        "loading" | "top-level" | "collector" | "outside" => Type::Runtime,
        _ => Type::Compute,
    }
}

/// Counted during the run by the worker. For every other kind the cost is measured and the cause is read
/// from the code.
pub fn is_counted(kind: &str) -> bool {
    matches!(
        kind,
        "n-plus-one"
            | "repeated-io"
            | "repeated-call"
            | "sequential-waits"
            | "lock-wait"
            | "idle-wait"
            | "polling"
            | "slow-startup"
            | "memory-churn"
    )
}

/// The time goes into waiting, so the function's own computing says little about it.
pub fn is_wait(kind: &str) -> bool {
    matches!(kind, "n-plus-one" | "sequential-waits" | "repeated-io" | "polling" | "lock-wait" | "idle-wait")
}

/// Explains processor time in the function that holds the pattern.
pub fn is_structural(kind: &str) -> bool {
    matches!(kind, "nested-loop" | "recursion-without-memo") || on_its_line(kind)
}

/// Patterns whose cost is paid on the very line they are found at.
pub fn on_its_line(kind: &str) -> bool {
    matches!(
        kind,
        "linear-search-in-loop"
            | "sort-in-loop"
            | "regex-compile-in-loop"
            | "deep-copy-in-loop"
            | "serialize-in-loop"
            | "queue-on-array-in-loop"
            | "string-concat-in-loop"
            | "array-append-in-loop"
    )
}

pub fn name(kind: &str) -> String {
    match kind {
        "n-plus-one" => "N+1 requests",
        "sequential-waits" => "Serial waits",
        "repeated-io" => "Repeated I/O",
        "memory-churn" => "Allocations",
        "hot-compute" => "CPU time",
        "repeated-call" => "Repeated inputs",
        "slow-startup" => "Startup",
        "library-hotspot" => "Library call",
        "linear-search-in-loop" => "Repeated search",
        "string-concat-in-loop" => "String building",
        "array-append-in-loop" => "Growing an array",
        "await-in-loop" => "Await inside a loop",
        "io-in-loop" => "I/O inside a loop",
        "outside" => "Start and end",
        "workload" => "Whole command",
        _ => return crate::words::sentence(&crate::words::plain(kind)),
    }
    .to_string()
}

/// What to try, and what must stay the same. Nothing for a kind that only says where the time goes.
pub fn advice(kind: &str) -> Option<(&'static str, &'static str)> {
    Some(match kind {
        "n-plus-one" => (
            "Collect the lookup keys, fetch a batch and map results back to the original order.",
            "Check duplicate keys, missing rows, transaction boundaries and query counts.",
        ),
        "repeated-io" => (
            "Read it once and keep what was read, or ask for many items at once.",
            "Check freshness, permissions, retries and write ordering.",
        ),
        "sequential-waits" => (
            "Identify independent waits and test a small concurrency limit.",
            "Keep dependent operations in order. Check backpressure, cancellation and partial failures.",
        ),
        "polling" => (
            "Wait for the event itself (a callback, a condition, a notification) instead of asking again after a pause.",
            "Keep the timeout and what happens when the event never comes.",
        ),
        "lock-wait" => (
            "Hold the lock for less time: do slow work before taking it, or split the data it protects.",
            "Every access that needs the lock must still take it, always in the same order.",
        ),
        "idle-wait" => (
            "Find out what the pause is for. Remove it, shorten it, or do other work meanwhile.",
            "A pause can be there to respect a limit of another service. Keep it if so.",
        ),
        "process" => (
            "Start the program once for many items, or do its work inside this one.",
            "Keep its exit code, its error output and the order of the results.",
        ),
        "library" => (
            "Call the library fewer times with more data each time, or compare another one that does the same.",
            "Check the same inputs, including empty and wrong ones.",
        ),
        "loading" => (
            "Load modules only when they are first needed, and leave out those that are not used.",
            "Some modules do something when they load. Keep that and its order.",
        ),
        "top-level" => (
            "Move this work into a function so that it runs only when it is needed.",
            "Other files may rely on what this code prepares.",
        ),
        "collector" => ("Make fewer short-lived objects in the busiest loop.", "Compare peak memory too."),
        "idle" => (
            "Look at what the program waits for: a pause, another program, the network or a lock.",
            "The wait may protect an order or a limit.",
        ),
        "outside" => {
            ("Give the command more work, so that starting the program weighs less.", "Use the same input every time.")
        }
        "memory-churn" => (
            "Find the largest temporary collections. Fuse passes or reuse a private buffer.",
            "Compare peak memory and allocations. Check ownership and retained references.",
        ),
        "repeated-call" => (
            "Keep the answers already given, with a key that covers every input, and use them again.",
            "Check mutation, invalidation, bounded memory and whether equal results must be distinct objects.",
        ),
        "serialization" => (
            "Avoid intermediate encodings and compare a batched or streaming conversion.",
            "Check byte order, escaping, malformed inputs and output equivalence.",
        ),
        "slow-startup" => (
            "Defer optional imports until first use and time both startup and that first request.",
            "Preserve initialization order, errors and side effects.",
        ),
        "library-hotspot" => (
            "Reduce the number of calls across the library boundary, or compare its bulk API.",
            "Check dependency versions and behavior on invalid inputs.",
        ),
        "slow-tests" => (
            "Share expensive immutable setup where isolation permits.",
            "Rerun the affected tests individually and in a different order.",
        ),
        "nested-loop" => (
            "Index repeated lookups. For grids, hoist invariant work and traverse in storage order.",
            "Preserve duplicates, stable ordering and floating-point summation order.",
        ),
        "linear-search-in-loop" => (
            "Build a lookup once outside the loop and reuse it across iterations.",
            "Preserve equality rules, missing entries, first matches and changes during iteration.",
        ),
        "sort-in-loop" => (
            "Move invariant sorting outside the loop or maintain the required order incrementally.",
            "Check equal keys, comparator side effects and mutation of the original collection.",
        ),
        "regex-compile-in-loop" => (
            "Compile an invariant pattern once within the parent operation.",
            "Preserve flags, match state and when invalid expressions throw.",
        ),
        "deep-copy-in-loop" => (
            "Copy only the fields that change, or construct the final value in one pass.",
            "Check aliasing and whether callers can observe later mutations.",
        ),
        "serialize-in-loop" => (
            "Move invariant encoding out of the loop or encode a batch once.",
            "Compare output ordering, error handling and special values.",
        ),
        "queue-on-array-in-loop" => (
            "Test a cursor or deque for repeated operations at the front of the collection.",
            "Check memory retention, empty reads and whether the array escapes.",
        ),
        "string-concat-in-loop" => (
            "Compare accumulating pieces and joining once for large inputs.",
            "Measure short and long inputs and check coercion and empty output.",
        ),
        "array-append-in-loop" => (
            "Collect the items in a list that can grow, or let the loop return them all at once.",
            "Check that nothing else holds the array, and that one item or none still gives an array.",
        ),
        "recursion-without-memo" => (
            "Check for overlapping subproblems and test a local table or iterative solution.",
            "Verify the base cases, recursion order and memory bound.",
        ),
        "await-in-loop" => (
            "Trace data dependencies between iterations before trying bounded parallel work.",
            "An await in a loop alone is no evidence that iterations are independent.",
        ),
        "disk" => (
            "Read or write only the part that is needed, in large pieces, and keep what is used again.",
            "Check that the file cannot change in between, and that everything written still arrives.",
        ),
        "network" => (
            "Ask once for many items, keep answers that stay valid, or ask while other work goes on.",
            "Keep timeouts, retries, limits of the service and the order of results.",
        ),
        "query" => (
            "Ask for all rows in one query, and check that the columns searched have an index.",
            "Keep the transaction, the order and the missing rows as they are.",
        ),
        "io-in-loop" => (
            "Measure the calls made per item and test batching if the reads are independent.",
            "A loop alone cannot establish an N+1 problem. Check write order and missing results.",
        ),
        _ => return None,
    })
}

/// The parts of a run that belong to no function, in words.
pub fn part(kind: &str) -> Option<&'static str> {
    Some(match kind {
        "project" => "Your functions, with the libraries they call",
        "loading" => "Loading modules",
        "top-level" => "Top-level code of your files",
        "collector" => "Garbage collection",
        "idle" => "Waiting",
        "library" => "Library code no function of yours called",
        "runtime" => "Work of the runtime itself",
        "outside" => "Starting and ending the runtime",
        _ => return None,
    })
}
