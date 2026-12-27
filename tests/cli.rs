// End-to-end tests; they need a JDK on PATH and skip themselves otherwise.
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

fn has_jdk() -> bool {
    which::which("javac").is_ok() && which::which("java").is_ok()
}

fn jrun(dir: &Path, args: &[&str], stdin: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_jrun"))
        .args(args)
        .current_dir(dir)
        .env("NO_COLOR", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn runs_with_args_stdin_and_exit_code() {
    if !has_jdk() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("Echo.java"),
        r#"import java.util.Scanner;
public class Echo {
    public static void main(String[] args) {
        String line = new Scanner(System.in).nextLine();
        System.out.println("args=" + String.join(",", args) + " in=" + line);
        System.exit(3);
    }
}"#,
    )
    .unwrap();

    let out = jrun(dir.path(), &["Echo.java", "--", "a", "b c"], "hello\n");
    let stdout = text(&out.stdout);
    assert!(stdout.contains("args=a,b c in=hello"), "{stdout}");
    assert_eq!(out.status.code(), Some(3));
    // A single-file run builds in a temp dir and leaves nothing behind
    assert!(!dir.path().join("Echo.class").exists());
}

#[test]
fn explicit_output_dir_keeps_classes_and_skips_rebuilds() {
    if !has_jdk() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("Hi.java"),
        "class Hi { public static void main(String[] a) { System.out.println(\"hi\"); } }",
    )
    .unwrap();

    let out = jrun(dir.path(), &["Hi.java", "-o", "out"], "");
    assert!(text(&out.stdout).contains("hi"), "{}", text(&out.stderr));
    assert!(dir.path().join("out/Hi.class").is_file());

    let again = jrun(dir.path(), &["Hi.java", "-o", "out"], "");
    assert!(text(&again.stdout).contains("up to date"));
}

#[test]
fn single_file_without_main_errors() {
    if !has_jdk() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("Lib.java"), "class Lib {}").unwrap();
    let out = jrun(dir.path(), &["Lib.java"], "");
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("Lib.java has no main method"));
}

#[test]
fn directory_with_two_mains_needs_main_flag() {
    if !has_jdk() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("src");
    std::fs::create_dir(&src).unwrap();
    let main_class = |name: &str| {
        format!(
            "class {name} {{ public static void main(String[] a) {{ \
             System.out.println(Util.greet(\"{name}\")); }} }}"
        )
    };
    std::fs::write(src.join("A.java"), main_class("A")).unwrap();
    std::fs::write(src.join("B.java"), main_class("B")).unwrap();
    std::fs::write(
        src.join("Util.java"),
        "class Util { static String greet(String n) { return \"hi \" + n; } }",
    )
    .unwrap();

    let out = jrun(dir.path(), &["src"], "");
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("--main"));

    let out = jrun(dir.path(), &["src", "--main", "B"], "");
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(text(&out.stdout).contains("hi B"));
}

#[test]
fn compile_errors_and_bad_flags_are_reported() {
    if !has_jdk() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("Bad.java"),
        "class Bad { public static void main(String[] a) { int x = \"s\"; } }",
    )
    .unwrap();
    let out = jrun(dir.path(), &["Bad.java"], "");
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("incompatible types"));

    std::fs::write(
        dir.path().join("Ok.java"),
        "class Ok { public static void main(String[] a) {} }",
    )
    .unwrap();
    let out = jrun(dir.path(), &["Ok.java", "--cf", "-Xbogus"], "");
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("-Xbogus"));
}
