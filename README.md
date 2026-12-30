<p align="center">
  <picture>
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/wordmark-gap-on-light.svg">
    <img src="docs/assets/wordmark-gap.svg" alt="Fast Anything" width="460">
  </picture>
</p>

<p align="center">
  <a href="https://www.npmjs.com/package/@el4cteo/fast-anything"><img src="https://img.shields.io/npm/v/@el4cteo/fast-anything?color=f74c00&label=npm" alt="npm"></a>
  <a href="https://crates.io/crates/fast-anything"><img src="https://img.shields.io/crates/v/fast-anything?color=f74c00" alt="crates.io"></a>
  <a href="https://github.com/EL4CTEO/fast-anything/stargazers"><img src="https://img.shields.io/github/stars/EL4CTEO/fast-anything?color=f74c00" alt="GitHub stars"></a>
  <a href="#license"><img src="https://img.shields.io/badge/license-MIT%20%7C%20Apache--2.0-555" alt="MIT or Apache-2.0"></a>
</p>

<p align="center">
  Sponsored by&nbsp;
  <a href="https://neon.com">
    <picture>
      <source media="(prefers-color-scheme: light)" srcset="docs/assets/neon-light.svg">
      <img src="docs/assets/neon-dark.svg" alt="Neon" width="100" align="middle">
    </picture>
  </a>
</p>

<p align="center">
  <a href="#quick-start">Quick start</a> · <a href="#features">Features</a> · <a href="#ai-agents-and-mcp">AI agents</a> · <a href="#cross-language-optimization">Porting</a> · <a href="#supported-languages">Languages</a> · <a href="#documentation">Docs</a>
</p>

# Fast Anything 4.5

**Fast Anything is an open-source profiler and code optimizer for developers and AI coding agents.**

Give it a command you already run. Fast Anything finds bottlenecks and tests changes in a copy of your project. Compare runtime, memory and output side by side, then review the diff and choose what to apply.

<p align="center">
  <picture>
    <source media="(prefers-reduced-motion: reduce)" srcset="docs/assets/terminal-v4.5.png">
    <img src="docs/assets/terminal-v4.5.gif" width="960" alt="Fast Anything compares three edits to an invoice report, shows the winning diff and asks before applying it">
  </picture>
</p>

<p align="center"><em>Recorded in the 4.5 terminal menu with waiting time shortened. <a href="#quick-start">Run the invoice example</a>.</em></p>

## Quick start

With Node.js 24.14+, npm and Git, install the current public release and open the menu from your project directory.

```sh
npm install --global @el4cteo/fast-anything
fast-anything
```

Choose **Try an example** to explore the CLI or **Make it faster** to test a command from your project. Check your version with `fast-anything --version`.

The examples below use the `fast` alias included in 4.5. If npm installs 4.0.1, use the source build below to try 4.5.

> [!IMPORTANT]
> Run trusted commands on disposable data. Even in a project copy, commands have your permissions and can reach external services. [Safety guide](docs/safety.md)

<details>
<summary><strong>Build from source</strong> and run the invoice example</summary>

From the 4.5 checkout, with Rust 1.101+ and a native linker installed, run the following commands. [Windows setup](docs/windows.md)

```sh
npm ci
npm run build
node dist/cli.js --cwd examples/ts-invoices
```

Choose **Make it faster** and select **invoices**. Review the patch before applying it. For the other examples below, replace `fast` with `node dist/cli.js` from the repository root and use `--cwd` to select your project.

</details>

## Features

| What you want to know | What Fast Anything checks |
| --- | --- |
| Where does the time go? | [Profile a command](docs/cli.md) and trace expensive calls, repeated work, startup and child processes. |
| Can this code run faster? | [Try built-in edits or your own patch](docs/search.md) in a private copy. Compare repeated runs against the original and an unchanged control. |
| Does the change preserve behavior? | Run project checks, compare outputs and [replay calls](docs/call-replay.md) where supported. |
| What does the speedup cost? | Track CPU time, peak memory, I/O and available GPU counters. Set [resource limits](docs/limits.md) or check for [memory growth](docs/leaks-node.md). |
| Will it hold up on larger inputs? | [Scale the workload](docs/scale.md), [compare saved scans](docs/compare.md) and [measure timing noise](docs/noise.md). |
| Which change caused a slowdown? | [Compare Git revisions](docs/regressions.md) or [review a pull request](docs/pull-requests.md) locally. |

For a Python project with a repeatable `report.py` command, start with a profile and try a same-language edit.

```sh
fast scan -- python report.py
fast optimize --native --confirm -- python report.py
fast diff
```

`--confirm` retests the selected patch in fresh copies. If the evidence is inconclusive, Fast Anything can finish without a winner. Review the diff before using `fast apply`. Use `fast undo` to revert an applied patch.

## AI agents and MCP

