use ariadne::{Color, Label, Report, ReportKind, Source};
use owo_colors::OwoColorize;

enum Severity {
    Error,
    Warning,
    Note,
}

struct Diagnostic {
    file: String,
    line: usize,     // 1-indexed
    col: usize,      // byte offset within the line (from ^ pointer)
    span_len: usize, // number of consecutive ^ chars
    severity: Severity,
    message: String,
    details: Vec<String>,
}

/// Parses javac output and renders each diagnostic via ariadne to stderr,
/// followed by a rustc-style summary line.
pub fn render_javac_errors(output: &str) {
    let diagnostics = parse(output);
    // e.g. "error: invalid flag: -Xbogus" has no file location to render
    if !diagnostics
        .iter()
        .any(|d| matches!(d.severity, Severity::Error))
    {
        eprint!("{}", output);
    }

    let errors: usize = diagnostics
        .iter()
        .filter(|d| matches!(d.severity, Severity::Error))
        .count();
    let warnings: usize = diagnostics
        .iter()
        .filter(|d| matches!(d.severity, Severity::Warning))
        .count();

    for diag in &diagnostics {
        print_diagnostic(diag);
    }

    print_summary(errors, warnings);
}

fn print_summary(errors: usize, warnings: usize) {
    if errors == 0 && warnings == 0 {
        return;
    }

    // Build the "aborting due to N previous error(s)[; N warning(s)]" line
    let mut parts = Vec::new();
    if errors > 0 {
        parts.push(format!(
            "{} previous {}",
            errors,
            if errors == 1 { "error" } else { "errors" }
        ));
    }
    if warnings > 0 {
        parts.push(format!(
            "{} previous {}",
            warnings,
            if warnings == 1 { "warning" } else { "warnings" }
        ));
    }

    let msg = format!("aborting due to {}", parts.join("; "));
    eprintln!("{}", format!("error: {}", msg).red().bold());
}

// ── Parser ────────────────────────────────────────────────────────────────────

fn parse(output: &str) -> Vec<Diagnostic> {
    let lines: Vec<&str> = output.lines().collect();
    let mut result = Vec::new();
    let mut i = 0;

    while i < lines.len() {
        match parse_header(lines[i]) {
            Some(mut diag) => {
                i += 1;
                // Source code snippet (not a header, not the ^ pointer line)
                if i < lines.len()
                    && !is_header(lines[i])
                    && !lines[i].trim_start().starts_with('^')
                {
                    i += 1;
                }
                // Pointer line: "        ^^^^^^^^^"
                if i < lines.len() && lines[i].trim_start().starts_with('^') {
                    let ptr = lines[i];
                    diag.col = ptr.find('^').unwrap_or(0);
                    diag.span_len = ptr[diag.col..]
                        .chars()
                        .take_while(|&c| c == '^')
                        .count()
                        .max(1);
                    i += 1;
                }
                // Detail lines: "symbol: ...", "location: ..."
                while i < lines.len() {
                    let t = lines[i].trim();
                    if t.starts_with("symbol:") || t.starts_with("location:") {
                        diag.details.push(t.to_string());
                        i += 1;
                    } else {
                        break;
                    }
                }
                result.push(diag);
            }
            None => {
                i += 1;
            }
        }
    }
    result
}

/// Parses a javac diagnostic header: `<file>:<line>: <severity>: <message>`
fn parse_header(line: &str) -> Option<Diagnostic> {
    let (severity, tag) = if line.contains(": error:") {
        (Severity::Error, ": error:")
    } else if line.contains(": warning:") {
        (Severity::Warning, ": warning:")
    } else if line.contains(": note:") {
        (Severity::Note, ": note:")
    } else {
        return None;
    };

    let tag_idx = line.find(tag)?;
    let prefix = &line[..tag_idx]; // "path/to/File.java:10"
    let message = line[tag_idx + tag.len()..].trim().to_string();

    // Split at the last ':' to separate the file path from the line number
    let colon = prefix.rfind(':')?;
    let file = prefix[..colon].to_string();
    let line_num: usize = prefix[colon + 1..].parse().ok()?;

    // Sanity check: javac errors reference .java files at valid line numbers
    if !file.ends_with(".java") || line_num == 0 {
        return None;
    }

    Some(Diagnostic {
        file,
        line: line_num,
        col: 0,
        span_len: 1,
        severity,
        message,
        details: Vec::new(),
    })
}

