# Contributing

Riley's Phone Manager is open to contributions from people and their agents.
Bug fixes, documentation, and support for other Linux desktop environments are
welcome. Open an issue to discuss an idea, or submit a pull request with the
change and how you tested it.

Run `./sync.sh --test` before asking for review. It uses Docker and runs the
shell checks, Rust formatting check, Clippy, and Rust tests. Installing the
program is optional for contributors; `./sync.sh` builds, tests, and installs
it when you want to try it locally.

`Cargo.lock` is intentionally ignored. Docker builds resolve dependencies in a
temporary writable workspace, so different builds may select different versions.
Agents should also follow [AGENTS.md](AGENTS.md).
