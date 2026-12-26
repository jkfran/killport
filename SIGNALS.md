# Signals

killport sends a `SIGKILL`, unless you choose another signal with `--signal`:

```sh
killport --signal SIGTERM 8080
```

You can also write `sigterm`, `TERM` or `15`. Only the numbers 1, 2, 3, 6, 9, 14 and 15 work, because the others can mean something else on another system.

## What killport expects

These signals are meant to end a program. killport waits up to 5 seconds until it has exited, and it's an error if the program still uses the port then. You can change that with `--timeout`. With `--timeout 0`, killport only sends the signal, and doesn't check whether that had an effect.

| Signal | Description |
|---|---|
| `SIGKILL` | Ends the program immediately. It can't be ignored |
| `SIGTERM` | Asks the program to stop, so that it can finish its work first |
| `SIGINT` | What Ctrl+C sends |
| `SIGQUIT` | What Ctrl+\\ sends. Many programs write down their state for debugging |
| `SIGABRT` | What a program sends itself when something is wrong |

`--graceful` combines two of them: a `SIGTERM` first, and a `SIGKILL` if the program is still running after the timeout. The timeout can't be `0` then. Containers can be set up to stop with another signal than `SIGTERM`, and `--graceful` respects that.

Programs can use all other signals for something else. Many servers reload their configuration when they get a `SIGHUP`, for example. If the program is still running a second later, killport just reports that it sent the signal.

| Signal | Description |
|---|---|
| `SIGHUP` | The terminal was closed, or: reload the configuration |
| `SIGUSR1`, `SIGUSR2` | Whatever the program wants them to mean |
| `SIGSTOP` | Pauses the program. It can't be ignored |
| `SIGTSTP` | What Ctrl+Z sends |
| `SIGCONT` | Continues a program that was paused |
| `SIGTTIN`, `SIGTTOU` | A program in the background uses the terminal |
| `SIGWINCH` | The size of the terminal has changed |
| `SIGPIPE` | Nobody reads the output anymore |
| `SIGCHLD` | A child process has stopped |
| `SIGURG`, `SIGIO` | There is news about a socket or file |
| `SIGALRM`, `SIGVTALRM`, `SIGPROF` | A timer has run out |
| `SIGXCPU`, `SIGXFSZ` | The program has used too much processor time, or has written a file that is too large |
| `SIGSEGV`, `SIGBUS` | Wrong use of memory |
| `SIGFPE`, `SIGILL`, `SIGSYS` | Wrong calculation, instruction, or system call |
| `SIGTRAP` | Used by debuggers |
| `SIGPWR`, `SIGSTKFLT` | Power failure, unused (only on Linux) |
| `SIGEMT`, `SIGINFO` | Unused, what Ctrl+T sends (only on macOS) |

## Windows

Windows has no signals. The signals that are meant to end a program end it immediately, without letting it finish its work, so `--graceful` makes no difference for processes. The program has the exit code 1 then, as with `taskkill /F`. The other signals are an error. Linux containers get all signals, even on Windows.
