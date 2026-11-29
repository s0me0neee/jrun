use anyhow::{Result, anyhow};
use duct::cmd;
use owo_colors::OwoColorize;
use rayon::prelude::*;
use std::collections::{BTreeMap, HashSet};
use std::env::consts::EXE_SUFFIX;
use std::path::{Path, PathBuf};

use crate::java::{Javac, Jvm};

#[derive(Debug)]
pub struct Toolchain {
    pub jvm: Jvm,
    pub javac: Javac,
}

pub fn get_tool_info(path: &Path) -> Option<(String, String)> {
    // `-version` works on every JDK; `--version` only exists from JDK 9 on
    let out = cmd!(path, "-version")
        .stderr_to_stdout()
        .stdout_capture()
        .stdin_null()
        .unchecked()
        .run()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let version = parse_version_output(&String::from_utf8_lossy(&out.stdout))?;
    Some((version, path.to_str()?.to_string()))
}

// Skips noise lines like `Picked up _JAVA_OPTIONS: ...`
fn parse_version_output(output: &str) -> Option<String> {
    output.lines().find_map(|line| {
        let tokens: Vec<&str> = line.split_whitespace().collect();
        let candidate = match tokens.as_slice() {
            [_, "version", v, ..] => v.trim_matches('"'),
            [first, v, ..]
                if matches!(*first, "java" | "javac" | "openjdk") =>
            {
                v
            }
            _ => return None,
        };
        candidate
            .starts_with(|c: char| c.is_ascii_digit())
            .then(|| candidate.to_string())
    })
}

// Prefix filter: Homebrew's opt/ also holds unrelated packages
fn jdk_roots() -> Vec<(PathBuf, Option<&'static str>)> {
    let mut roots: Vec<(PathBuf, Option<&'static str>)> = vec![
        ("/Library/Java/JavaVirtualMachines".into(), None),
        ("/usr/lib/jvm".into(), None),
        ("/usr/java".into(), None),
        ("/opt/homebrew/opt".into(), Some("openjdk")),
        ("/usr/local/opt".into(), Some("openjdk")),
        (r"C:\Program Files\Java".into(), None),
        (r"C:\Program Files\Eclipse Adoptium".into(), None),
        (r"C:\Program Files\Microsoft".into(), Some("jdk")),
    ];
    if let Some(home) = dirs::home_dir() {
        for rel in [
            "Library/Java/JavaVirtualMachines",
            ".sdkman/candidates/java",
            ".jdks",
            ".asdf/installs/java",
            ".local/share/mise/installs/java",
        ] {
            roots.push((home.join(rel), None));
        }
    }
    roots
}

fn candidate_bin_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(home) = std::env::var_os("JAVA_HOME") {
        dirs.push(PathBuf::from(home).join("bin"));
    }
    for (root, prefix) in jdk_roots() {
        let Ok(entries) = std::fs::read_dir(&root) else {
            continue;
        };
        let mut jdks: Vec<PathBuf> = entries
            .flatten()
            .filter(|e| {
                prefix.is_none_or(|p| {
                    e.file_name().to_string_lossy().starts_with(p)
                })
            })
            .map(|e| e.path())
            .collect();
        jdks.sort();
        for jdk in jdks {
            dirs.push(jdk.join("bin"));
            dirs.push(jdk.join("Contents/Home/bin"));
        }
    }
    dirs
}

fn find_tool(tool: &str) -> Vec<(String, String)> {
    let exe = format!("{tool}{EXE_SUFFIX}");
    let mut paths: Vec<PathBuf> = which::which_all_global(tool)
        .map(|it| it.collect())
        .unwrap_or_default();
    paths.extend(
        candidate_bin_dirs()
            .into_iter()
            .map(|d| d.join(&exe))
            .filter(|p| p.is_file()),
    );

    // Symlinks (Homebrew, /Library/Java links) often point at the same JDK
    let mut seen = HashSet::new();
    paths.retain(|p| {
        seen.insert(p.canonicalize().unwrap_or_else(|_| p.clone()))
    });

    // Each probe spawns a JVM (~50-100ms), so probe in parallel
    paths.par_iter().filter_map(|p| get_tool_info(p)).collect()
}

pub fn find_jvm() -> Vec<Jvm> {
    find_tool("java")
        .into_iter()
        .map(|(version, path)| Jvm {
            version: version.into(),
            path: path.into(),
        })
        .collect()
}

pub fn find_javac() -> Vec<Javac> {
    find_tool("javac")
        .into_iter()
        .map(|(version, path)| Javac {
            version: version.into(),
            path: path.into(),
        })
        .collect()
}

pub fn find_one_jvm(jvms: &[Jvm], query: &str) -> Result<Jvm> {
    resolve(jvms, query, |j| &j.version, |j| &j.path)
        .cloned()
        .ok_or_else(|| anyhow!("No JVM matching '{}' (see --list)", query))
}

