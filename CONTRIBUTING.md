# Contributing to killport

Thank you for considering a contribution to killport! Please read our [Code of Conduct](CODE_OF_CONDUCT.md) first.

## Reporting bugs or requesting features

- Check the existing [issues](https://github.com/jkfran/killport/issues). If there is one that matches, add a comment or a reaction to it.
- Otherwise, create a new one. For a bug, include what `killport --version` and `killport --dry-run -vv <port>` print, and your operating system. Look at the output first: it contains the command lines of programs, which can have passwords in them.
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
| `src/system/` | Everything that is different on Linux, macOS, and Windows, and Docker |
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

If you can't run all of this, don't worry. For each pull request, all tests run on Linux, macOS, and Windows, once a maintainer has approved that.