Fast Anything includes **[15 MCP tools](docs/agents.md#tool-map)** for measuring and editing code and **[5 skills](docs/agents.md#included-skills)** that guide your agent through each decision.

From the project directory, print the configuration for your MCP client.

```sh
fast mcp --config json
```

Add the generated entry to your client’s settings. Use `--config toml` for TOML clients. [Agent setup](docs/agents.md)

| Skill | Try asking your agent |
| --- | --- |
| [fast-anything](skills/fast-anything/SKILL.md) | “Find a repeatable command that represents our invoice export. Tell me what you would measure.” |
| [fast-profile](skills/fast-profile/SKILL.md) | “Why is the export slow? Show me the most expensive call and its callers. Leave the code unchanged.” |
| [fast-optimize](skills/fast-optimize/SKILL.md) | “Speed up the export. Try reusing the currency formatter and check that every invoice total still matches.” |
| [fast-resources](skills/fast-resources/SKILL.md) | “Check whether memory keeps growing across repeated exports or just peaks during one run.” |
| [fast-verify](skills/fast-verify/SKILL.md) | “Compare my patch with the original. Show me the timing uncertainty, peak memory and failed checks before I decide.” |

## Cross-language optimization

> Should I optimize this Python function in place or move it to Rust?

When a function profile is available, your agent can use the measured share of runtime to estimate how much a port could speed up the whole command. It can weigh that potential gain against data conversion, build requirements and maintenance.

If you choose a port, the agent can prepare just that function in a private copy. Compare the full command, including startup and data transfer, against the original and a same-language alternative. [How agents evaluate a port](skills/fast-optimize/references/porting.md)

## Supported languages

<p align="center">
  <img src="docs/assets/languages/python.svg" alt="Python" title="Python" width="36" height="36">
  <img src="docs/assets/languages/javascript.svg" alt="JavaScript" title="JavaScript" width="36" height="36">
  <img src="docs/assets/languages/typescript.svg" alt="TypeScript" title="TypeScript" width="36" height="36">
  <img src="docs/assets/languages/go.svg" alt="Go" title="Go" width="36" height="36">
  <img src="docs/assets/languages/c.svg" alt="C" title="C" width="36" height="36">
  <img src="docs/assets/languages/cplusplus.svg" alt="C++" title="C++" width="36" height="36">
  <img src="docs/assets/languages/csharp.svg" alt="C#" title="C#" width="36" height="36">
  <img src="docs/assets/languages/java.svg" alt="Java" title="Java" width="36" height="36">
  <img src="docs/assets/languages/kotlin.svg" alt="Kotlin" title="Kotlin" width="36" height="36">
  <img src="docs/assets/languages/php.svg" alt="PHP" title="PHP" width="36" height="36">
  <img src="docs/assets/languages/ruby.svg" alt="Ruby" title="Ruby" width="36" height="36">
  <img src="docs/assets/languages/swift.svg" alt="Swift" title="Swift" width="36" height="36">
</p>

Fast Anything recognizes **62 source families**. It includes **function profiling for 21** and can check calls in **50**, including Vue and Svelte components rendered on Node.js.

| Languages and runtimes | Function profiling | Call verification |
| --- | --- | --- |
| **3** · Python, JavaScript and TypeScript (Node.js for JS/TS) | Built in | Replay, generated inputs and checks for observed writes |
| **18** · Blood, C, C++, C#, CUDA (host code), Dart, Go, Java, Kotlin/JVM, Lua, PHP, PowerShell, R, Ruby, Rust, Scala, Shell (Bash 5+) and Swift | Built in | Automatic probes for eligible functions |
| **2** · Vue and Svelte | Node.js profiles the generated JavaScript | Automatic probes in eligible component scripts during server-side rendering |
| **27** · Includes GDScript, Julia, Luau and Zig | Custom profiler | Automatic probes for eligible functions |
| **12** · Includes SQL, Solidity and WebAssembly | Custom profiler | Supply a driver for calls or use stdin cases for the whole command |

Built-in profilers use your local runtime or compiler. A scan can capture a call even when it only measures the whole command. For any language, you can compare a repeatable command with observable results. Automatic edits vary by language.

Run `fast languages --language rust` for one language or `fast doctor --details` to check local tools. [Language requirements and examples](docs/languages.md)

## Documentation

- **Getting started** · [CLI reference](docs/cli.md) · [Upgrade from 4.0.1](docs/migrating-from-v4.md) · [4.5 release notes](CHANGELOG.md#450)
- **Optimization** · [Search and verification](docs/search.md) · [Call replay](docs/call-replay.md) · [TypeScript projects](docs/typescript.md)
- **Monitoring** · [Memory leaks](docs/leaks-node.md) · [Build size](docs/size.md) · [Resource limits](docs/limits.md) · [Local services](docs/services.md)
- **Development** · [Project checks](docs/checks.md) · [Pull requests](docs/pull-requests.md) · [Regression testing](docs/regressions.md) · [Testing and packaging](docs/testing.md)

## Community and sponsors

[Meet the contributors](CONTRIBUTORS.md) · [Report an issue](https://github.com/EL4CTEO/fast-anything/issues) · [Sponsor development](https://github.com/sponsors/EL4CTEO)

[Neon](https://neon.com) sponsors Fast Anything through its open source program.

<details>
<summary>Star history</summary>

<a href="https://www.star-history.com/#EL4CTEO/fast-anything&amp;Date">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=EL4CTEO/fast-anything&amp;type=Date&amp;theme=dark">
    <img alt="GitHub star history for Fast Anything" src="https://api.star-history.com/svg?repos=EL4CTEO/fast-anything&amp;type=Date" width="100%">
  </picture>
</a>

</details>

## License

Choose either [Apache 2.0](LICENSE-APACHE) or [MIT](LICENSE-MIT).
