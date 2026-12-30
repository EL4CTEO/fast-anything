# Moving from 4.0.1 to 4.5

The commands `fast` and `fast-anything` start the same CLI. Verify the selected install with `fast --version`. Build or install both the CLI and the native package from the same release.

## Before your first verification

1. Re-scan the project. The source graph cache is versioned. A missing call count now appears as `null` when sampling cannot count calls.
2. For compiled projects, set `checks.build` in `fast.toml` before the scan. Use a project-relative command and write compiled output to a fresh ignored path in the private checkout. Verify that every wrapper actually invokes that output. The `build` parameter to `fast_verify` belongs to a port.
3. MCP clients have 15 tools by default, including `fast_diagnose`. All 14 default names in 4.0.1 remain available. Clients using `mcp --legacy-tools` retain the 24 older names.
4. Review the time estimate. Copy, build, warmup, checks, replay and comparison costs depend on the command. A quick scan can lack input counts. The first estimate uses assumptions until the tool has local observations.

## Sessions and rollback

Both versions share the project writer lock and keep ordinary sessions under `~/.fast-anything/v4/<project key>/<session id>/`. The `engine` field identifies the writing version. Use `FAST_ANYTHING_HOME` to separate installations during testing. The [local performance memory](performance-memory.md) is keyed by engine version.

- Ordinary 4.0.1 sessions can be inspected and undone in 4.5. Current private-file exclusions still apply.
- New sessions that require confirmation store their record in `session-confirmation.json`. A 4.0.1 client skips these records, including for apply and undo. Finish or undo them in 4.5. On rollback select an ordinary session by explicit ID, since the latest visible session may have changed.
- Keep older private 5.0.0 confirmation records away from 4.0.1 with a separate `FAST_ANYTHING_HOME`. They can still use the legacy filename until saved by 4.5. Retain the original directory until migration and undo are verified.
- Remove any new configuration keys such as `[proof] early_stop` before opening the project in 4.0.1.

## Confirm the selected patch

Use [`--confirm`](search.md#confirm-one-patch-after-selection) for a second comparison of the selected patch with new copies and a fresh run order. Leave time for both stages and use an unpinned seed. If the second comparison fails or cannot finish, there is no confirmed winner. Test separate inputs independently. See [evaluation](evaluation.md) for identifying the exact diff that was checked.

## Timing behavior

A comparison round consists of the original, an unchanged control and the candidate. A clearly separated result may settle after four or more complete rounds. Explicit `--runs N` disables early stopping. Read the actual sample counts and `timing.settled`. Set `early_stop = false` under `[proof]` for fixed first passes. A pinned order disables [paired proof](paired-proof.md).

The worker can reuse tracked-file facts after a clean Git check. It runs eligible setup checks side by side and retries failures serially. This may raise CPU or memory use during setup. Timing runs remain serial.

## Additional commands

- [Scale](scale.md) compares a command over several input sizes.
- [Compare](compare.md) reads saved scans. A difference between scans is a lead to investigate.
- [Noise](noise.md) measures variation in the unchanged workload on the current system.