fn is_header(line: &str) -> bool {
    parse_header(line).is_some()
}

// ── Renderer ──────────────────────────────────────────────────────────────────

fn print_diagnostic(diag: &Diagnostic) {
    let source = match std::fs::read_to_string(&diag.file) {
        Ok(s) => s,
        Err(_) => {
            eprintln!("{}:{}: {}", diag.file, diag.line, diag.message);
            return;
        }
    };

    let start = byte_offset(&source, diag.line, diag.col);
    let end = (start + diag.span_len).min(source.len());

    // Show path relative to cwd so diagnostics read as "Foo.java:4" not "/abs/path/Foo.java:4"
    let rel = std::env::current_dir()
        .ok()
        .and_then(|cwd| {
            std::path::Path::new(&diag.file)
                .strip_prefix(&cwd)
                .ok()
                .map(|p| p.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| diag.file.clone());
    let file_id = rel.as_str();

    let (kind, color) = match diag.severity {
        Severity::Error => (ReportKind::Error, Color::Red),
        Severity::Warning => (ReportKind::Warning, Color::Yellow),
        Severity::Note => (ReportKind::Advice, Color::Cyan),
    };

    let mut builder = Report::build(kind, (file_id, start..end))
        .with_message(&diag.message)
        .with_label(
            Label::new((file_id, start..end))
                .with_message(&diag.message)
                .with_color(color),
        );

    for detail in &diag.details {
        builder = builder.with_note(detail);
    }

    builder
        .finish()
        .eprint((file_id, Source::from(source.as_str())))
        .ok();
}

/// Converts a 1-indexed line number and 0-indexed byte column into a byte
/// offset from the start of the source string.
fn byte_offset(source: &str, line: usize, col: usize) -> usize {
    source
        .lines()
        .take(line - 1)
        .map(|l| l.len() + 1)
        .sum::<usize>()
        + col
}

#[cfg(test)]
mod tests {
    use super::*;

    const JAVAC_OUT: &str = r#"Bad.java:2: error: incompatible types: String cannot be converted to int
  void f() { int x = "s"; undefinedVar++; }
                     ^
Bad.java:2: error: cannot find symbol
  void f() { int x = "s"; undefinedVar++; }
                          ^^^
  symbol:   variable undefinedVar
  location: class Bad
Note: Bad.java uses unchecked or unsafe operations.
Other.java:7: warning: [rawtypes] found raw type: List
2 errors
1 warning"#;

    #[test]
    fn parses_javac_diagnostics() {
        let d = parse(JAVAC_OUT);
        assert_eq!(d.len(), 3);

        assert!(matches!(d[0].severity, Severity::Error));
        assert_eq!((d[0].file.as_str(), d[0].line), ("Bad.java", 2));
        assert_eq!((d[0].col, d[0].span_len), (21, 1));
        assert!(d[0].message.starts_with("incompatible types"));

        assert_eq!((d[1].col, d[1].span_len), (26, 3));
        assert_eq!(d[1].details.len(), 2);
        assert!(d[1].details[0].starts_with("symbol:"));

        assert!(matches!(d[2].severity, Severity::Warning));
        assert_eq!((d[2].file.as_str(), d[2].line), ("Other.java", 7));
    }

    #[test]
    fn ignores_non_java_headers() {
        assert!(parse_header("foo.txt:3: error: nope").is_none());
        assert!(parse_header("Bad.java:0: error: nope").is_none());
        assert!(parse_header("error: invalid flag: -Xbogus").is_none());
    }

    #[test]
    fn byte_offsets() {
        assert_eq!(byte_offset("ab\ncde\nf", 2, 1), 4);
        assert_eq!(byte_offset("ab\ncde\nf", 3, 0), 7);
    }
}
