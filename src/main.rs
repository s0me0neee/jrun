use anyhow::{Context, Result};
use clap::Parser;
use owo_colors::OwoColorize;
use std::path::{Path, PathBuf};
use std::process::exit;
use which::which_global;

use crate::{
    config::{Config, Setting},
    java::{CompileJob, Compiled, Javac, Jvm},
    versions::{
        Toolchain, find_javac, find_jvm, find_one_javac, find_one_jvm,
        get_tool_info, java_major_version, list_available,
    },
};
mod config;
mod diagnostics;
mod java;
mod log;
mod pretty;
mod sources;
mod versions;
mod watch;

#[derive(Parser, Debug)]
#[command(version, about, long_about = None)]
struct Args {
    /// Java source files or directories to compile; the class with main is run
    #[arg(
        value_name = "PATH",
        required_unless_present_any = ["list", "set_default"]
    )]
    inputs: Vec<PathBuf>,

    /// Output directory for .class files [default: a temp dir when running a
    /// single file, else the current dir]
    #[arg(short, long, value_name = "DIR")]
    output: Option<PathBuf>,

    /// JavaC version or path to use (e.g. "21", "21.0.2", "/usr/bin/javac")
    #[arg(long, value_name = "VERSION_OR_PATH")]
    javac: Option<String>,

    /// JVM version or path to use; defaults to --javac value if not set
    #[arg(long, value_name = "VERSION_OR_PATH")]
    jvm: Option<String>,

    /// List all detected Java/JavaC installations
    #[arg(short, long)]
    list: bool,

    /// Persist the selected toolchain as the new default
    #[arg(short = 'd', long)]
    set_default: bool,

    /// Enable all warnings and treat them as errors (-Xlint:all -Werror)
    #[arg(short = 'W', long = "wall")]
    wall: bool,

    /// Compile only; do not run the resulting class file
    #[arg(short = 'c', long = "compile-only")]
    compile_only: bool,

    /// Extra flags to pass directly to javac (e.g. --cf -source --cf 21)
    #[arg(
        long = "cf",
        value_name = "FLAG",
        num_args = 1,
        allow_hyphen_values = true
    )]
    compiler_flags: Vec<String>,

    /// Class to run when several sources define a main method
    #[arg(short, long, value_name = "CLASS")]
    main: Option<String>,

    /// Recompile even if the output is up to date
    #[arg(short, long)]
    force: bool,

    /// Rebuild and rerun whenever a source file changes
    #[arg(long)]
    watch: bool,

    /// Arguments passed to the Java program (after `--`)
    #[arg(last = true, value_name = "ARGS")]
    program_args: Vec<String>,
}

pub struct Job {
    toolchain: Toolchain,
    out_dir: PathBuf,
    temp_out: bool,
    wall: bool,
    compiler_flags: Vec<String>,
    main: Option<String>,
    force: bool,
    compile_only: bool,
    program_args: Vec<String>,
}

#[tokio::main]
async fn main() {
    setup_log();
    let args = Args::parse();
    // Dropping real_main on SIGTERM kills any child via kill_on_drop
    let code = tokio::select! {
        res = real_main(args) => res.unwrap_or_else(|e| {
            eprintln!("{}", error!("{:#}", e));
            1
        }),
        code = terminated() => code,
    };
    exit(code);
}

#[cfg(unix)]
async fn terminated() -> i32 {
    use tokio::signal::unix::{SignalKind, signal};
    match signal(SignalKind::terminate()) {
        Ok(mut sig) => {
            sig.recv().await;
            143
        }
        Err(_) => std::future::pending().await,
    }
}

#[cfg(not(unix))]
async fn terminated() -> i32 {
    std::future::pending().await
}

async fn real_main(args: Args) -> Result<i32> {
    let config_path = setting_init()?;
    let config = config_init(&config_path)?;

    if args.list {
        list_available();
        if args.inputs.is_empty() && !args.set_default {
            return Ok(0);
        }
    }

    let toolchain = build_toolchain(&args, &config)?;

    if args.set_default {
        save_default(&toolchain, &config_path)?;
    }
    if args.inputs.is_empty() {
        return Ok(0);
    }

    warn_version_mismatch(&toolchain);

    // Like `go run`: a single file run leaves nothing behind; the dir is
    // removed when `temp_dir` drops at the end of real_main
    let single_file_run = !args.compile_only
        && args.inputs.len() == 1
        && args.inputs[0].is_file();
    let mut temp_dir = None;
    let out_dir = match args.output {
        Some(dir) => std::path::absolute(dir)?,
        None if single_file_run => temp_dir
            .insert(
                tempfile::Builder::new()
                    .prefix("jrun-")
                    .tempdir()
                    .context("creating temp output dir")?,
            )
            .path()
            .to_path_buf(),
        None => std::env::current_dir().context("reading current dir")?,
    };
    let job = Job {
        toolchain,
        out_dir,
        temp_out: temp_dir.is_some(),
        wall: args.wall,
        compiler_flags: args.compiler_flags,
        main: args.main,
        force: args.force,
        compile_only: args.compile_only,
        program_args: args.program_args,
    };

    if args.watch {
        watch::watch(&args.inputs, &job).await
    } else {
        build_and_run(&args.inputs, &job).await
    }
}

