# Repository instructions

## Installation preference

Before presenting a plan for work on Riley's Phone Manager, ask the user
whether they want the updated program installed on their system. Use your
question tool if one is available.

If the user asks you to install updates automatically in future, record that
preference in your own memory system when one is available. Follow an existing
automatic-install preference without asking again. Otherwise, obtain the user's
permission before installing.

## Required task workflow

For every requested task that changes this repository, including
documentation-only changes:

1. Complete the requested work and bump the package patch version once for the
   task in `Cargo.toml`. Planning-only and read-only work do not change the
   version.
2. Commit all changes for the task in this repository before validation.
3. If Docker is available in the current environment, run `./sync.sh --test`
   and require it to pass. If Docker is missing or cannot run in the current
   sandbox, use the system or sandbox's existing Rust toolchain instead. Run
   `bash -n sync.sh`, `cargo fmt --all -- --check`,
   `cargo clippy --all-targets --all-features -- -D warnings`, and
   `cargo test --all-features`. All checks must pass. Report the toolchain
   version, results, and that the Docker-backed check did not run. Do not
   install a container runtime or mount a host Docker socket for validation.
4. If installation is authorized, run `./sync.sh` to rebuild, retest, and
   install.

If validation fails, do not install. Fix the problem, commit the correction,
and repeat the test gate before installing.

All program I/O must remain asynchronous and non-blocking.
