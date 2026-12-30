# Moving from V1 to V3

V1 found the hottest functions and had your agent port them to Rust, one at a time. V3 starts from the same measurement and asks a wider question: what is the cheapest verified change that makes this command faster? Often that is a fix in the language you already use. A port is still available, to Rust or to another language, and it is judged by the same checks.

Upgrade with `npm i -g @el4cteo/fast-anything@3`. To stay on V1, pin it with `npm i -g @el4cteo/fast-anything@1`.

## What changed at a glance

| | V1 | V3 |
|---|---|---|
| Result | A Rust crate switched in at run time | A patch you review with `diff`, then `apply` or `undo` |
| Same-language fixes | No | Yes, with `--native` |
| Port targets | Rust | Rust, C++, Zig, Go and others found on your machine |
| Where trials run | In your project | In private copies. Your files change only on `apply` |
| State | In the project | Sessions under `~/.fast-anything`, or `FAST_ANYTHING_HOME` |
| Install | npm or `cargo install` | npm only |
| Runtime | A single binary | Node 24.14 or newer, plus a prebuilt worker |

## Commands

| V1 | V3 |
|---|---|
| `scan -- CMD` | `scan -- CMD`. Add `--quick` for a first look. Each scan prints a session ID |
| `go --agent claude -- CMD` | `go --auto --agent claude -- CMD`. Without `--agent`, `go` tries only the built-in edits |
| `port [id]` | `prepare --port --target rust --focus FILE::FUNCTION`, then edit the copy it prints |
| `verify` | `verify --attempt a1` |
| `enable` | `apply`, after reading `diff` |
| `disable` | `undo` |
| `bench` | Part of `verify` and `go`. Timings are in `status --details` and `report` |
| `check` | No direct equivalent. See below |
| `report`, `status`, `doctor`, `languages` | Same names |
| `scan --android` | Not in 3.0. Keep V1 for device profiling |

New in V3: `inspect` lists workloads without running anything, `context` explains a hotspot and its callers, `plan` ranks strategies, `history` lists sessions, and `init` writes a `fast.toml`.

## Things to know before you upgrade

**Ports made by V1 stay as they are.** V3 does not read V1 state and does not manage V1 ports. If a project has V1 ports enabled, keep using V1 for that project, or run `fast-anything disable` with V1 first and start again with a V3 scan.

**`FAST_ANYTHING_DISABLE=1` still works for ports.** A V3 port loads behind a guard that falls back to the original when the variable is set or the library cannot load. A same-language fix is ordinary source and has no switch. Use `undo` or your version control.

**CI.** V1's `check` replayed enabled ports on every build. In V3 an applied change is part of your source, so your own tests and benchmarks guard it. To gate a change before it lands, run `fast verify --session ID --attempt a1 --json` where the session lives. Exit code 3 means it did not qualify.

**Exit codes.** 0 for a completed command, 1 for an error, 3 when `verify` or `go` ends without a verified winner, 130 when interrupted.

**Agents.** The MCP server is still `fast-anything mcp`. 4.5 lists 15 `fast_*` tools and includes five skills. Remove the V1 plugin before adding Fast Anything 4.5. See the [agent guide](agents.md).

**Speed of a scan.** A V3 scan takes longer than a V1 scan because it also snapshots the project, records calls and maps the source. On twelve public repositories the median was 0.74 s for V1 and 6.23 s for `scan --quick`. In exchange V3 named a project function in all twelve, against six for V1. See the [comparison](repositories.md).

**Crates.io.** The `fast-anything` crate stays at V1. V3 is a Node CLI with a Rust worker and is published to npm.
