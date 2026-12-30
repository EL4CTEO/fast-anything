# Function replay for Ruby, PHP and PowerShell

Use `--calls` to require replay of a function reached by a trusted workload. Run the matching command from the project root. These examples assume the script is in that directory.

```sh
fast scan --calls --focus main.rb::unique -- ruby main.rb
fast scan --calls --focus main.php::unique_ids -- php main.php
fast scan --calls --focus main.ps1::Get-SquareSum -- pwsh -NoProfile -File main.ps1
```

The scan runs the workload in a disposable copy with a probe at the selected function’s entry. Verification runs the original and candidate in separate copies. At the first call, each probe replays the input list in order, then in reverse, and exits. A guard lets recursive calls execute their usual bodies. Timed workload runs and delivered patches contain no probe code.

## Eligible functions

| Runtime               | Supported declarations                                                                                                                                                                                                                                                         | What recording observes                                                   |
| --------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------- |
| Ruby 2.7+ with `json` | Top-level `def` and `def` in a class, with ordinary positional arguments, with or without parentheses. A method of a class records its receiver as the first argument                                                                                                          | Arguments before and after the call, return value and elapsed nanoseconds |
| 64-bit PHP 8.1+       | Global functions and methods of classes, static or not, in one PHP section and at most one namespace. Parameters may be untyped or typed, scalars, arrays or classes. Reference parameters such as `array &$ids` are supported. A method records `$this` as the first argument | Arguments before and after the call, return value and elapsed nanoseconds |
| PowerShell 7.2+       | Top-level `function` with inline parameters or a leading `param(...)` block. Supports untyped parameters, `object`, `array`, `string`, `bool`, 32- and 64-bit signed and unsigned integers and their one-dimensional arrays, doubles, `hashtable` and `pscustomobject`.        | Arguments at entry. The original success stream passes through unchanged. |

All three compare return values and caller-visible argument mutations during replay. In PHP, changes to a by-value array stay local to the function. PowerShell replay collects the success stream as an assignment would. It binds typed arrays before invoking the function so element updates remain visible. Untyped numbers and lists round-trip as JSON values, which can lose runtime-specific type information. Use declared PowerShell types when widths matter.

## Limits

- Use fixed positional signatures and deterministic functions. Discovery skips ambiguous names, nested definitions and unsupported syntax. Examples include Ruby blocks as parameters, methods of modules, method-level `ensure` and `rescue`, PHP generators, traits and braced namespaces, and PowerShell advanced functions. Complex literals and dynamic redefinitions can exclude an entire file.
- The probes accept booleans, UTF-8 strings, nulls where permitted, safe integers and bounded lists. Ruby and PHP also accept finite floats, keyed collections (Ruby hashes and sets, PHP keyed arrays), Ruby symbols, PHP enums and objects of the program's own classes with their private state. PowerShell also accepts doubles, hashtables, ordered dictionaries, `ArrayList`, `List[T]` of the common element types and custom objects made of note properties. An object reached twice stays one object. They skip unsupported inputs such as cyclic arrays, closures, objects of built-in classes and integers outside ±9,007,199,254,740,991. Wider integer results use decimal strings.
- Recording retains up to 16 calls and 8 MiB total, with at most 2 MiB of arguments per call. Call data may contain sensitive application values. Use `--whole` for workload-only verification when inputs should stay out of the replay session.
- The comparison covers the submitted cases. It cannot establish behavior for other inputs, arbitrary side effects, concurrent mutation, runtime monkey-patching or code that inspects its call stack. Keep project tests for these cases. A trusted `fast-replay.json` driver can cover signatures and data types outside automatic discovery.

After `npm run build:ts`, run `node --test tests/v4-calls-scripting.test.mjs`. The tests execute disposable copies of the three examples and skip runtime-specific checks when the corresponding interpreter is unavailable.
