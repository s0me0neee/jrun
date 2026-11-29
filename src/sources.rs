use anyhow::{Context, Result, bail, ensure};
use regex::Regex;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use walkdir::WalkDir;

static COMMENT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)/\*.*?\*/|//[^\n]*").unwrap());
// Matches `static void main(` and Java 25 instance `void main(`
static MAIN_METHOD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\bvoid\s+main\s*\(").unwrap());

pub fn collect(inputs: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let mut sources = Vec::new();
    for input in inputs {
        let path = std::path::absolute(input)
            .with_context(|| format!("{}", input.display()))?;
        ensure!(path.exists(), "{}: path does not exist", input.display());
        if path.is_dir() {
            let before = sources.len();
            for entry in WalkDir::new(&path).sort_by_file_name() {
                let entry = entry?;
                if entry.file_type().is_file() && is_java(entry.path()) {
                    sources.push(entry.into_path());
                }
            }
            ensure!(
                sources.len() > before,
                "{}: no .java files found",
                input.display()
            );
        } else {
            ensure!(
                is_java(&path),
                "{}: expected a .java file",
                input.display()
            );
            sources.push(path);
        }
    }
    sources.dedup();
    Ok(sources)
}

pub fn is_java(path: &Path) -> bool {
    path.extension().is_some_and(|e| e == "java")
}

fn class_name(path: &Path) -> Option<String> {
    path.file_stem()?.to_str().map(str::to_string)
}

fn has_main(source: &str) -> bool {
    MAIN_METHOD.is_match(&COMMENT.replace_all(source, ""))
}

// `--main` wins; otherwise exactly one source may define main
pub fn entry_class(
    sources: &[PathBuf],
    main_override: Option<&str>,
) -> Result<String> {
    if let Some(m) = main_override {
        return Ok(m.to_string());
    }
    let mut mains = Vec::new();
    for path in sources {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("reading {}", path.display()))?;
        if has_main(&text) {
            mains.extend(class_name(path));
        }
    }
    pick(sources, mains)
}

fn pick(sources: &[PathBuf], mut mains: Vec<String>) -> Result<String> {
    match mains.len() {
        1 => Ok(mains.remove(0)),
        0 if sources.len() == 1 => bail!(
            "{} has no main method",
            sources[0].file_name().unwrap_or_default().to_string_lossy()
        ),
        0 => bail!(
            "none of the {} source files has a main method",
            sources.len()
        ),
        _ => bail!(
            "multiple main classes found ({}); choose one with --main <CLASS>",
            mains.join(", ")
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_static_main() {
        assert!(has_main(
            "class A { public static void main(String[] a) {} }"
        ));
        assert!(has_main(
            "class A {\n  static void main (String... a) {}\n}"
        ));
    }

    #[test]
    fn detects_instance_main() {
        assert!(has_main("void main() { IO.println(\"hi\"); }"));
    }

    #[test]
    fn ignores_commented_main() {
        assert!(!has_main(
            "class A {\n // public static void main(String[] a)\n}"
        ));
        assert!(!has_main("class A { /* void main() {} */ }"));
        assert!(!has_main("class A { void domain() {} }"));
    }

    fn paths(n: usize) -> Vec<PathBuf> {
        (0..n)
            .map(|i| PathBuf::from(format!("/x/F{i}.java")))
            .collect()
    }

    #[test]
    fn pick_rules() {
        assert_eq!(pick(&paths(1), vec!["F0".into()]).unwrap(), "F0");
        let err = pick(&paths(1), vec![]).unwrap_err().to_string();
        assert_eq!(err, "F0.java has no main method");
        let err = pick(&paths(3), vec![]).unwrap_err().to_string();
        assert!(err.contains("none of the 3"));
        let err = pick(&paths(2), vec!["A".into(), "B".into()])
            .unwrap_err()
            .to_string();
        assert!(err.contains("(A, B)") && err.contains("--main"));
    }

    #[test]
    fn override_skips_detection() {
        let got = entry_class(&paths(2), Some("Whatever")).unwrap();
        assert_eq!(got, "Whatever");
    }

    #[test]
    fn collects_directories_recursively() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        std::fs::write(dir.path().join("A.java"), "").unwrap();
        std::fs::write(dir.path().join("sub/B.java"), "").unwrap();
        std::fs::write(dir.path().join("notes.txt"), "").unwrap();
        let got = collect(&[dir.path().to_path_buf()]).unwrap();
        assert_eq!(got.len(), 2);
        assert!(got.iter().all(|p| is_java(p)));
    }

    #[test]
    fn rejects_non_java_and_empty_dirs() {
        let dir = tempfile::tempdir().unwrap();
        assert!(collect(&[dir.path().to_path_buf()]).is_err());
        let txt = dir.path().join("a.txt");
        std::fs::write(&txt, "").unwrap();
        assert!(collect(&[txt]).is_err());
    }
}