pub async fn build_and_run(inputs: &[PathBuf], job: &Job) -> Result<i32> {
    let sources = sources::collect(inputs)?;
    let entry = if job.compile_only {
        None
    } else {
        Some(sources::entry_class(&sources, job.main.as_deref())?)
    };

    let compile_job = CompileJob {
        javac: &job.toolchain.javac,
        sources: &sources,
        out_dir: &job.out_dir,
        wall: job.wall,
        extra_flags: &job.compiler_flags,
        stamped: !job.temp_out,
    };
    let start = std::time::Instant::now();
    match java::compile(&compile_job, entry.as_deref(), job.force).await? {
        Compiled::Failed { log } => {
            diagnostics::render(&log);
            return Ok(1);
        }
        Compiled::UpToDate => {
            println!(
                "{}",
                info!("Compile", "up to date (use --force to rebuild)")
            );
        }
        Compiled::Fresh { log } => {
            if !log.is_empty() {
                diagnostics::render(&log);
            }
            println!(
                "{}",
                info!(
                    "Compile",
                    "success → {} ({})",
                    if job.temp_out {
                        "temp dir".into()
                    } else {
                        job.out_dir.display().to_string()
                    },
                    fmt_duration(start.elapsed())
                )
            );
        }
    }

    let Some(entry) = entry else {
        return Ok(0);
    };
    let (code, elapsed) =
        java::run(&job.toolchain.jvm, &job.out_dir, &entry, &job.program_args)
            .await?;
    if code == 0 {
        println!("{}", info!("Run", "finished in {}", fmt_duration(elapsed)));
    } else {
        eprintln!(
            "{}",
            error!(
                "process exited with code {} after {}",
                code,
                fmt_duration(elapsed)
            )
        );
    }
    Ok(code)
}

fn warn_version_mismatch(toolchain: &Toolchain) {
    if let (Some(javac_v), Some(jvm_v)) = (
        java_major_version(&toolchain.javac.version),
        java_major_version(&toolchain.jvm.version),
    ) && javac_v > jvm_v
    {
        eprintln!(
            "{}",
            warning!(
                "JavaC {} compiles to class file version {} which JVM {} cannot run \
                     — upgrade the JVM to {} or higher to avoid UnsupportedClassVersionError",
                toolchain.javac.version,
                javac_v,
                toolchain.jvm.version,
                javac_v
            )
        );
    }
}

fn save_default(toolchain: &Toolchain, config_path: &Path) -> Result<()> {
    let new_config = Config {
        jvm_path: PathBuf::from(toolchain.jvm.path.as_ref()),
        javac_path: PathBuf::from(toolchain.javac.path.as_ref()),
    };
    config::write_json(&new_config, config_path)
        .context("failed to save default")?;
    println!("{}", info!("Config", "saved default toolchain:"));
    println!(
        "  JVM:   {} — {}",
        toolchain.jvm.version, toolchain.jvm.path
    );
    println!(
        "  JavaC: {} — {}",
        toolchain.javac.version, toolchain.javac.path
    );
    Ok(())
}

fn fmt_duration(d: std::time::Duration) -> String {
    let ms = d.as_secs_f64() * 1000.0;
    if ms < 1000.0 {
        format!("{:.1}ms", ms)
    } else {
        format!("{:.3}s", d.as_secs_f64())
    }
}

/// Resolves the toolchain from CLI args, falling back to config where not specified.
///
/// - `--javac X --jvm Y`: use X for javac, Y for jvm
/// - `--javac X` only:    use X for both javac and jvm
/// - `--jvm Y` only:      use Y for jvm, config default for javac
/// - neither:             use config defaults for both
fn build_toolchain(args: &Args, config: &Config) -> Result<Toolchain> {
    if args.javac.is_none() && args.jvm.is_none() {
        return toolchain_from_config(config);
    }

    let (jvms, javacs) = rayon::join(find_jvm, find_javac);

    let javac = match &args.javac {
        Some(q) => find_one_javac(&javacs, q)?,
        None => javac_at(&config.javac_path)?,
    };

    // --javac without --jvm: use the same query for the jvm
    let jvm_query = args.jvm.as_deref().or(args.javac.as_deref());
    let jvm = match jvm_query {
        Some(q) => find_one_jvm(&jvms, q)?,
        None => jvm_at(&config.jvm_path)?,
    };

    Ok(Toolchain { jvm, javac })
}

fn jvm_at(path: &Path) -> Result<Jvm> {
    let (version, path) = get_tool_info(path)
        .with_context(|| format!("cannot read JVM at {}", path.display()))?;
    Ok(Jvm {
        version: version.into(),
        path: path.into(),
    })
}

fn javac_at(path: &Path) -> Result<Javac> {
    let (version, path) = get_tool_info(path)
        .with_context(|| format!("cannot read JavaC at {}", path.display()))?;
    Ok(Javac {
        version: version.into(),
        path: path.into(),
    })
}

fn toolchain_from_config(config: &Config) -> Result<Toolchain> {
    let (jvm, javac) = rayon::join(
        || jvm_at(&config.jvm_path),
        || javac_at(&config.javac_path),
    );
    Ok(Toolchain {
        jvm: jvm?,
        javac: javac?,
    })
}

fn setup_log() {
    // .env is optional; silently ignore if missing
    let _ = dotenvy::dotenv();
    env_logger::init();
}

fn setting_init() -> Result<PathBuf> {
    let setting_path = config::setting_path()?;
    if setting_path.exists() {
        let setting: Setting = config::read_json(&setting_path)
            .context("failed to read setting")?;
        return Ok(setting.config_path);
    }

    let config_path = config::default_config_path()?;
    config::write_json(
        &Setting {
            config_path: config_path.clone(),
        },
        &setting_path,
    )?;
    Ok(config_path)
}

fn config_init(config_path: &Path) -> Result<Config> {
    if config_path.exists() {
        return config::read_json(config_path);
    }

    let config = Config {
        javac_path: which_global("javac")
            .context("could not find 'javac' in PATH")?,
        jvm_path: which_global("java")
            .context("could not find 'java' in PATH")?,
    };
    config::write_json(&config, config_path)?;
    Ok(config)
}
