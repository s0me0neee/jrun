use std::sync::Arc;

#[derive(Debug, PartialEq, Clone)]
pub struct Jvm {
    pub(crate) version: Arc<str>,
    pub(crate) path: Arc<str>,
}

#[derive(Debug, PartialEq, Clone)]
pub struct Javac {
    pub(crate) version: Arc<str>,
    pub(crate) path: Arc<str>,
}

use crate::{diagnostics, info, pretty};
use anyhow::{Context, Result};
use owo_colors::OwoColorize;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, SystemTime};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;

pub struct CompileJob<'a> {
    pub javac: &'a Javac,
    pub sources: &'a [PathBuf],
    pub out_dir: &'a Path,
    pub wall: bool,
    pub extra_flags: &'a [String],
    // Off for throwaway out dirs, whose stamps would never match again
    pub stamped: bool,
}

pub enum Compiled {
    Fresh { log: String },
    UpToDate,
    Failed { log: String },
}

pub async fn compile(
    job: &CompileJob<'_>,
    entry: Option<&str>,
    force: bool,
) -> Result<Compiled> {
    if job.stamped && !force && is_up_to_date(job, entry) {
        return Ok(Compiled::UpToDate);
    }
    println!("{}", info!("Compile", "using javac {}", &job.javac.version));

    std::fs::create_dir_all(job.out_dir).with_context(|| {
        format!("creating output dir {}", job.out_dir.display())
    })?;

    let mut cmd = Command::new(job.javac.path.as_ref());
    cmd.arg("-d").arg(job.out_dir);
    if job.wall {
        cmd.args(["-Xlint:all", "-Werror"]);
    }
    let output = cmd
        .args(diagnostics::JAVAC_FLAGS)
        .args(job.extra_flags)
        .args(job.sources)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .with_context(|| format!("running {}", job.javac.path))?;

    let mut log = String::from_utf8_lossy(&output.stdout).into_owned();
    log.push_str(&String::from_utf8_lossy(&output.stderr));
    if output.status.success() {
        if job.stamped {
            write_stamp(job);
        }
        Ok(Compiled::Fresh { log })
    } else {
        if job.stamped {
            clear_stamp(job.out_dir);
        }
        Ok(Compiled::Failed { log })
    }
}

// Inputs that change the produced bytecode; a mismatch forces a rebuild
fn fingerprint(job: &CompileJob) -> String {
    let mut s = format!(
        "javac={}\nwall={}\nflags={:?}\n",
        job.javac.path, job.wall, job.extra_flags
    );
    for src in job.sources {
        s.push_str(&src.to_string_lossy());
        s.push('\n');
    }
    s
}

fn stamp_path(out_dir: &Path) -> Option<PathBuf> {
    let canonical = out_dir.canonicalize().ok()?;
    let mut h = DefaultHasher::new();
    canonical.hash(&mut h);
    Some(
        dirs::cache_dir()?
            .join("jrun")
            .join(format!("{:016x}.stamp", h.finish())),
    )
}

fn mtime(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

fn is_up_to_date(job: &CompileJob, entry: Option<&str>) -> bool {
    let Some(stamp) = stamp_path(job.out_dir) else {
        return false;
    };
    let Ok(recorded) = std::fs::read_to_string(&stamp) else {
        return false;
    };
    let Some(stamp_time) = mtime(&stamp) else {
        return false;
    };
    let sources_older = job
        .sources
        .iter()
        .all(|s| mtime(s).is_some_and(|t| t <= stamp_time));
    let entry_exists = entry.is_none_or(|class| {
        job.out_dir
            .join(format!("{}.class", class.replace('.', "/")))
            .is_file()
    });
    recorded == fingerprint(job) && sources_older && entry_exists
}

fn write_stamp(job: &CompileJob) {
    // Best-effort: a missing stamp only costs a recompile next time
    if let Some(stamp) = stamp_path(job.out_dir) {
        if let Some(parent) = stamp.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(stamp, fingerprint(job));
    }
}

fn clear_stamp(out_dir: &Path) {
    if let Some(stamp) = stamp_path(out_dir) {
        let _ = std::fs::remove_file(stamp);
    }
}

pub async fn run(
    jvm: &Jvm,
    class_dir: &Path,
    class_name: &str,
    program_args: &[String],
) -> Result<(i32, Duration)> {
    println!("{}", info!("Run", "using jvm {}", &jvm.version));

    let start = tokio::time::Instant::now();
    let mut child = Command::new(jvm.path.as_ref())
        .arg("-cp")
        .arg(class_dir)
        .arg(class_name)
        .args(program_args)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .with_context(|| format!("starting {}", jvm.path))?;

    // stderr is piped only so stack traces can be colorized line by line
    let stderr = child.stderr.take();
    let pump = async {
        if let Some(stderr) = stderr {
            let mut reader = BufReader::new(stderr);
            let mut buf = Vec::new();
            while reader.read_until(b'\n', &mut buf).await? > 0 {
                let line = String::from_utf8_lossy(&buf);
                let line = line.trim_end_matches(['\n', '\r']);
                eprintln!("{}", pretty::colorize_stacktrace_line(line));
                buf.clear();
            }
        }
        anyhow::Ok(())
    };
    let wait = async {
        // Ctrl-C reaches the JVM too; let it exit (and run shutdown hooks)
        loop {
            tokio::select! {
                status = child.wait() => return status,
                _ = tokio::signal::ctrl_c() => {}
            }
        }
    };
    let (pumped, status) = tokio::join!(pump, wait);
    pumped?;
    Ok((exit_code(status?), start.elapsed()))
}

#[cfg(unix)]
fn exit_code(status: std::process::ExitStatus) -> i32 {
    use std::os::unix::process::ExitStatusExt;
    // Shell convention for signal deaths: 128 + signal number
    status
        .code()
        .or_else(|| status.signal().map(|s| 128 + s))
        .unwrap_or(1)
}

#[cfg(not(unix))]
fn exit_code(status: std::process::ExitStatus) -> i32 {
    status.code().unwrap_or(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn javac() -> Javac {
        Javac {
            version: "21".into(),
            path: "/fake/javac".into(),
        }
    }

    #[test]
    fn stamp_tracks_sources_and_flags() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("A.java");
        std::fs::write(&src, "class A {}").unwrap();
        std::fs::write(dir.path().join("A.class"), "").unwrap();
        let sources = vec![src.clone()];
        let javac = javac();
        let mut job = CompileJob {
            javac: &javac,
            sources: &sources,
            out_dir: dir.path(),
            wall: false,
            extra_flags: &[],
            stamped: true,
        };

        assert!(!is_up_to_date(&job, Some("A")));
        write_stamp(&job);
        assert!(is_up_to_date(&job, Some("A")));
        assert!(!is_up_to_date(&job, Some("Missing")));

        job.wall = true;
        assert!(!is_up_to_date(&job, Some("A")));
        job.wall = false;

        // Bump the source mtime past the stamp
        let later = SystemTime::now() + Duration::from_secs(5);
        std::fs::File::options()
            .write(true)
            .open(&src)
            .unwrap()
            .set_modified(later)
            .unwrap();
        assert!(!is_up_to_date(&job, Some("A")));

        clear_stamp(dir.path());
    }
}
