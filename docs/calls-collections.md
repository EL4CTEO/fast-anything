# Indexing repeated membership checks

When a captured Rust or Go function scans an integer slice for every probe, Fast Anything can try building one hash set per call. Only the lookup slice goes into the set. The outer loop still visits every probe in its original order, including duplicates.

For example, given lookup values `[7, 7, 2]` and probes `[2, 4, 7, 2]`, the two-slice counting rules return `3` and the Rust filter returns `[2, 7, 2]`. Duplicates in the lookup slice do not multiply a match.

| Rule | Recognized computation |
|---|---|
| `rust-index-membership-count` | Loop over a borrowed integer slice, use `contains` on the other slice and increment a `usize` counter |
| `rust-index-membership-filter` | Use the same membership test and push each matching probe into a new `Vec` |
| `rust-distinct-count` | Scan one borrowed integer slice, push previously unseen values into a fresh `Vec` and return its length |
| `rust-distinct-values` | Return the same vector of first occurrences in input order |
| `go-index-membership-count` | Two range loops over integer slices, with an increment followed by `break` on equality |

The distinct rules use a 256-entry presence table for byte keys. For wider integers they keep the original linear search until 256 distinct values have appeared, then index that prefix in a hash set if input remains. This avoids hashing when a long input repeats just a few keys. The threshold is a heuristic. For input `[7, 7, 2, 7]`, they return `2` and `[7, 2]`. The values rule keeps the original vector and pushes a value only when insertion into the set succeeds.

Captured rules require the declaration name and line and a complete matching loop. Two-slice rules require the same integer type on both sides. Without capture, the Rust workload fallback requires a single matching distinct loop in the target file. The editor leaves the signature and surrounding source intact. Rust rules skip files with local traits or imports outside the standard library because a custom method can take precedence over a slice method. It skips ambiguous declarations, comments in the matched code, side effects, alternative equality tests and loops that count every matching pair.

For `n` probes and `m` lookup elements, building a set changes the worst-case nested scan of `n × m` comparisons to roughly `n + m` operations on average. The index takes additional memory and may slow down small inputs. Compare the candidate against the original under call replay, then check timing and memory on the full workload before accepting a change.
