use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::LazyLock;

use ariadne::{Color, Config, IndexType, Label, Report, ReportKind, Source};
use owo_colors::OwoColorize;
use regex::Regex;

const MARKER: &str = "@@jrun";

// Machine-readable layout: severity, lint, UTF-16 offset, line, file, message.
// `diags.layout` is the JDK 9+ key, `diagsFormat` the JDK 8 one; javac
// ignores unknown -XD keys, and output without MARKER is printed raw.
pub const JAVAC_FLAGS: [&str; 2] = [
    "-XDdiags.layout=@@jrun\t%p\t%L\t%o\t%l\t%f\t%m",
    "-XDdiagsFormat=@@jrun\t%p\t%L\t%o\t%l\t%f\t%m",
];

macro_rules! re {
    ($s:literal) => {{
        static R: LazyLock<Regex> = LazyLock::new(|| Regex::new($s).unwrap());
        &*R
    }};
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Severity {
    Error,
    Warning,
    Note,
}

impl Severity {
    fn from_prefix(p: &str) -> Self {
        match p.trim().trim_end_matches(':').to_ascii_lowercase().as_str() {
            "warning" => Severity::Warning,
            "note" => Severity::Note,
            _ => Severity::Error,
        }
    }
}

struct Diagnostic {
    severity: Severity,
    lint: Option<String>,
    offset: usize, // UTF-16 code units, as javac counts them
    line: usize,
    file: String,
    message: String,
    details: Vec<String>,
}

#[derive(Default)]
struct Parsed {
    diags: Vec<Diagnostic>,
    loose: Vec<String>, // javac lines without a source position
}

#[derive(Default)]
struct Explained {
    title: String,
    label: Option<String>,
    related: Vec<(Range<usize>, String)>,
    notes: Vec<String>,
    helps: Vec<String>,
}

/// Renders javac output (compiled with JAVAC_FLAGS) to stderr.
pub fn render(output: &str) {
    let parsed = parse(output);
    if parsed.diags.is_empty() {
        eprint!("{output}");
        return;
    }

    let mut sources: HashMap<&str, Option<String>> = HashMap::new();
    for d in &parsed.diags {
        let src = sources.entry(&d.file).or_insert_with(|| {
            std::fs::read(&d.file)
                .ok()
                .map(|b| String::from_utf8_lossy(&b).into_owned())
        });
        match src {
            Some(src) => print_report(d, src),
            None => print_plain(d),
        }
    }
    for line in &parsed.loose {
        print_loose(line);
    }

    let count = |s| parsed.diags.iter().filter(|d| d.severity == s).count();
    // e.g. "error: warnings found and -Werror specified"
    let loose_errors = parsed
        .loose
        .iter()
        .filter(|l| l.starts_with("error:"))
        .count();
    print_summary(
        count(Severity::Error) + loose_errors,
        count(Severity::Warning),
    );
}

fn print_summary(errors: usize, warnings: usize) {
    let plural =
        |n: usize, w: &str| format!("{n} {w}{}", if n == 1 { "" } else { "s" });
    if errors > 0 {
        let mut msg =
            format!("aborting due to {}", plural(errors, "previous error"));
        if warnings > 0 {
            msg += &format!("; {} emitted", plural(warnings, "warning"));
        }
        eprintln!("{}", format!("error: {msg}").red().bold());
    } else if warnings > 0 {
        let msg = format!("{} emitted", plural(warnings, "warning"));
        eprintln!("{}", format!("warning: {msg}").yellow().bold());
    }
}

fn print_loose(line: &str) {
    let jrun_hint = |rest: &str| {
        // Point javac's "recompile with -Xfoo" advice at jrun's passthrough
        match re!(r"(?i)recompile with (-X\S+)").captures(rest) {
            Some(c) => format!("{rest} (jrun: --cf={})", &c[1]),
            None => rest.to_string(),
        }
    };
    if let Some(rest) = line.strip_prefix("error:") {
        eprintln!("{}{rest}", "error:".red().bold());
    } else if let Some(rest) = line.strip_prefix("warning:") {
        eprintln!("{}{rest}", "warning:".yellow().bold());
    } else if let Some(rest) =
        line.strip_prefix("Note:").or(line.strip_prefix("note:"))
    {
        eprintln!("{}{}", "note:".cyan().bold(), jrun_hint(rest));
    } else {
        eprintln!("{line}");
    }
}

fn print_plain(d: &Diagnostic) {
    eprintln!("{}:{}: {:?}: {}", d.file, d.line, d.severity, d.message);
    for detail in &d.details {
        eprintln!("  {detail}");
    }
}

// ── Parser ────────────────────────────────────────────────────────────────────

fn parse(output: &str) -> Parsed {
    let lines: Vec<&str> = output.lines().collect();
    let mut out = Parsed::default();
    let mut i = 0;

    while i < lines.len() {
        let Some(mut d) = parse_header(lines[i]) else {
            let l = lines[i];
            if !l.trim().is_empty()
                && !re!(r"^\d+ (errors?|warnings?)$").is_match(l)
            {
                out.loose.push(l.to_string());
            }
            i += 1;
            continue;
        };
        i += 1;
        // javac echoes the source line plus a caret line; offsets supersede them
        if lines.get(i + 1).is_some_and(|l| is_caret(l)) {
            i += 2;
        }
        while let Some(l) = lines
            .get(i)
            .filter(|l| l.starts_with(' ') || l.starts_with('\t'))
        {
            d.details
                .push(l.strip_prefix("  ").unwrap_or(l).trim_end().into());
            i += 1;
        }
        out.diags.push(d);
    }
    out
}

fn parse_header(line: &str) -> Option<Diagnostic> {
    let mut f = line
        .strip_prefix(MARKER)?
        .strip_prefix('\t')?
        .splitn(6, '\t');
    let severity = Severity::from_prefix(f.next()?);
    let lint = f.next()?.trim().trim_matches(['[', ']']).to_string();
    let offset = f.next()?.parse().ok()?;
    let line = f.next()?.parse().ok()?;
    Some(Diagnostic {
        severity,
        lint: (!lint.is_empty()).then_some(lint),
        offset,
        line,
        file: f.next()?.to_string(),
        message: f.next()?.trim().to_string(),
        details: Vec::new(),
    })
}

fn is_caret(line: &str) -> bool {
    let t = line.trim();
    !t.is_empty() && t.chars().all(|c| c == '^')
}

// ── Renderer ──────────────────────────────────────────────────────────────────

fn print_report(d: &Diagnostic, src: &str) {
    let span = token_span(src, utf16_to_byte(src, d.offset));
    let ex = explain(d, src, &span);

    // Show "Foo.java" rather than "/abs/path/Foo.java"
    let file = std::env::current_dir()
        .ok()
        .and_then(|cwd| {
            std::path::Path::new(&d.file)
                .strip_prefix(cwd)
                .ok()
                .map(|p| p.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| d.file.clone());
    let id = file.as_str();

    let (kind, color) = match d.severity {
        Severity::Error => (ReportKind::Error, Color::Red),
        Severity::Warning => (ReportKind::Warning, Color::Yellow),
        Severity::Note => (ReportKind::Advice, Color::Cyan),
    };

    // Ordered by position so ariadne keeps them in one snippet; ariadne only
    // underlines labels that carry a message
    let order = |r: &Range<usize>| r.start.min(i32::MAX as usize) as i32;
    let primary = Label::new((id, span.clone()))
        .with_color(color)
        .with_order(order(&span))
        .with_message(ex.label.unwrap_or_else(|| d.message.clone()));
    let mut builder = Report::build(kind, (id, span))
        .with_config(Config::default().with_index_type(IndexType::Byte))
        .with_message(ex.title)
        .with_label(primary);
    if let Some(lint) = &d.lint {
        builder = builder.with_code(lint);
    }
    for (range, msg) in ex.related {
        builder = builder.with_label(
            Label::new((id, range.clone()))
                .with_message(msg)
                .with_color(Color::Blue)
                .with_order(order(&range)),
        );
    }
    for note in ex.notes {
        builder = builder.with_note(note);
    }
    for help in ex.helps {
        builder = builder.with_help(help);
    }
    builder.finish().eprint((id, Source::from(src))).ok();
}

fn utf16_to_byte(src: &str, offset: usize) -> usize {
    let mut units = 0;
    for (b, c) in src.char_indices() {
        if units >= offset {
            return b;
        }
        units += c.len_utf16();
    }
    src.len()
}

// javac reports only a start position; widen it to the token found there
fn token_span(src: &str, at: usize) -> Range<usize> {
    let at = at.min(src.len());
    let rest = &src[at..];
    let token = re!(
        r#"^(?:(?:class|interface|enum|record)\s+[\p{L}_$][\p{L}\p{N}_$]*|"""|"(?:[^"\\\n]|\\.)*"?|'(?:[^'\\\n]|\\.)*'?|[\p{L}_$][\p{L}\p{N}_$]*|\d[\w.]*)"#
    );
    if let Some(m) = token.find(rest) {
        return at..at + m.end();
    }
    // Member select: javac points at the dot of `a.b`
    if let Some(after_dot) = rest.strip_prefix('.')
        && let Some(m) = re!(r"^[\p{L}_$][\p{L}\p{N}_$]*").find(after_dot)
    {
        return at + 1..at + 1 + m.end();
    }
    match rest.chars().next() {
        Some(c) => at..at + c.len_utf8(),
        None => at.saturating_sub(1)..at, // end of file
    }
}

// ── Explanations ──────────────────────────────────────────────────────────────

fn take(details: &mut Vec<String>, key: &str) -> Option<String> {
    let idx = details.iter().position(|l| {
        l.strip_prefix(key).is_some_and(|r| r.starts_with(':'))
    })?;
    let line = details.remove(idx);
    Some(line[key.len() + 1..].trim().to_string())
}

fn explain(d: &Diagnostic, src: &str, span: &Range<usize>) -> Explained {
    let msg = d.message.trim_end_matches(';');
    let mut details = d.details.clone();
    let mut e = Explained {
        title: msg.to_string(),
        ..Default::default()
    };
    let token = &src[span.clone()];

    if let Some(lint) = &d.lint {
        explain_lint(lint, token, &mut details, &mut e);
    } else if msg == "cannot find symbol" {
        explain_missing_symbol(src, &mut details, &mut e);
    } else if let Some(c) =
        re!(r"^incompatible types: (.+) cannot be converted to (.+)$").captures(msg)
    {
        let (from, to) = (&c[1], &c[2]);
        e.label = Some(format!("expected `{to}`, found `{from}`"));
        let next = src[span.end..].chars().next();
        if to == "boolean" && token == "=" && next != Some('=') {
            e.helps.push("`=` assigns; use `==` to compare".into());
        } else if from == "String"
            && let Some(parse) = parse_method(to)
        {
            e.helps.push(format!("to read a number from text, use `{parse}(…)`"));
        } else if to == "String" && is_primitive(from) {
            e.helps.push("convert it with `String.valueOf(…)`".into());
        }
    } else if let Some(c) = re!(
        r"^incompatible types: possible lossy conversion from (\S+) to (\S+)$"
    )
    .captures(msg)
    {
        e.label = Some(format!("`{}` may not fit in `{}`", &c[1], &c[2]));
        e.helps.push(format!("cast explicitly if the loss is intended: `({}) …`", &c[2]));
    } else if let Some(c) = re!(
        r"^(method|constructor) (\S+) in (?:class|interface|enum|record) (\S+) cannot be applied to given types$"
    )
    .captures(msg)
    {
        let args = |s: String| {
            if s == "no arguments" { "()".into() } else { format!("({})", s.replace(',', ", ")) }
        };
        let reason = take(&mut details, "reason");
        e.label = Some(reason.unwrap_or_else(|| "arguments don't match".into()));
        let req = take(&mut details, "required").map(args);
        let found = take(&mut details, "found").map(args);
        if let (Some(req), Some(found)) = (req, found) {
            e.notes.push(format!("expected: {req}\n   found: {found}"));
        }
        if let Some(decl) = find_method_decl(src, &c[2], span) {
            e.related.push((decl, format!("`{}` is declared here", &c[2])));
        }
    } else if let Some(c) = re!(
        r"^(\S+) is not abstract and does not override abstract method (.+) in (\S+)$"
    )
    .captures(msg)
    {
        e.label = Some(format!("missing `{}`", &c[2]));
        e.helps.push(format!(
            "implement `{}` from `{}`, or declare `{}` abstract",
            &c[2], &c[3], &c[1]
        ));
    } else if msg == "missing return statement" {
        e.label = Some("the method can end here without returning a value".into());
        e.helps.push("add a `return` (or `throw`) on every path".into());
    } else if let Some(c) =
        re!(r"^unreported exception (\S+); must be caught or declared to be thrown$")
            .captures(msg)
    {
        e.label = Some(format!("can throw `{}`", &c[1]));
        e.helps.push(format!(
            "wrap it in `try {{ … }} catch ({} e) {{ … }}`, or add `throws {}` to the method",
            &c[1], &c[1]
        ));
    } else if let Some(c) = re!(
        r"^non-static (variable|method) (\S+) cannot be referenced from a static context$"
    )
    .captures(msg)
    {
        e.label = Some(format!("this {} belongs to an instance", &c[1]));
        e.helps.push(format!(
            "make `{}` static, or use it through an object (`obj.{}`)",
            &c[2], &c[2]
        ));
    } else if let Some(c) =
        re!(r"^variable (\S+) might not have been initialized$").captures(msg)
    {
        e.label = Some(format!("`{}` is read before it's assigned", &c[1]));
        e.helps.push(format!("give `{}` a value where it is declared", &c[1]));
    } else if let Some(c) =
        re!(r"^variable (\S+) is already defined in (.+)$").captures(msg)
    {
        e.label = Some(format!("`{}` declared again here", &c[1]));
        if let Some(first) = find_var_decl(src, &c[1], span.start) {
            e.related.push((first, "first declared here".into()));
        }
        e.helps.push(format!(
            "rename one of them, or drop the type to reassign: `{} = …`",
            &c[1]
        ));
    } else if re!(r"^(?:'[^']+'(?:, or |, | or )?)+ expected$").is_match(msg) {
        // "';' expected", "')' or ',' expected"
        let tokens: Vec<_> = re!(r"'([^']+)'")
            .captures_iter(msg)
            .map(|c| format!("`{}`", &c[1]))
            .collect();
        e.label = Some(format!("expected {}", tokens.join(" or ")));
    } else if let Some(c) = re!(r"^(.+) expected$").captures(msg) {
        let what = c[1].replace("<identifier>", "a name");
        e.label = Some(format!("expected {what}"));
    } else if msg == "unreachable statement" {
        e.label = Some("this can never run".into());
        e.helps.push(
            "remove it, or the `return`/`break`/`continue`/`throw` before it".into(),
        );
    } else if let Some(c) =
        re!(r"^class (\S+) is public, should be declared in a file named (\S+)$")
            .captures(msg)
    {
        e.helps.push(format!(
            "rename the file to `{}`, or remove `public` from `{}`",
            &c[2], &c[1]
        ));
    } else if let Some(c) =
        re!(r"^cannot assign a value to final variable (\S+)$").captures(msg)
    {
        e.label = Some(format!("`{}` is final", &c[1]));
        e.helps.push("remove `final` from its declaration if it must change".into());
    } else if msg == "reached end of file while parsing" {
        e.label = Some("file ends here".into());
        e.helps.push("a closing `}` is probably missing".into());
    } else if msg == "unclosed string literal" {
        e.helps.push(
            "close the string on the same line; use a text block (`\"\"\"`) for multi-line text".into(),
        );
    } else if let Some(c) =
        re!(r"^bad operand types for binary operator '(.+)'$").captures(msg)
    {
        let a = take(&mut details, "first type");
        let b = take(&mut details, "second type");
        if let (Some(a), Some(b)) = (a, b) {
            e.label = Some(format!("`{a} {} {b}` is not defined", &c[1]));
        }
    } else if msg.starts_with("invalid method declaration; return type required") {
        e.title = msg.to_string();
        e.label = Some("no return type".into());
        e.helps.push(
            "add a return type such as `void`; a constructor must match the class name".into(),
        );
    } else if let Some(c) =
        re!(r"^(\S+) has private access in (\S+)$").captures(msg)
    {
        e.label = Some(format!("private to `{}`", &c[2]));
    } else if re!(r"^illegal start of (expression|type)$").is_match(msg) {
        e.helps.push("look for a missing `;`, `)` or `}` just before this".into());
    } else if msg == "not a statement" {
        e.helps.push("an expression on its own does nothing; assign it or call a method".into());
    } else if msg.starts_with("illegal character:") {
        e.label = Some("not allowed in Java source here".into());
    } else if msg == "'else' without 'if'" {
        e.helps.push("check the braces and `;` around the `if` above".into());
    }

    if !details.is_empty() {
        e.notes.push(details.join("\n"));
    }
    e
}

fn explain_lint(
    lint: &str,
    token: &str,
    details: &mut Vec<String>,
    e: &mut Explained,
) {
    match lint {
        "rawtypes" => {
            details.truncate(1); // drop the "where E is a type-variable" block
            e.label = Some("raw type".into());
            e.helps
                .push(format!("add type arguments, e.g. `{token}<>`"));
        }
        "unchecked" => {
            e.label = Some("unchecked".into());
            e.helps.push(
                "usually caused by a raw type nearby; add type arguments"
                    .into(),
            );
        }
        "deprecation" | "removal" => {
            e.helps.push(
                "check the API's documentation for its replacement".into(),
            );
        }
        "serial" => {
            e.helps.push(
                "declare `private static final long serialVersionUID = 1L;`"
                    .into(),
            );
        }
        "fallthrough" => {
            e.helps.push(
                "add `break;` if falling into this case is unintended".into(),
            );
        }
        "static" => {
            e.helps
                .push("access it through the class name instead".into());
        }
        "cast" => e.helps.push("remove the cast".into()),
        "empty" => e.helps.push("remove the stray `;`".into()),
        "divzero" => e.label = Some("always throws ArithmeticException".into()),
        _ => {}
    }
}

fn explain_missing_symbol(
    src: &str,
    details: &mut Vec<String>,
    e: &mut Explained,
) {
    let Some(sym) = take(details, "symbol") else {
        return;
    };
    let loc = take(details, "location");
    let (kind, what) = sym
        .split_once(char::is_whitespace)
        .map(|(k, w)| (k, w.trim()))
        .unwrap_or(("symbol", sym.as_str()));
    let name = what.split('(').next().unwrap_or(what);

    e.title = format!("cannot find symbol `{what}`");
    e.label = Some(match &loc {
        Some(loc) => {
            format!("no {kind} `{name}` in {}", describe_location(loc))
        }
        None => format!("no {kind} `{name}` in scope"),
    });
    if matches!(kind, "class" | "interface")
        && let Some(pkg) = known_import(name)
    {
        e.helps
            .push(format!("add `import {pkg}.{name};` at the top of the file"));
    } else if let Some(s) = suggest(name, kind, src) {
        e.helps.push(format!("did you mean `{s}`?"));
    }
}

fn describe_location(loc: &str) -> String {
    if let Some(c) = re!(r"^variable (\S+) of type (.+)$").captures(loc) {
        return format!("`{}` (of type `{}`)", &c[1], &c[2]);
    }
    if let Some(c) =
        re!(r"^(class|interface|enum|record|package) (\S+)$").captures(loc)
    {
        return format!("{} `{}`", &c[1], &c[2]);
    }
    loc.to_string()
}

fn parse_method(ty: &str) -> Option<&'static str> {
    Some(match ty {
        "int" | "Integer" => "Integer.parseInt",
        "long" | "Long" => "Long.parseLong",
        "double" | "Double" => "Double.parseDouble",
        "float" | "Float" => "Float.parseFloat",
        "boolean" | "Boolean" => "Boolean.parseBoolean",
        _ => return None,
    })
}

fn is_primitive(ty: &str) -> bool {
    matches!(
        ty,
        "int"
            | "long"
            | "double"
            | "float"
            | "boolean"
            | "char"
            | "byte"
            | "short"
    )
}

const IMPORTS: &[(&str, &[&str])] = &[
    (
        "java.util",
        &[
            "List",
            "ArrayList",
            "LinkedList",
            "Map",
            "HashMap",
            "TreeMap",
            "LinkedHashMap",
            "Set",
            "HashSet",
            "TreeSet",
            "LinkedHashSet",
            "Queue",
            "Deque",
            "ArrayDeque",
            "PriorityQueue",
            "Stack",
            "Vector",
            "Iterator",
            "Collection",
            "Collections",
            "Arrays",
            "Scanner",
            "Random",
            "Optional",
            "Objects",
            "StringJoiner",
            "UUID",
            "Date",
            "Comparator",
        ],
    ),
    (
        "java.util.function",
        &[
            "Function",
            "BiFunction",
            "Supplier",
            "Consumer",
            "BiConsumer",
            "Predicate",
            "UnaryOperator",
            "BinaryOperator",
        ],
    ),
    ("java.util.stream", &["Stream", "Collectors", "IntStream"]),
    (
        "java.util.concurrent",
        &[
            "ExecutorService",
            "Executors",
            "CompletableFuture",
            "ConcurrentHashMap",
            "TimeUnit",
            "Future",
        ],
    ),
    (
        "java.util.concurrent.atomic",
        &["AtomicInteger", "AtomicLong"],
    ),
    (
        "java.io",
        &[
            "File",
            "IOException",
            "UncheckedIOException",
            "FileNotFoundException",
            "BufferedReader",
            "InputStreamReader",
            "FileReader",
            "FileWriter",
            "BufferedWriter",
            "PrintWriter",
            "Serializable",
        ],
    ),
    ("java.nio.file", &["Files", "Path", "Paths"]),
    (
        "java.time",
        &[
            "LocalDate",
            "LocalDateTime",
            "LocalTime",
            "Duration",
            "Instant",
        ],
    ),
    ("java.math", &["BigInteger", "BigDecimal"]),
];

const JAVA_LANG: &[&str] = &[
    "String",
    "Integer",
    "Long",
    "Double",
    "Float",
    "Boolean",
    "Character",
    "Byte",
    "Short",
    "Object",
    "Math",
    "System",
    "StringBuilder",
    "Thread",
    "Runnable",
    "Exception",
    "RuntimeException",
    "IllegalArgumentException",
    "IllegalStateException",
    "NullPointerException",
    "Iterable",
    "Comparable",
    "Number",
    "Override",
    "int",
    "long",
    "double",
    "float",
    "boolean",
    "char",
    "byte",
    "short",
    "void",
];

const COMMON_METHODS: &[&str] = &[
    "println",
    "print",
    "printf",
    "format",
    "length",
    "size",
    "charAt",
    "substring",
    "equals",
    "equalsIgnoreCase",
    "hashCode",
    "toString",
    "valueOf",
    "parseInt",
    "parseDouble",
    "add",
    "addAll",
    "get",
    "set",
    "put",
    "getOrDefault",
    "remove",
    "contains",
    "containsKey",
    "isEmpty",
    "indexOf",
    "split",
    "trim",
    "strip",
    "toUpperCase",
    "toLowerCase",
    "startsWith",
    "endsWith",
    "replace",
    "append",
    "stream",
    "map",
    "filter",
    "forEach",
    "collect",
    "sort",
    "compareTo",
    "nextInt",
    "nextLine",
    "hasNext",
    "sqrt",
    "max",
    "min",
    "abs",
    "pow",
];

fn known_import(name: &str) -> Option<&'static str> {
    IMPORTS
        .iter()
        .find(|(_, names)| names.contains(&name))
        .map(|(pkg, _)| *pkg)
}

// Closest identifier in the file or common JDK names, within a small edit distance
fn suggest(name: &str, kind: &str, src: &str) -> Option<String> {
    let mut candidates: HashSet<&str> = re!(r"[\p{L}_$][\p{L}\p{N}_$]*")
        .find_iter(src)
        .map(|m| m.as_str())
        .collect();
    match kind {
        "class" | "interface" => {
            candidates.extend(JAVA_LANG);
            candidates.extend(IMPORTS.iter().flat_map(|(_, n)| n.iter()));
        }
        "method" => candidates.extend(COMMON_METHODS),
        _ => {}
    }
    let max = (name.chars().count() / 3).max(1);
    candidates
        .into_iter()
        .filter(|c| *c != name)
        .map(|c| (strsim::damerau_levenshtein(name, c), c))
        .filter(|(dist, _)| *dist <= max)
        // Ties: closest by Jaro-Winkler, so `printn` prefers `println`
        .min_by(|(da, a), (db, b)| {
            da.cmp(db).then_with(|| {
                strsim::jaro_winkler(name, b)
                    .total_cmp(&strsim::jaro_winkler(name, a))
            })
        })
        .map(|(_, c)| c.to_string())
}

// Words that can precede `name(` or `name =` without declaring it
const NOT_TYPES: &[&str] = &[
    "return",
    "new",
    "throw",
    "else",
    "case",
    "yield",
    "instanceof",
    "assert",
    "do",
];

fn find_method_decl(
    src: &str,
    name: &str,
    call: &Range<usize>,
) -> Option<Range<usize>> {
    let pat = format!(
        r"([\p{{L}}_$][\w$]*)(?:<[^;{{}}()]*>)?(?:\[\])*\s+({})\s*\(",
        regex::escape(name)
    );
    Regex::new(&pat)
        .ok()?
        .captures_iter(src)
        .filter(|c| !NOT_TYPES.contains(&&c[1]))
        .map(|c| c.get(2).unwrap().range())
        .find(|r| r != call)
}

fn find_var_decl(src: &str, name: &str, before: usize) -> Option<Range<usize>> {
    let pat = format!(
        r"([\p{{L}}_$][\w$]*)(?:<[^;{{}}()]*>)?(?:\[\])*\s+({})\b\s*[=;,:)]",
        regex::escape(name)
    );
    Regex::new(&pat)
        .ok()?
        .captures_iter(src)
        .filter(|c| !NOT_TYPES.contains(&&c[1]))
        .map(|c| c.get(2).unwrap().range())
        .take_while(|r| r.end <= before)
        .last()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(
        sev: &str,
        lint: &str,
        off: usize,
        line: usize,
        msg: &str,
    ) -> String {
        format!("{MARKER}\t{sev}\t{lint}\t{off}\t{line}\tBad.java\t{msg}")
    }

    #[test]
    fn flags_use_marker() {
        for f in JAVAC_FLAGS {
            assert!(f.split_once('=').unwrap().1.starts_with(MARKER));
        }
    }

    #[test]
    fn parses_javac_diagnostics() {
        let out = [
            header("error: ", "", 57, 2, "cannot find symbol"),
            "  void f() { undefinedVar++; }".into(),
            "             ^".into(),
            "  symbol:   variable undefinedVar".into(),
            "  location: class Bad".into(),
            header("warning: ", "[rawtypes] ", 90, 7, "found raw type: List"),
            "Note: Bad.java uses unchecked or unsafe operations.".into(),
            "1 error".into(),
            "1 warning".into(),
        ]
        .join("\n");
        let p = parse(&out);
        assert_eq!(p.diags.len(), 2);
        assert_eq!(p.diags[0].severity, Severity::Error);
        assert_eq!((p.diags[0].offset, p.diags[0].line), (57, 2));
        assert_eq!(
            p.diags[0].details,
            ["symbol:   variable undefinedVar", "location: class Bad"]
        );
        assert_eq!(p.diags[1].severity, Severity::Warning);
        assert_eq!(p.diags[1].lint.as_deref(), Some("rawtypes"));
        assert_eq!(
            p.loose,
            ["Note: Bad.java uses unchecked or unsafe operations."]
        );
    }

    #[test]
    fn source_line_at_column_zero_is_skipped() {
        let out = [
            header("error: ", "", 0, 1, "x"),
            "clas A {}".into(),
            "^".into(),
        ]
        .join("\n");
        let p = parse(&out);
        assert!(p.diags[0].details.is_empty() && p.loose.is_empty());
    }

    #[test]
    fn unmarked_output_is_not_parsed() {
        let p = parse("Bad.java:2: error: nope\nerror: invalid flag: -Xbogus");
        assert!(p.diags.is_empty());
    }

    #[test]
    fn token_spans() {
        let src =
            r#"int x = "a\"b"; System.out.printn(1); class Foo {} 12.5f;"#;
        let span = |needle: &str| {
            let at = src.find(needle).unwrap();
            src[token_span(src, at)].to_string()
        };
        assert_eq!(span("x ="), "x");
        assert_eq!(span("\"a"), r#""a\"b""#);
        assert_eq!(span(".printn"), "printn");
        assert_eq!(span("class"), "class Foo");
        assert_eq!(span("12.5f"), "12.5f");
        assert_eq!(span("= \""), "=");
        assert_eq!(token_span(src, src.len()), src.len() - 1..src.len());
    }

    #[test]
    fn utf16_offsets_map_to_bytes() {
        let src = "é😀x";
        assert_eq!(utf16_to_byte(src, 1), 2);
        assert_eq!(utf16_to_byte(src, 3), 6);
        assert_eq!(&src[utf16_to_byte(src, 3)..], "x");
    }

    fn diag(msg: &str, details: &[&str]) -> Diagnostic {
        Diagnostic {
            severity: Severity::Error,
            lint: None,
            offset: 0,
            line: 1,
            file: "Bad.java".into(),
            message: msg.into(),
            details: details.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn missing_symbol_suggests_import_or_typo() {
        let src = "class A { Strin s; List<String> l; }";
        let d = diag(
            "cannot find symbol",
            &["symbol:   class Strin", "location: class A"],
        );
        let e = explain(&d, src, &(10..15));
        assert_eq!(e.title, "cannot find symbol `Strin`");
        assert_eq!(e.label.as_deref(), Some("no class `Strin` in class `A`"));
        assert_eq!(e.helps, ["did you mean `String`?"]);
        assert!(e.notes.is_empty());

        let d = diag(
            "cannot find symbol",
            &["symbol:   class List", "location: class A"],
        );
        let e = explain(&d, src, &(19..23));
        assert_eq!(
            e.helps,
            ["add `import java.util.List;` at the top of the file"]
        );
    }

    #[test]
    fn method_arity_mismatch_points_at_declaration() {
        let src = "static int twice(int n) { return twice(n, 1); }";
        let call = src.rfind("twice").unwrap();
        let d = diag(
            "method twice in class A cannot be applied to given types;",
            &[
                "required: int",
                "found:    int,int",
                "reason: actual and formal argument lists differ in length",
            ],
        );
        let e = explain(&d, src, &(call..call + 5));
        assert_eq!(
            e.title,
            "method twice in class A cannot be applied to given types"
        );
        assert_eq!(e.notes, ["expected: (int)\n   found: (int, int)"]);
        assert_eq!(e.related[0].0, 11..16);
    }

    #[test]
    fn redefinition_points_at_first_declaration() {
        let src = "int y = 5; return y; int y = 6;";
        let second = src.rfind('y').unwrap();
        let d = diag(
            "variable y is already defined in method main(String[])",
            &[],
        );
        let e = explain(&d, src, &(second..second + 1));
        assert_eq!(e.related[0].0, 4..5);
    }

    #[test]
    fn assignment_in_condition() {
        let src = "if (x = 5) {}";
        let d = diag(
            "incompatible types: int cannot be converted to boolean",
            &[],
        );
        let e = explain(&d, src, &(6..7));
        assert_eq!(e.label.as_deref(), Some("expected `boolean`, found `int`"));
        assert_eq!(e.helps, ["`=` assigns; use `==` to compare"]);
    }

    #[test]
    fn expected_token_labels() {
        let label = |msg: &str| explain(&diag(msg, &[]), " ", &(0..1)).label;
        assert_eq!(label("';' expected").unwrap(), "expected `;`");
        assert_eq!(
            label("')' or ',' expected").unwrap(),
            "expected `)` or `,`"
        );
        assert_eq!(label("<identifier> expected").unwrap(), "expected a name");
    }
}
