# Architecture

Fast Anything is one Rust program, `fast`. The npm package only installs it and starts it. The command line and the MCP server use the same four functions.

| Crate | Job |
|---|---|
| `fa-app` | The `fast` program: commands, MCP, saved runs, reports and the menu |
| `fa-worker` | Runs project code in its own process: profiles and checks |
| `fa-measure` | Runs commands and collects profiles and calls |
| `fa-profiles` | Function profilers for the other languages |
| `fa-lang-python`, `fa-lang-node` | Python and JavaScript or TypeScript support |
| `fa-graph` | Map of functions, calls and imports |
| `fa-detect` | Turns measurements and code into problems |
| `fa-proof` | Compares the results of two versions |
| `fa-stats` | The statistics behind timing answers |
| `fa-sys` | Processes, Git and files |
| `fa-core` | Shared data types and configuration |
| `tree-sitter-blood` | Grammar for the Blood language |

Inside `fa-app/src`:

| Folder | Job |
|---|---|
| `cli/` | What was typed: commands, options, help and the menu |
| `mcp.rs` | The same four commands as tools for AI agents |
| `engine.rs` | What each command does, from its options to its answer |
| `find/` | Where the time goes: problems, causes and languages |
| `measure/`, `service/`, `leaks/` | Measuring commands, servers and memory that stays |
| `check/` | Comparing two versions: `check`, `compare`, limits, plans and pull requests |
| `store/` | Saved runs and private copies |
| `project/` | What a project can run |
| `show/` | The answer as a page, drawn in the terminal, as HTML and as Markdown |

A `find` makes a private copy, runs your command, and saves the measurements. `explain` reads them. `check` makes two more copies and runs the original and your version in turns.

To build from source you need Rust 1.101 or newer, a linker and Git:

```sh
npm run build
```

This runs `cargo build --release -p fa-app` and puts the program in `bin/`.
