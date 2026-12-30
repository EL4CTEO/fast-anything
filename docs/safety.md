# Running a project safely

The private copy protects your working files from ordinary edits during a trial. The commands in that copy still run as your operating system user. They can read environment variables, use the network, call other tools and write outside the copy. Dependencies may be linked to installed directories.

## Before the first run

1. Review the project, including its workload, build, tests, package scripts, plugins and `fast.toml`. Check the command and working directory your MCP client will use.
2. Use disposable input and test accounts. Keep production credentials and cloud access out of the environment. For an unfamiliar project, review it first and use a separate restricted account or disposable virtual machine.
3. Keep session storage private. By default Fast Anything uses `.fast-anything` in your home directory. You can set `FAST_ANYTHING_HOME` to a private directory outside the project. A session can contain source copies, command output, recorded arguments, reports and patches. Review them before sharing.

## What goes into a copy

Git ignore rules apply to untracked files. A separate set of exclusions applies even to tracked files and matches names without regard to case. Examples include `.env`, `.env.*`, `.npmrc`, `.pypirc`, `.netrc`, `_netrc`, common SSH key names, `.ssh`, `.aws`, `.kube`, `.gnupg`, private key stores and Terraform state files. A file with an unrelated name can still contain secrets. Move sensitive data out of the project before running it.

## Before changing your files

- Inspect the diff, the files covered by the proof and the test results. A workload comparison covers the observed command and its checks. Use `--confirm` for a second measurement of one selected patch.
- Give an MCP client permission to apply or undo only when you want that operation. Keep the session directory under your control. Checksums help detect accidental changes to saved results. They cannot establish who created a session.
- If files have changed since scanning, save your work and rescan. If a rollback reports a conflict, compare the current files with your own version history before restoring anything. Fast Anything 4.5 applies its current private-file exclusions to older sessions as well.

If you suspect a security problem, contact the maintainer privately. Include the version, platform and a minimal example with synthetic data. Keep credentials, raw session directories and private project files out of public issues.
