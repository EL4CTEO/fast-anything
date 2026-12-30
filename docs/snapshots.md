# Creating a private snapshot

Each scan starts from a fresh copy. Git supplies the tracked and visible
untracked paths, including ignore rules inherited from a parent repository.
The snapshot reads the current bytes on disk, including edits made after
staging. It skips deleted paths, dependency folders and common credential
names. A project under an ignored parent can still use its own ignore rules.

The private repository has its own index, object store and checkout.
Local attributes disable line ending conversion and clean/smudge filters.
The original checkout, branch and index stay untouched. As before, avoid
concurrent writes while scanning. This is a sequence of reads across files,
without a filesystem-wide lock. A file that grows or shrinks during the
streamed read can stop the scan. A later scan reads the files again even if
their sizes and timestamps are unchanged.

## What changed

On Windows, Git projects of all sizes now use `git fast-import` to build
one pack in the private repository. The reader groups up to 32 small files
or 3 MiB and streams files larger than 256 KiB in chunks. While Git consumes a batch,
the reader can prepare one more. The importer skips delta searches between
neighboring files, stores the content without compressing it and streams large
blobs through Git starting at the 1 MiB threshold. It does not wait for the disk
to confirm the pack. Git still creates the working files. The pack takes about
as much space as the project's files.

The importer records accepted paths as it goes. Other platforms and
standalone projects reuse paths from the private Git staging check, which
also preserves executable modes where supported. Both paths use the
resulting inventory to discover package dependencies. Deleted manifests
cannot cause a dependency directory to be linked in the private copy.
The parent snapshot skips nested untracked Git worktrees. Tracked
submodules and linked source paths still require a narrower project root.
The snapshot reads both commit and tree IDs from the final commit, with
no second file listing. Applying a change still checks the current tree
against the saved tree ID.

An application can share installed packages and a Python virtual
environment with its private checkouts. Workspace package links point at
the copy. Use trusted code and disposable inputs. See the [architecture
guide](architecture.md) for session storage and cancellation.

## Local measurements

These are elapsed milliseconds for `Vault.snapshot()` alone. Each call
used a fresh destination on Windows with Node 26.14.0 and Git 2.56.1.
The baseline used the snapshot implementation from `77167b987b3c`.
Three pairs alternated which implementation ran first. The timer covered
inventory, import, checkout and mounting dependencies. It excluded process
startup, validation and cleanup. No project workload ran.

| Local input | Paths | Before | V4 | Median change |
|---|---:|---|---|---:|
| VS Code at `17baf841131a` with local fixtures | 8,137 | 10027, 9168, 10321 | 7319, 6926, 7004 | 30.1% less time |
| Zod at `3b946107b6c9` with local fixtures | 536 | 1253, 1310, 1208 | 933, 949, 971 | 24.3% less time |

Both projects used five Git invocations per snapshot, down from eight.
The private pack directory grew from 25.58 to 30.06 MB for VS Code and
from 6.98 to 7.31 MB for Zod. These exploratory runs shared the machine
with other development work. They describe two local inputs and do not
predict end-to-end scan speed on another host.

The source index stayed byte-identical in each run, `git diff-files`
reported a clean checkout and both implementations produced the same
Git tree ID for each input.

| Input | Snapshot tree |
|---|---|
| VS Code | `408ee958b55122d9e90ee7c8dadcf290692f7980` |
| Zod | `d16372e29b37283ced20c149ff9356eb616ccaaa` |

Run `npm run build:ts` and `node --test tests/v4-snapshot.test.mjs`
for independent Git tree verification, identical-timestamp edits, binary
files, skipped paths, import errors and cleanup.
