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

# Fast Anything

**Find slow code, see the evidence, and check whether your fix worked.** For developers and AI coding agents.

Give it a command you already run. Fast Anything runs it in a private copy of your project and names what costs the time. You or your agent edit the code. Then it tells you whether the command is faster and still gives the same result. It never edits your code.

**New in 4.5.2:** Java, Kotlin, C, C++, Lua and Blood now get the line, the cause and the waits too. That makes fourteen languages. `find`, `check` and `compare` also answer more exactly and more clearly. 4.5.1 brought four functions in place of the old tools, and no more automatic edits. See [what changed](CHANGELOG.md#452).

<p align="center">
  <picture>
    <source media="(prefers-reduced-motion: reduce)" srcset="docs/assets/terminal.png">
    <img src="docs/assets/terminal.gif" width="720" alt="fast find names the slow line, fast explain shows why, and fast check confirms the edit is faster with the same result">
  </picture>
</p>

## Install

```sh
npm i -g @el4cteo/fast-anything
fast doctor
```

Or run it once with `npx @el4cteo/fast-anything`. The command is `fast` (also `fast-anything`). Typing `fast` alone opens a menu.

You need Git and whatever runs your own command. Node.js 24.14 or newer is needed for the npm installer and to profile JavaScript and TypeScript. There are programs for Windows, Linux (glibc) and macOS, on x64 and arm64.

Coming from 4.5.0? Read [upgrading](docs/upgrading.md) first.

## First use

The example is in [examples/python](examples/python).

```console
$ fast find -- python app.py
  python app.py
  667.7 ms · 6.0 MiB of memory · 656.2 ms of CPU

   1  ██████████░░   83.1%  554.8 ms · Repeated search
      unique takes 83% of the run
      catalog.py:4 unique
      83.1%  4  if value not in seen:
      Try: Build a lookup once outside the loop and reuse it across iterations.

$ fast explain 1
  Costs          554.8 ms, 83.1% of the run
  At best        the whole run gets about 5.9× faster
  Cause          Repeated search
  How sure       Time measured, cause read from the code
```

Edit `catalog.py` yourself (or ask your agent) to look values up in a set, then check:

```console
$ fast check
  ✓ Faster: 19×, and the result is the same.

  Time           632.3 ms → 33.3 ms, 599.0 ms less (94.7%)
  Calls          23 calls repeated, and 2 of 2 planted errors caught
  Also passed    test
```

Times differ from computer to computer. In PowerShell, write `"--"` with quotes.

## Four functions

| Command | What it answers |
|---|---|
| [`fast find`](docs/find.md) | What makes this command slow? Computing, waits, locks, repeated reads, start-up, memory, leaks, growth with input size. |
| [`fast explain`](docs/find.md#explain) | Why this line, who calls it, how much time it costs and how sure we are. |
| [`fast compare`](docs/compare.md) | What got slower between two runs or two versions, and which commit did it. |
| [`fast check`](docs/check.md) | Is my edit faster, and is the result still right? Also limits, a check plan and noise. |

Also `report`, `history`, `init`, `languages`, `doctor`, `mcp` and [`pr`](docs/pull-requests.md): see [all commands](docs/cli.md).

## AI agents

The same four functions are MCP tools: `fast_find`, `fast_explain`, `fast_compare` and `fast_check`. From your project folder, print the settings and paste them into your agent:

```sh
fast mcp --config json
```

Use `--config toml` for TOML settings. See [agents](docs/agents.md) and the [skill](skills/fast-anything/SKILL.md).

## Languages

| Level | What you get | Languages |
|---|---|---|
| Complete | Function, line, cause and waits | Python, JavaScript, TypeScript, Go, Rust, C#, Java, Kotlin, C, C++, Lua, Blood, PowerShell, Shell |
| Functions | The time of each function | Ruby, PHP, CUDA, Swift, R, Scala, Dart |
| Command | Time and resources of the whole command | Everything else, such as Zig, Julia or SQL |

`fast languages` shows what is installed on your computer. [Details](docs/languages.md)

## Privacy and safety

- Fast Anything runs on your computer. It has no account and sends no telemetry.
- Fast Anything never edits your files. Commands run in a private copy that leaves out `.env` files, SSH keys and other credential files. (`find --scenario` also starts your service in the project folder.)
- Saved runs are kept in `.fast-anything` in your home folder, or in `FAST_ANYTHING_HOME`.
- A private copy is not a sandbox. Your command runs with your permissions and can use the network. Run only code you trust. Read [safety](docs/safety.md).

## Documentation

[CLI](docs/cli.md) · [Find](docs/find.md) · [Check](docs/check.md) · [Compare](docs/compare.md) · [Pull requests](docs/pull-requests.md) · [Configuration](docs/configuration.md) · [Languages](docs/languages.md) · [Agents](docs/agents.md) · [Safety](docs/safety.md) · [Upgrading](docs/upgrading.md) · [Architecture](docs/architecture.md) · [Release notes](CHANGELOG.md#452)

## Credits and license

[Meet the contributors](CONTRIBUTORS.md) · [Report an issue](https://github.com/EL4CTEO/fast-anything/issues) · [Sponsor development](https://github.com/sponsors/EL4CTEO) · [Neon](https://neon.com) sponsors Fast Anything through its open source program.

<a id="license"></a>Choose either [Apache 2.0](LICENSE-APACHE) or [MIT](LICENSE-MIT).
