# Contributing to killport

Thank you for considering a contribution to killport! Please read our [Code of Conduct](CODE_OF_CONDUCT.md) first.

## Reporting bugs or requesting features

- Check the existing [issues](https://github.com/jkfran/killport/issues). If there is one that matches, add a comment or a reaction to it.
- Otherwise, create a new one. For a bug, include what `killport --version` and `killport --dry-run -vv <port>` print, and your operating system. Look at the output first: it contains the command lines of programs, and the names of containers. Both can have something in them that you don't want to share, such as passwords.
- Report security problems [in private](SECURITY.md).

## Contributing code

1. Fork the repository, and create a branch for your change.
2. Make your change, and add tests for it.
3. Run the checks below.
4. Describe the change in [CHANGELOG.md](CHANGELOG.md) if users will notice it.
5. Open a pull request that says what changes, and why.

You need Rust 1.88 or newer.

### Where things are

| Path | What it does |
|---|---|
| `src/main.rs`, `src/cli.rs`, `src/output.rs` | The command: its options, and what it prints |
| `src/lib.rs` | The library that the command uses |
| `src/find.rs` | Decides what uses a port, and whether killport may kill it |
| `src/kill.rs` | Kills it, and checks whether that worked |
| `src/system.rs` | What killport needs from the computer, and the names of the programs that containers and virtual machines depend on |
| `src/system/` | How that works on Linux, macOS, and Windows, and with Docker |
| `src/system/fake.rs` | A simulated computer for the tests of `find.rs` and `kill.rs` |
| `build.rs` | Writes the shell completions and the man page |

### Checks

```sh
cargo fmt
cargo clippy --all-targets
cargo test
```

The tests start their own servers on free ports between 20000 and 29999, and only kill those.

Some tests need more than Rust, so they only run if you ask for them:

```sh
# Needs Docker, or Podman with a `docker` command that uses it
docker pull nginx:alpine
cargo test --test containers -- --ignored

# Needs sudo without a password, or an administrator on Windows
cargo test --test permissions -- --ignored
```

If you interrupt the tests with Docker, this removes the containers that they leave behind:

```sh
docker rm --force $(docker ps --all --quiet --filter name=killport-test-)
```

If you can't run all of this, don't worry. For each pull request, all tests run on Linux, macOS, and Windows, once a maintainer has approved that.

## Releases

This is for maintainers:

1. Set the version in `Cargo.toml`, and run `cargo check`, which updates `Cargo.lock`.
2. In [CHANGELOG.md](CHANGELOG.md), give the changes a heading with the version and the date, such as `## [2.2.0] - 2027-02-03`. It goes below `## [Unreleased]`, which stays there for the next changes.
3. Merge that. When all checks on `main` have passed, a workflow publishes the version on crates.io and GitHub. If you want to wait with that, write `## [2.2.0] - Unreleased`, and replace that with the date later.

On the first day of each month, another workflow updates the dependencies, and releases that as a patch version, unless the last release is less than two weeks old. It includes fixes that nobody has released yet. If there are other changes under "Unreleased", it fails, because someone has to choose the version for them.
