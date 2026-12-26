<div align="center">

# killport

A command-line tool to kill processes and containers running on specified ports.

[![Crates.io](https://img.shields.io/crates/v/killport)](https://crates.io/crates/killport)
[![GitHub Stars](https://img.shields.io/github/stars/jkfran/killport)](https://github.com/jkfran/killport/stargazers)
[![License](https://img.shields.io/github/license/jkfran/killport)](LICENSE)
[![CI](https://github.com/jkfran/killport/actions/workflows/ci.yml/badge.svg)](https://github.com/jkfran/killport/actions/workflows/ci.yml)

</div>

```console
$ killport 3000
Successfully killed process 'node' (PID 4242) listening on port 3000
```

## Features

- **Easy to use** — give it a port, several ports, a range, or the name of a service
- **Containers** — works with Docker, OrbStack, Podman, Colima, and everything else that has Docker's API
- **Reliable** — waits until the port is free, and tells you if it isn't
- **Careful** — leaves programs alone that merely have an outgoing connection from that port number, and what your system and your containers depend on
- **List and dry run** — see what uses your ports, or what would be killed
- **Graceful** — let programs finish their work first, or send any signal (on Windows, only to containers)
- **Made for scripts** — JSON output and clear exit codes
- **Cross-platform** — Linux, macOS, and Windows
- **Shell completions** — for Bash, Zsh, and Fish

## Installation

### Homebrew

```sh
brew install killport
```

### Cargo

```sh
cargo install killport
```

### Shell script

```sh
curl -fsSL https://raw.githubusercontent.com/jkfran/killport/main/install.sh | sh
```

Add `$HOME/.local/bin` to your `PATH` if it's not already there.

### Binary releases

Download pre-built binaries from the [releases page](https://github.com/jkfran/killport/releases). Each release includes shell completions, a man page, and a file with the checksums. The Linux binaries are static: they don't use the system's C library, so they run on old distributions and on Alpine too (except on s390x, which needs glibc 2.34 or newer).

## Usage

```sh
killport [OPTIONS] [PORT]...
```

### Examples

Kill whatever listens on port 8080:

```sh
killport 8080
```

Kill what listens on several ports, on a range of ports, or on the port of a service:

```sh
killport 3000 8080 9090
killport 3000-3010
killport https
```

See what uses your ports. You can also ask for some of them, as in `killport --list 3000-3999`:

```console
$ killport --list
PORT   PROTOCOL  TYPE       PID      NAME
3000   tcp       process    4242     node
5432   tcp       container  -        shop-db
8080   tcp       process    -        (a process of user 'root')
```

See what would be killed:

```console
$ killport --dry-run 3000
Would kill process 'node' (PID 4242) listening on port 3000
```

Let programs finish their work first. They get a `SIGTERM`, and only what is still running after 10 seconds gets a `SIGKILL`. On Windows, this only works for containers, and [everything else](SIGNALS.md#windows) ends immediately:

```sh
killport --graceful --timeout 10 8080
```

Send another [signal](SIGNALS.md) than `SIGKILL`:

```sh
killport --signal SIGINT 8080
```

Kill only containers:

```sh
killport --mode container 8080
```

Free a port in a script, and don't fail if nothing uses it:

```sh
killport --no-fail 8080
```

### Options

| Option | Description |
|---|---|
| `-l, --list` | List what uses these ports, or any port, without killing it |
| `-m, --mode <MODE>` | Look for processes (`process`), containers (`container`), or both (`auto`, the default) |
| `-s, --signal <SIGNAL>` | The [signal](SIGNALS.md) to send, such as `SIGTERM`, `TERM` or `15` (default: `SIGKILL`) |
| `--graceful` | Send a `SIGTERM` first, and a `SIGKILL` to what is still running after the timeout. On [Windows](SIGNALS.md#windows), only containers can finish their work first |
| `--timeout <SECONDS>` | How long to wait until everything has stopped, or `0` to not check it (default: 5, or 1 for [signals](SIGNALS.md#what-killport-expects) such as `SIGHUP`) |
| `--dry-run` | Show what would be killed, without killing it |
| `--no-fail` | Don't treat it as a failure if nothing uses a port |
| `--json` | Print the results as [JSON](#json) |
| `-v, --verbose` | Show what killport does. Repeat it for more details (`-vv`) |
| `-q, --quiet` | Don't show warnings. Repeat it to hide errors, too (`-qq`) |
| `-h, --help` | Show help |
| `-V, --version` | Show version |

A port can be a number (`3000` or `:3000`), a range of up to 1024 ports (`3000-3010`), or a name from your system's list of services, which is `/etc/services` on Linux and macOS. With `--list`, a range can have any size.

### Exit codes

| Code | Meaning |
|---|---|
| `0` | It worked |
| `1` | Something went wrong, or something still uses a port |
| `2` | Nothing uses one of the ports, or a whole range of them (unless you use `--no-fail`) |

If several of these are true, `1` wins over `2`. With `2`, killport has still freed the other ports. Errors and warnings go to stderr.

### JSON

With `--json`, killport prints an array with an object for everything it has found on each port:

```json
[
  {
    "port": 3000,
    "protocols": [
      "tcp"
    ],
    "type": "process",
    "name": "node",
    "pid": 4242,
    "status": "killed",
    "error": null
  }
]
```

| Field | Value |
|---|---|
| `port` | The port |
| `protocols` | One or more of `tcp`, `udp` and `sctp` |
| `type` | `process` or `container` |
| `name` | The name of the program or container, or `null` if the system doesn't tell |
| `pid` | The process ID, or `null` for containers and if the system doesn't tell |
| `status` | What happened to it, see below |
| `error` | What went wrong, or `null` |

| Status | Meaning |
|---|---|
| `listening` | It listens on the port (`--list`) |
| `would_kill`, `would_signal` | It would get a signal (`--dry-run`) |
| `killed` | It's gone |
| `signaled` | It got the signal and is still running, which is fine for [this signal](SIGNALS.md#what-killport-expects), or with `--timeout 0` |
| `stopped_listening` | It has closed the port, but is still running, as far as killport can see |
| `failed` | It still uses the port, and `error` says why |

Later versions can add more fields and statuses.

There is no JSON if killport can't even look at the ports, for example because an option is wrong. The exit code is `1` then, and the message goes to stderr.

### How it works

killport kills everything that **listens** on the port. A program that just has an outgoing connection from that port number is left alone.

If a **container** publishes the port, killport kills the container instead of the process that forwards the port, such as `docker-proxy` or `OrbStack Helper`. If another program uses the same port next to the container, with another address, it's killed as well.

Then killport **waits** until everything has stopped, and checks that the ports are free. If something still uses one of them after 5 seconds, or something else has taken it over, it tells you and exits with `1`. It can't know what happens after that: systemd and other supervisors often start a program again a moment later. Stop their service instead.

It refuses to kill some things, and tells you what to do instead:

- **Processes of other users.** You need `sudo` for those, or an Administrator on Windows. If sudo says that it can't find killport, use `sudo "$(command -v killport)" 3000`.
- **systemd, launchd, and parts of Windows.** They can listen on a port for a service that only starts when it's needed. Killing them can end your session, stop other services, or restart the computer.
- **What containers and virtual machines depend on**, such as Docker Desktop, the virtual machine of Colima, WSL, or VirtualBox. Use `--mode process` to kill it anyway.
- **Programs that could forward the port to a container**, as far as killport can tell. It can also be a program that already had the port, because Colima and OrbStack start the container anyway. Use `--mode process` to kill it.
- **Containers that share a network**, like those of a Podman pod. It's impossible to tell which one uses the port. Stop the right one yourself, or the whole pod.
- **Programs that got the port from another user.** Every user can pass an open port on to a program that accepts such things, and wait until root kills it. Find out what it is before you use `kill`.

### Container runtimes

killport uses the same Docker as the `docker` command: the socket that `DOCKER_HOST` or the current Docker context points to. That covers Docker Desktop, OrbStack and Colima. Docker on other computers is ignored, and so is every other `tcp://` or `ssh://` address.

If Docker isn't running, or you don't have the permission to use it, killport uses Podman. On macOS, it finds Podman's default machine. On Linux, start the Docker-compatible API of Podman first:

```sh
systemctl --user enable --now podman.socket
```

If you can use both, killport uses Docker, unless you point `DOCKER_HOST` to Podman. This is its address on Linux:

```sh
export DOCKER_HOST="unix://$XDG_RUNTIME_DIR/podman/podman.sock"
```

### Inside a container

killport also works in a container, such as a CI job or a dev container:

- It frees the ports of this container. If it can use the Docker of the host, it ignores the containers of the host, unless you use `--mode container`. It tells you if one of them has the same port.
- It ignores the containers of rootless Podman and rootless Docker, too, because it can't tell whether they use the same ports. If they do, as in Toolbox, in Distrobox, or in a dev container with a Podman of its own, use `--mode container`.
- The main process of the container can't be killed from inside. Stop the container instead.
- Root can only see which ports the processes of other users have if the container was started with `--cap-add SYS_PTRACE`. The workers of servers such as nginx are an exception.

## Library

killport is also a Rust library. Turn off the default features, which are for the command:

```toml
[dependencies]
killport = { version = "2.1", default-features = false, features = ["containers"] }
```

```rust,no_run
use killport::{KillOptions, Killport, Mode};

fn main() -> std::io::Result<()> {
    let killport = Killport::new();
    for result in killport.kill([3000], Mode::Auto, &KillOptions::default())? {
        match result.result {
            Ok(_) => println!("{} doesn't use the port anymore", result.listener.service),
            Err(error) => println!("{} still does: {error}", result.listener.service),
        }
    }
    Ok(())
}
```

See the [documentation](https://docs.rs/killport) for the rest.

## Shell completions

Shell completions are included in release tarballs under `completions/`. To install:

**bash** — copy to `~/.local/share/bash-completion/completions/killport`

**zsh** — copy to a directory in your `$fpath` (e.g., `~/.zsh/completions/_killport`)

**fish** — copy to `~/.config/fish/completions/killport.fish`

## Contributing

Contributions are welcome. See [CONTRIBUTING.md](CONTRIBUTING.md) and [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md).

## License

[MIT](LICENSE)