pub fn find_one_javac(javacs: &[Javac], query: &str) -> Result<Javac> {
    resolve(javacs, query, |j| &j.version, |j| &j.path)
        .cloned()
        .ok_or_else(|| anyhow!("No JavaC matching '{}' (see --list)", query))
}

pub fn list_available() {
    let (jvms, javacs) = rayon::join(find_jvm, find_javac);

    println!("{}", crate::info!("Version", "JVM versions:"));
    print_grouped(
        &jvms
            .iter()
            .map(|j| (j.version.as_ref(), j.path.as_ref()))
            .collect::<Vec<_>>(),
    );
    println!("\n{}", crate::info!("Version", "JavaC versions:"));
    print_grouped(
        &javacs
            .iter()
            .map(|j| (j.version.as_ref(), j.path.as_ref()))
            .collect::<Vec<_>>(),
    );
}

fn print_grouped(entries: &[(&str, &str)]) {
    let mut grouped: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (version, path) in entries {
        grouped.entry(version).or_default().push(path);
    }
    for (version, paths) in &grouped {
        if paths.len() == 1 {
            println!("  {} — {}", version, paths[0]);
        } else {
            println!("  {}:", version);
            for path in paths {
                println!("    - {}", path);
            }
        }
    }
}

// "21.0.2" → 21, legacy "1.8.0_301" → 8
pub fn java_major_version(version: &str) -> Option<u32> {
    let first: u32 = version.split('.').next()?.parse().ok()?;
    if first == 1 {
        version.split('.').nth(1)?.parse().ok()
    } else {
        Some(first)
    }
}

fn resolve<'a, T>(
    entries: &'a [T],
    query: &str,
    get_v: impl Fn(&'a T) -> &str,
    get_p: impl Fn(&'a T) -> &str,
) -> Option<&'a T> {
    // Exact path match first, then version prefix match ("21" matches "21.0.2")
    entries.iter().find(|e| get_p(e) == query).or_else(|| {
        entries.iter().find(|e| {
            let v = get_v(e);
            v == query
                || (v.starts_with(query)
                    && v.as_bytes().get(query.len()) == Some(&b'.'))
                // "8" should match legacy "1.8.0_301"
                || query
                    .parse::<u32>()
                    .is_ok_and(|q| Some(q) == java_major_version(v))
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_modern_java_version() {
        let out = "openjdk version \"21.0.2\" 2024-01-16\nOpenJDK Runtime";
        assert_eq!(parse_version_output(out).as_deref(), Some("21.0.2"));
    }

    #[test]
    fn parses_java8_version() {
        let out = "java version \"1.8.0_301\"\nJava(TM) SE Runtime";
        assert_eq!(parse_version_output(out).as_deref(), Some("1.8.0_301"));
    }

    #[test]
    fn parses_javac_version() {
        assert_eq!(
            parse_version_output("javac 1.8.0_301").as_deref(),
            Some("1.8.0_301")
        );
        assert_eq!(parse_version_output("javac 25").as_deref(), Some("25"));
    }

    #[test]
    fn skips_picked_up_noise() {
        let out = "Picked up _JAVA_OPTIONS: -Xmx1g\njavac 17.0.9";
        assert_eq!(parse_version_output(out).as_deref(), Some("17.0.9"));
    }

    #[test]
    fn rejects_garbage() {
        assert_eq!(
            parse_version_output("Unable to locate a Java Runtime."),
            None
        );
        assert_eq!(parse_version_output(""), None);
    }

    #[test]
    fn major_versions() {
        assert_eq!(java_major_version("21.0.2"), Some(21));
        assert_eq!(java_major_version("1.8.0_301"), Some(8));
        assert_eq!(java_major_version("25"), Some(25));
        assert_eq!(java_major_version("abc"), None);
    }

    fn jvm(v: &str, p: &str) -> Jvm {
        Jvm {
            version: v.into(),
            path: p.into(),
        }
    }

    #[test]
    fn resolve_by_path_and_prefix() {
        let jvms = [
            jvm("17.0.9", "/a/java"),
            jvm("21.0.2", "/b/java"),
            jvm("210.0.0", "/c/java"),
            jvm("1.8.0_301", "/d/java"),
        ];
        let find = |q| find_one_jvm(&jvms, q).ok().map(|j| j.path.to_string());
        assert_eq!(find("/b/java").as_deref(), Some("/b/java"));
        assert_eq!(find("21").as_deref(), Some("/b/java"));
        assert_eq!(find("21.0").as_deref(), Some("/b/java"));
        assert_eq!(find("210").as_deref(), Some("/c/java"));
        assert_eq!(find("2"), None);
        assert_eq!(find("8").as_deref(), Some("/d/java"));
        assert_eq!(find("1.8").as_deref(), Some("/d/java"));
        assert_eq!(find("11"), None);
    }
}
