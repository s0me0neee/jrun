# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## What this is

`jrun` is a CLI tool written in Rust that compiles and runs Java source files. It discovers all `java`/`javac` installations on the system, lets the user pick a specific toolchain version, and delegates compilation to `javac` via the `duct` crate.

## Commands

```bash
# Build
cargo build

# Build release
cargo build --release

# Compile and run a Java file (uses config defaults)
cargo run -- <path/to/file.java>

# List all detected Java/JavaC installations
cargo run -- --list

# Use a specific javac/jvm version (prefix match: "21" matches "21.0.2")
cargo run -- --javac 21 <file.java>
cargo run -- --javac 21 --jvm 17 <file.java>   # split compiler/runtime
cargo run -- --jvm 17 <file.java>               # config javac, explicit jvm

# Several files or a directory; --main picks the entry class when >1 has main
cargo run -- src/ --main App

# Pass program arguments after --
cargo run -- Main.java -- arg1 arg2

# Rebuild + rerun on every .java change; --force ignores the up-to-date check
cargo run -- --watch Main.java
cargo run -- --force Main.java

# Override output directory for .class files (default: a temp dir, removed
# afterwards, when running a single file; otherwise the current dir)
cargo run -- --output <dir> <file.java>

# Enable all warnings and treat them as errors (-Xlint:all -Werror)
cargo run -- -W <file.java>
cargo run -- --wall <file.java>

# Persist the selected toolchain as the new default
cargo run -- --javac 21 --set-default

# Format (rustfmt.toml: max_width=80)
cargo fmt

# Lint
cargo clippy --all-targets

# Tests (tests/cli.rs runs end-to-end and skips itself if no JDK is on PATH)
cargo test
```

`RUST_LOG=info` is set in `.env` and loaded at startup via `dotenvy`. Log output is controlled by the standard `RUST_LOG` env var.

## Architecture

### Entry point and startup (`src/main.rs`)

Errors are `anyhow::Result` throughout; `main()` prints them and exits with the code `real_main` returns (the Java program's exit code on a run). `main()` also races `real_main` against SIGTERM so dropping it kills any child via `kill_on_drop`.

Startup:
1. **`setting_init()`** — reads or creates `setting.json` (`config::setting_path()` → `<config_dir>/jrun/setting.json`). `Setting` holds only the path to `config.json`.
2. **`config_init(path)`** — reads or creates `config.json`. `Config` stores the default `java`/`javac` paths (detected from `$PATH` on first run via `which`).

`build_and_run(inputs, job)` is the per-build pipeline (also driven by watch mode): collect sources → pick entry class → compile (or skip if up to date) → run.

### Config layer (`src/config.rs`)

`Setting` and `Config` structs plus `read_json`/`write_json` helpers (`write_json` creates parent dirs). No schema migration exists yet.

### Toolchain discovery (`src/versions.rs`)

- `find_jvm()` / `find_javac()` — collect candidates from `$PATH`, `$JAVA_HOME/bin`, and well-known JDK roots (`/Library/Java/JavaVirtualMachines`, `/usr/lib/jvm`, Homebrew `opt/openjdk*`, SDKMAN, `~/.jdks`, asdf, mise, Windows Program Files), dedupe by canonical path, then probe each in parallel (rayon) with `-version` (works on Java 8, unlike `--version`).
- `find_one_jvm` / `find_one_javac` — match by exact path, then version prefix (`"21"` → `"21.0.2"`), then bare major version (`"8"` → `"1.8.0_301"`).
- `list_available()` — prints discovered tools grouped by version.

### Sources and entry class (`src/sources.rs`)

`collect(inputs)` accepts `.java` files and directories (walked recursively with `walkdir`). `entry_class` returns `--main` if given; otherwise exactly one source must contain a main method (regex on comment-stripped source, also matching Java 25 instance `void main()`), else it errors.

### Compilation and execution (`src/java.rs`)

`compile(&CompileJob, entry, force)` runs `javac -d <out_dir>` via `tokio::process`. The out dir is `--output`, else a `tempfile` dir for a single-file run without `-c` (like `go run`: always recompiled, no stamp, deleted when `real_main` returns), else the cwd. For stamped jobs it skips work when a stamp file in `<cache_dir>/jrun/` matches the fingerprint (javac path, `-W`, `--cf` flags, source list), is newer than every source, and the entry `.class` exists. `run(jvm, class_dir, class, args)` inherits stdin/stdout, pipes stderr through `pretty::colorize_stacktrace_line` line by line, and returns `(exit_code, Duration)`. Ctrl-C during a run is left to the JVM (shutdown hooks run).

### Watch mode (`src/watch.rs`)

Uses `notify-debouncer-mini` (200 ms) on each input dir, or a file's parent dir, filtered to `.java` events. A change mid-build/mid-run drops the `build_and_run` future, killing the child; Ctrl-C exits watch.

### Diagnostics (`src/diagnostics.rs`)

`compile` passes `JAVAC_FLAGS` (`-XDdiags.layout=…`, plus the JDK 8 `-XDdiagsFormat` spelling) so javac emits a tab-separated `@@jrun` header per diagnostic with severity, lint category and a UTF-16 source offset. `render(output)` parses that (output without the marker is printed raw), widens each offset to the token there, and renders it with `ariadne` (byte-indexed). `explain` maps common javac messages (English only) to a short label, help hints (missing imports, typo suggestions via `strsim`, `=` vs `==`, parse methods, …) and secondary "declared here" labels found by regex. It is used for both failed builds and warnings on successful ones, and ends with a rustc-style summary line.

### Runtime output colorization (`src/pretty.rs`)

`colorize_stacktrace_line(line)` colorizes one line of JVM stderr: exception headers are bold red, stack frames are cyan/yellow, "... N more" lines are dimmed.

### Logging macros (`src/log.rs`)

Three macros — `error!`, `warning!`, `info!` — that format colored terminal output using `owo_colors`. `info!` takes a tag as the first argument (e.g. `info!("Compile", "...")`).

## Known limitations

- The entry class name is the source filename stem; files with a `package` declaration need `--main pkg.Class`.
- The up-to-date check doesn't notice deleted non-entry `.class` files; use `--force`.
- Stderr lines without a trailing newline (e.g. prompts via `System.err.print`) appear only once the line ends.
