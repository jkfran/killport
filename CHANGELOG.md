# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [2.1.0] - 2026-12-26

### Added
- `--list` shows what uses your ports, or just some of them, without killing it
- `--json` prints the results as JSON for scripts. It also works with `--list` and `--dry-run`
- `--graceful` lets programs finish their work first. They get a `SIGTERM`, and only what is still running after a while gets a `SIGKILL`. On Windows, only containers can do that
- `--timeout` sets how long killport waits until everything has stopped
- A port can be written as `:3000`, as a range such as `3000-3010`, or as the name of a service such as `https` ([#7](https://github.com/jkfran/killport/issues/7))
- A signal can be written as `TERM` or `15`, too
- Releases have a file with the checksums of all downloads, `SHA256SUMS`

### Changed
- killport waits until everything it killed has stopped, so the port is free when it's done. If something still uses the port after 5 seconds, or if something else has taken it over, that's an error with exit code 1. It used to say "Successfully killed" right after sending the signal
- If another program uses the same port as a container, with another address, killport kills both. It used to kill the container without mentioning the program. Colima and OrbStack also start a container if a program already has its port. If it isn't clear which of them really uses it, killport only kills the container, and tells you how to kill the program
- The messages have the name and process ID of a program. On Linux, they used to have the whole command line, which can contain passwords. You can still see it with `-vv`
- `-vv` only shows what killport itself does. It used to include everything that Docker says about your containers
- Wrong options lead to exit code 1 instead of 2, because 2 means that nothing uses a port
- With `--mode container`, it's an error with exit code 1 if Docker is there but can't be used, for example because you don't have the permission, and there is no Podman either. killport used to say that nothing was found
- Signals that aren't meant to end a program, such as `SIGHUP`, are reported as sent, not as a kill. On Windows, which can't send them, they are an error. killport used to end the program there, no matter what the signal was, or whether it even exists
- killport uses the same Docker as the `docker` command, so it finds the containers of Docker contexts too, such as those of Colima. It used to need `DOCKER_HOST` for that. Docker on other computers is still ignored
- Unless you use `--mode process`, killport doesn't kill what containers or virtual machines depend on, such as Docker Desktop, the port forwarders of Podman and WSL, the `ssh` that forwards all ports for Colima, or a virtual machine of VirtualBox. That includes a `docker-proxy` without a container, because Docker starts it a moment before the container. With Podman on a Mac, killport used to kill the program that connects all containers, and report a success
- If systemd or launchd listens on a port for a service that starts when it's needed, such as SSH, killport tells you to stop the service. It used to send them the signal, which can end everything that a user runs or, as root, restart the computer. It's the same with `svchost`, which can run many services of Windows at once
- On Windows, what killport ends gets the exit code 1, as with `taskkill /F`. It used to be 0, so whatever had started the program took that for a success
- The downloads are about half as large
- Building killport needs Rust 1.88 or newer (it was 1.86)

### Fixed
- If killport runs in a container that can use the Docker of its host, such as a CI job or a dev container, it leaves the containers of the host alone. It used to kill the one with the same port on the host, although that has nothing to do with the port in this container. If you want that, use `--mode container`. killport tells you if there is such a container
- If killport runs in a container and can't kill its main process, or can't see a process of another user, it says so. It used to report a success, or that nothing was found
- If killport runs as root in a container, it also kills the workers of servers such as nginx, which run as another user. It used to kill only their main process and report a success, although the workers still used the port
- A program that uses several of the given ports is reported for each of them. `killport 3000 3001` used to kill it, but then said that nothing was found on the second port and exited with code 2
- If a process of another user uses the port, killport says so and suggests `sudo`. It used to say that nothing was found. This is an error with exit code 1, even with `--no-fail`. On Windows, the same goes for ports that Windows itself uses, for IIS for example
- If killport can't find out which ports are in use, that's an error. It used to say that nothing was found
- If one process on a port can't be killed, the others still are
- killport leaves a program alone if it has got the port from a program of another user, because that can be a trick to end it. It tells you about it instead
- killport finishes its work if nothing reads its output anymore, as in `killport 3000 3001 3002 | head -1`. It used to end there, before it had killed everything
- If Docker doesn't respond, killport stops looking for containers after 10 seconds, and continues with processes unless you use `--mode container`. It used to wait for two minutes, and that for each port
- Podman containers are found, and so are containers that publish a UDP port. killport used to kill only the process that forwards the port, while the container kept running. If Docker isn't running, or you don't have the permission to use it, you don't need to set `DOCKER_HOST` for Podman. The containers of a pod share their ports, so killport tells you to stop those yourself
- On Windows, killport leaves programs alone that only use a UDP port to send something to a server
- On Windows, killport leaves a program alone if it only has the same process ID as the one that opened the port. Windows keeps a port open while another process still uses it, and gives the ID to a new program in the meantime. killport used to kill that one. Now it tells you which process can still use the port. That happens with the development server of Flask, for example
- On Windows, administrators can kill services that run as another user. That used to fail with the error `0x5`, unless killport was started from PowerShell. If you aren't allowed to end a process, `--dry-run` already tells you to try again as Administrator
- On Linux, killport finds programs whose main thread has ended while others continue
- On macOS, killport finds programs whose name is long and contains letters such as `é` or `語`. It used to say that nothing was found if macOS had cut the name within such a letter
- In Zsh, completion also works for options after a port
- If root unpacks one of the downloads, the files belong to root. They used to belong to whoever has the user ID 1001, or 501 on a Mac

### Library
- The interface is new, because the old one had no way to tell what really happened. It has two main functions: `find` returns what uses some ports, and `kill` returns what happened to it. Your code has to change for that, even though this is a minor version. If it can't yet, `killport = "~2.0"` stays with the old one
- To switch, replace `Killport::with_real_deps()` with `Killport::new()`, `find_target_killables` with `find`, and `kill_service_by_port` with `kill`. If you only want to kill some of the things that `find` returns, use `kill_listeners` instead of `Killable::kill`
- It no longer brings the dependencies of the command line if you turn off the default features. Finding containers is a feature too, `containers`

### Dependencies
- Updated every direct dependency to its latest version, including bollard 0.22, libproc 0.15, nix 0.32 and windows-sys 0.101. Indirect ones are as new as the crates that use them allow
- killport has 131 direct and indirect dependencies now, instead of 181

## [2.0.4] - 2026-12-25

### Fixed
- The Linux downloads start on older systems again, and now on Alpine too. Since v2.0.1 they needed glibc 2.34, so they didn't start on Debian 11, Ubuntu 20.04 or anything older. They are now static binaries that don't use the system's C library, except on s390x, which still needs glibc 2.34 or newer
- `install.sh` no longer fails while a new version is being released. Releases became public before all their files were uploaded

### Changed
- The Windows download is built with Microsoft's toolchain (MSVC) instead of MinGW. Its name stays the same

## [2.0.3] - 2026-12-23

### Fixed
- Only processes listening on the port are killed. Programs that merely had an outgoing connection from that port number, such as a browser or a sync client, used to be killed too. On Windows this covers TCP only, because Windows doesn't report which UDP sockets are connected
- Port 0 is rejected. It used to kill unrelated processes that own a socket that was never bound, including macOS system services
- `install.sh` puts `killport` in `~/.local/bin` again. Since v2.0.0 it reported success but left the binary in a `killport-<target>` folder there, which is safe to delete. It now stops with an error if the download fails or the binary doesn't run, and it works on ppc64le

### Security
- Updated `url` and `serde_json` to versions without known vulnerabilities (RUSTSEC-2026-0592, RUSTSEC-2026-0649, RUSTSEC-2026-0650, RUSTSEC-2026-0659)

### Dependencies

- Dependency updates now skip versions that need a newer Rust than the supported minimum (1.86)
- Updating aho-corasick v1.1.4 -> v1.1.5
- Updating android_system_properties v0.1.5 -> v0.1.7
- Updating anstream v1.0.0 -> v1.0.1
- Updating anstyle v1.0.14 -> v1.0.15
- Updating anstyle-parse v1.0.0 -> v1.0.1
- Updating anstyle-query v1.1.5 -> v1.1.6
- Updating anstyle-wincon v3.0.11 -> v3.0.12
- Updating autocfg v1.5.1 -> v1.5.2
- Removing bitflags v1.3.2
- Removing bitflags v2.13.1
- Adding bitflags v2.13.2
- Updating bollard v0.21.0 -> v0.21.1
- Updating bstr v1.13.0 -> v1.14.0
- Updating bumpalo v3.20.3 -> v3.20.4
- Updating bytes v1.12.1 -> v1.12.2
- Updating cc v1.4.0 -> v1.15.0
- Updating cfg-if v1.0.4 -> v1.0.5
- Updating chrono v0.4.45 -> v0.4.46
- Updating clap v4.6.5 -> v4.6.10
- Updating clap_builder v4.6.5 -> v4.6.10
- Updating clap_complete v4.6.8 -> v4.6.12
- Updating clap_derive v4.6.4 -> v4.6.9
- Updating clap_lex v1.1.0 -> v1.1.2
- Updating clap_mangen v0.3.0 -> v0.3.4
- Updating colorchoice v1.0.5 -> v1.0.6
- Updating crc32fast v1.5.0 -> v1.5.6
- Removing defmt v1.1.1
- Removing defmt-macros v1.1.1
- Removing defmt-parser v1.0.0
- Updating either v1.17.0 -> v1.19.0
- Updating env_filter v2.0.0 -> v2.1.0
- Updating env_logger v0.11.11 -> v0.11.13
- Updating errno v0.3.14 -> v0.3.15
- Updating find-msvc-tools v0.1.9 -> v0.1.18
- Updating flate2 v1.1.9 -> v1.1.11
- Updating form_urlencoded v1.2.2 -> v1.2.3
- Updating futures-channel v0.3.33 -> v0.3.34
- Updating futures-core v0.3.33 -> v0.3.34
- Updating futures-macro v0.3.33 -> v0.3.34
- Updating futures-sink v0.3.33 -> v0.3.34
- ...and 65 more transitive updates

## [2.0.2] - 2026-08-01

### Dependencies

- build(deps): bump the cargo-minor-patch group with 3 updates (#52)
- build(deps): bump the cargo-minor-patch group with 3 updates (#51)
- build(deps): bump regex in the cargo-minor-patch group (#50)
- Updating bitflags v2.13.0 -> v2.13.1
- Updating bstr v1.12.3 -> v1.13.0
- Updating bytes v1.12.0 -> v1.12.1
- Updating cc v1.2.66 -> v1.4.0
- Updating cfg_aliases v0.2.1 -> v0.2.2
- Updating clang-sys v1.8.1 -> v1.9.1
- Updating clap v4.6.4 -> v4.6.5
- Updating clap_builder v4.6.2 -> v4.6.5
- Updating clap_complete v4.6.7 -> v4.6.8
- Updating displaydoc v0.2.6 -> v0.2.7
- Updating either v1.16.0 -> v1.17.0
- Updating fastrand v2.4.1 -> v2.5.0
- Updating futures-channel v0.3.32 -> v0.3.33
- Updating futures-core v0.3.32 -> v0.3.33
- Updating futures-macro v0.3.32 -> v0.3.33
- Updating futures-sink v0.3.32 -> v0.3.33
- Updating futures-task v0.3.32 -> v0.3.33
- Updating futures-util v0.3.32 -> v0.3.33
- Updating glob v0.3.3 -> v0.3.4
- Updating http v1.4.2 -> v1.5.0
- Updating http-body v1.0.1 -> v1.1.0
- Updating http-body-util v0.1.3 -> v0.1.4
- Updating hyper v1.10.1 -> v1.11.0
- Updating hyper-named-pipe v0.1.0 -> v0.1.1
- Updating jiff v0.2.31 -> v0.2.35
- Adding jiff-core v0.1.0
- Updating jiff-static v0.2.31 -> v0.2.35
- Updating memchr v2.8.2 -> v2.8.3
- Updating mio v1.2.1 -> v1.2.2
- Updating portable-atomic v1.13.1 -> v1.14.0
- Updating proc-macro2 v1.0.106 -> v1.0.107
- Updating quote v1.0.46 -> v1.0.47
- Updating rustversion v1.0.22 -> v1.0.23
- Updating serde v1.0.228 -> v1.0.229
- Updating serde_core v1.0.228 -> v1.0.229
- Updating serde_derive v1.0.228 -> v1.0.229
- Updating serde_json v1.0.150 -> v1.0.151
- Updating serde_repr v0.1.20 -> v0.1.21
- Updating simd-adler32 v0.3.9 -> v0.3.10
- Updating socket2 v0.6.4 -> v0.6.5
- ...and 5 more transitive updates

### Changed
- Minimum supported Rust version corrected from 1.74 to 1.86 — the actual floor of the current dependency tree — and now enforced by a dedicated CI job

### Fixed
- Killing multiple ports no longer stops at the first port that errors; all ports are processed and the exit code reflects the worst outcome (error > not found > success)
- Windows: no longer attempts to kill PID 0 (`[System Process]`, owner of TIME_WAIT entries) or PID 4 (System), which failed with error 0x57
- macOS: processes holding more than 1024 file descriptors could have their listening sockets missed; the fd list is now sized to the process's actual fd count
- macOS: a process exiting mid-scan no longer aborts the whole port lookup
- Linux: port lookup scans `/proc` once for all matching socket inodes instead of once per inode, and no longer returns duplicate entries when several fds match the port
- Linux: processes with unreadable command lines fall back to the short process name instead of being skipped
- Container runtime detection and kills honor `DOCKER_HOST` (colima, podman, remote docker)
- Container kills reuse the shared tokio runtime instead of building a new one per container

## [2.0.1] - 2026-07-06

### Dependencies

- build(deps): bump bollard from 0.20.2 to 0.21.0 (#48)
- build(deps): bump clap_mangen from 0.2.31 to 0.3.0 (#49)
- build(deps): bump the cargo-minor-patch group with 10 updates (#47)
- Removing android-tzdata v0.1.1
- Updating anstyle v1.0.13 -> v1.0.14
- Removing anyhow v1.0.102
- Updating autocfg v1.5.0 -> v1.5.1
- Removing bitflags v2.11.0
- Adding bitflags v1.3.2
- Adding bitflags v2.13.0
- Updating bstr v1.9.1 -> v1.12.3
- Updating bumpalo v3.16.0 -> v3.20.3
- Updating bytes v1.11.1 -> v1.12.0
- Updating cc v1.2.56 -> v1.2.66
- Updating chrono v0.4.38 -> v0.4.45
- Updating clang-sys v1.7.0 -> v1.8.1
- Updating clap_lex v1.0.0 -> v1.1.0
- Updating colorchoice v1.0.4 -> v1.0.5
- Adding defmt v1.1.1
- Adding defmt-macros v1.1.1
- Adding defmt-parser v1.0.0
- Updating displaydoc v0.2.5 -> v0.2.6
- Updating either v1.15.0 -> v1.16.0
- Removing equivalent v1.0.2
- Updating fastrand v2.3.0 -> v2.4.1
- Removing foldhash v0.1.5
- Updating getrandom v0.4.2 -> v0.4.3
- Updating glob v0.3.1 -> v0.3.3
- Removing hashbrown v0.15.5
- Removing hashbrown v0.16.1
- Updating http v1.4.0 -> v1.4.2
- Updating hyper v1.8.1 -> v1.10.1
- Updating iana-time-zone v0.1.60 -> v0.1.65
- Updating icu_collections v2.1.1 -> v2.2.0
- Updating icu_locale_core v2.1.1 -> v2.2.0
- Updating icu_normalizer v2.1.1 -> v2.2.0
- Updating icu_normalizer_data v2.1.1 -> v2.2.0
- Updating icu_properties v2.1.2 -> v2.2.0
- Updating icu_properties_data v2.1.2 -> v2.2.0
- Updating icu_provider v2.1.1 -> v2.2.0
- Removing id-arena v2.3.0
- Updating idna_adapter v1.2.1 -> v1.2.2
- ...and 72 more transitive updates

## [2.0.0] - 2026-03-08

### Added
- Shell completions for bash, zsh, and fish (generated at build time)
- Man page generation at build time
- `--no-fail` flag to exit successfully even when no process is found
- SIGPIPE handling for clean pipe behavior (e.g., `killport 8080 | head`)
- PID deduplication on Linux and macOS (prevents duplicate kill attempts)
- IPv6 and UDP test coverage on macOS
- CHANGELOG.md

### Changed
- **Breaking**: Exit code 2 when no matching process or container is found (was 0). Use `--no-fail` to restore previous behavior
- Updated Cargo.toml keywords for better discoverability
- Renamed Docker-specific types to generic container types (works with OrbStack, Podman, etc.)
- Container runtime detection: skip native processes when containers own the port (fixes OrbStack crash)

### Fixed
- Duplicate process entries when a process listens on both IPv4 and IPv6
- Killing container runtime's port forwarder process (e.g., OrbStack Helper) instead of the container

## [1.1.0] - 2024-11-20

### Added
- Docker container support: kill containers by port
- `--mode` flag: `auto`, `process`, `container`
- `--dry-run` flag for safe inspection
- Docker daemon protection (filters docker-proxy, dockerd processes)
- Verbosity control with `-v`/`-q` flags
- Integration tests with mock process compilation

### Changed
- Default signal changed to SIGKILL (was SIGTERM)

## [1.0.0] - 2024-06-15

### Added
- Windows support via `windows-sys` crate
- Windows process enumeration using `GetExtendedTcpTable`/`GetExtendedUdpTable`
- Cross-platform signal abstraction (`KillportSignal`)
- macOS CI testing

### Changed
- Restructured codebase with platform-specific modules

## [0.9.2] - 2023-11-10

### Fixed
- Security: bumped rustix dependency

### Changed
- Updated snapcraft configuration

## [0.9.1] - 2023-10-15

### Changed
- Updated all dependencies
- Windows memory management improvements (proper buffer reallocation)
- Replaced repetitive `get_processes` code with macro

## [0.9.0] - 2023-09-20

### Added
- Windows support (initial)
- Parent process traversal on Windows
- Windows release builds in CI

## [0.8.0] - 2023-07-10

### Fixed
- IPv6 error handling for TCP/UDP entries (avoid unwrap panics)

## [0.7.0] - 2023-05-15

### Added
- Signal specification support (`-s`/`--signal` flag)
- Support for SIGTERM, SIGINT, SIGHUP, and other Unix signals

## [0.6.0] - 2023-03-20

### Changed
- Improved release packaging
- Removed deb packaging

## [0.5.0] - 2023-02-15

### Added
- macOS support via `libproc` crate
- UDP port detection
- Install script for macOS users

## [0.1.0] - 2023-01-10

### Added
- Initial release
- Linux process detection via `/proc` filesystem
- TCP port killing
- Snap package support
- Basic CI/CD pipeline

[Unreleased]: https://github.com/jkfran/killport/compare/v2.0.0...HEAD
[2.0.0]: https://github.com/jkfran/killport/compare/v1.1.0...v2.0.0
[1.1.0]: https://github.com/jkfran/killport/compare/v1.0.0...v1.1.0
[1.0.0]: https://github.com/jkfran/killport/compare/v0.9.2...v1.0.0
[0.9.2]: https://github.com/jkfran/killport/compare/v0.9.1...v0.9.2
[0.9.1]: https://github.com/jkfran/killport/compare/v0.9.0...v0.9.1
[0.9.0]: https://github.com/jkfran/killport/compare/v0.8.0...v0.9.0
[0.8.0]: https://github.com/jkfran/killport/compare/v0.7.0...v0.8.0
[0.7.0]: https://github.com/jkfran/killport/compare/v0.6.0...v0.7.0
[0.6.0]: https://github.com/jkfran/killport/compare/v0.5.0...v0.6.0
[0.5.0]: https://github.com/jkfran/killport/compare/v0.1.0...v0.5.0
[0.1.0]: https://github.com/jkfran/killport/releases/tag/v0.1.0
