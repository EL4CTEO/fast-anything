# Command replay with Windows Batch and x86-64 Assembly

Use this route for programs that read a text value and print a result. The sample input is sent to standard input. A successful command must exit with status zero and produce nonempty UTF-8 output. Verification compares stdout byte for byte, including trailing whitespace.

## Windows Batch

[The parcel example](../examples/v4-batch/) reads a label such as `IT-0421` and prints its two-letter region. The provided labels cover four countries. Run this from the root of a built checkout on Windows.

```powershell
.\fast.cmd scan --cwd examples\v4-batch --inputs cases.json --focus region.cmd -- cmd.exe /d /q /c .\region.cmd
```

Write `.\region.cmd`, not `region.cmd`. Windows can be set to stop `cmd.exe` from looking in the current folder (the environment variable `NoDefaultCurrentDirectoryInExePath`, a hardening setting some PCs and tools turn on). Then a bare `region.cmd` is "not recognized" and the baseline fails. Fast Anything runs the command you give it as it is and does not add the folder. `.\region.cmd` works with and without the setting. When the baseline fails on a Windows with this setting, the error says so.

Every process receives one literal input. The command line is fixed. The test changes the fallback for an empty label. The four original examples still match. Replay adds the empty string and rejects the change before timing.

For a new project, copy the JSON array format from [cases.json](../examples/v4-batch/cases.json) and supply your own executable. Preserve line endings in the strings if the program depends on them. Keep command arguments separate and avoid executing input as shell code.

## x86-64 Assembly

[The flag counter](../examples/v4-assembly/) takes a 32-bit mask in a C driver and counts enabled flags in a hand-written x86-64 function. It uses Clang and an installed C toolchain for Windows or Linux on x86-64.

```sh
fast scan --cwd examples/v4-assembly --calls
```

The [build](../examples/v4-assembly/fast.toml) runs before measurement. The normal workload adds counts across the first 4,194,304 masks. Five [individual cases](../examples/v4-assembly/fast-replay.json) also exercise the top bit and the largest unsigned mask. The test discards the high bit in a disposable copy. The aggregate still agrees, but the fourth case fails.

See [the two integration tests](https://github.com/EL4CTEO/fast-anything/blob/v4.5.0/tests/v4-cli-drivers.test.mjs) and [the driver contract](call-replay.md). A driver observes the results the application chooses to expose. These examples do not trace arbitrary shell commands or assembly instructions.
