//! Invariants of the repository as a whole, checked against the files themselves:
//!
//! - SEC-04 (nothing leaves by default): no production code opens a socket, writes a file,
//!   starts a process or prints where it should not, and no crate in the lockfile speaks
//!   the network.
//! - REL-01 (reproducibility): the lockfiles are committed and current, the toolchain is one
//!   pinned release, every digest an operator configuration pins is listed with its
//!   provenance, the hardware of the measurements is recorded, the Python checks are
//!   pinned, and every dependency has a licence.
//! - DOC-01 (traceability): every planned test marked implemented in Rust has a Rust test
//!   that carries its ID, every Rust test named after a planned test names one that exists,
//!   the scenarios the acceptance suite runs are those the matrix says it runs, every status
//!   is from the vocabulary of the matrices, and a requirement accepted by a scope change
//!   cites its scope note (ADR-0029). (The links between requirements, tests, evidence and
//!   ADRs are checked by `docs/thesis/validar_paquete.py`.)
//!
//! They need no screen, no model and no input.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde_json::Value;
use sha2::{Digest, Sha256};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn read(relative: &str) -> String {
    let path = root().join(relative);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()))
}

/// A CSV file as rows of `column -> value` (UTF-8 with or without a BOM, RFC 4180 quotes).
fn csv(relative: &str) -> Vec<BTreeMap<String, String>> {
    let text = read(relative);
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let mut rows: Vec<Vec<String>> = Vec::new();
    let (mut row, mut field, mut quoted) = (Vec::new(), String::new(), false);
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match (c, quoted) {
            ('"', true) if chars.peek() == Some(&'"') => {
                field.push('"');
                chars.next();
            }
            ('"', _) => quoted = !quoted,
            (',', false) => row.push(std::mem::take(&mut field)),
            ('\r', false) => {}
            ('\n', false) => {
                row.push(std::mem::take(&mut field));
                rows.push(std::mem::take(&mut row));
            }
            (c, _) => field.push(c),
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    let header = rows.remove(0);
    rows.into_iter()
        .map(|values| {
            assert_eq!(values.len(), header.len(), "{relative}: {values:?}");
            header.iter().cloned().zip(values).collect()
        })
        .collect()
}

/// Every file under `dir` (relative to the repository) with one of `extensions`, skipping
/// build output and the directories named in `skip`.
fn files(dir: &str, extensions: &[&str], skip: &[&str]) -> Vec<(String, PathBuf)> {
    fn walk(
        base: &Path,
        dir: &Path,
        extensions: &[&str],
        skip: &[&str],
        out: &mut Vec<(String, PathBuf)>,
    ) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let mut entries: Vec<_> = entries.map(|e| e.unwrap().path()).collect();
        entries.sort();
        for path in entries {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if path.is_dir() {
                if name != "target" && !skip.contains(&name.as_str()) {
                    walk(base, &path, extensions, skip, out);
                }
            } else if path
                .extension()
                .is_some_and(|e| extensions.contains(&e.to_string_lossy().as_ref()))
            {
                let relative = path
                    .strip_prefix(base)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                out.push((relative, path));
            }
        }
    }
    let base = root().canonicalize().unwrap();
    let mut out = Vec::new();
    walk(&base, &base.join(dir), extensions, skip, &mut out);
    out
}

/// The Rust sources of the product, each as [`production_text`] reads it: no tests, no
/// examples, no benchmark, and nothing of the acceptance crate.
fn production_sources() -> Vec<(String, String)> {
    files(
        "src",
        &["rs"],
        &["tests", "examples", "benches", "acceptance"],
    )
    .into_iter()
    .map(|(relative, path)| {
        let text = std::fs::read_to_string(path).unwrap();
        let production = production_text(&relative, &text);
        (relative, production)
    })
    .collect()
}

/// The production part of a source: its text up to its unit-test module, except for a file of
/// [`SEC_04_EXCEPTIONS`], which is read whole, so that a test-module marker cannot hide part of
/// it from the check (the check refuses such a marker there).
fn production_text(path: &str, text: &str) -> String {
    if SEC_04_EXCEPTIONS.iter().any(|(file, _)| *file == path) {
        return text.to_owned();
    }
    let end = text.find("#[cfg(test)]").unwrap_or(text.len());
    text[..end].to_owned()
}

/// Lines of `text` that are code (not a `//` comment) and contain `needle`.
fn code_lines_with<'a>(text: &'a str, needle: &str) -> Vec<&'a str> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.starts_with("//") && l.contains(needle))
        .collect()
}

// ---- SEC-04 ----

/// SEC-04: the product's code has no path that could carry a capture or a secret out: it
/// opens no socket, writes no file, starts no process, and prints only where the rules of
/// AGENTS.md allow (stdout belongs to MCP; diagnostics go to stderr from a short list of
/// places that print numbers, counts and its own sentences, never screen content).
#[test]
fn sec_04_no_production_code_opens_a_socket_writes_a_file_or_starts_a_process() {
    let sources = production_sources();
    assert!(sources.len() > 50, "{} sources scanned", sources.len());
    let found = sec_04_findings(&sources);
    assert!(found.is_empty(), "{found:#?}");
}

/// What SEC-04's source check refuses, anywhere in the product's code.
const SEC_04_FORBIDDEN: [&str; 17] = [
    "std::net",
    "TcpStream",
    "TcpListener",
    "UdpSocket",
    "tokio::net",
    "reqwest",
    "hyper::",
    "File::create",
    "fs::write",
    "OpenOptions",
    "create_dir",
    "fs::copy",
    "fs::rename",
    "fs::remove",
    ".save(",
    "Command::new",
    "dbg!",
];

/// The client file of the broker's named pipe.
const PIPE_CLIENT: &str = "src/adapters/mcp/src/pipe/client.rs";

/// The one exception to SEC-04's source check (ADR-0043, decision 12; proposed): the client end
/// of the broker's named pipe opens its handle with `std::fs::OpenOptions`, because that is the
/// only safe way to ask for an identification-level quality of service. It is the pair of one
/// file and one forbidden substring, and nothing wider: every other file keeps failing on
/// `OpenOptions`, and this file keeps failing on every other forbidden substring.
///
/// **The digest pin is the guarantee** ([`PIPE_CLIENT_SHA256`], D40): the exception covers
/// exactly the bytes a reviewer read. The lexical rules of [`sec_04_pipe_client_text_findings`]
/// are a second, best-effort tripwire that records what the reviewed file may contain; they are
/// not claimed to be independent of formatting, nor to tie each setter to the open when the file
/// and the pin change together. A change to the file, the pin or the rules shows in the diff of
/// this test file and of the client file, and that review is the control. Removing the transport
/// removes this entry.
const SEC_04_EXCEPTIONS: [(&str, &str); 1] = [(PIPE_CLIENT, "OpenOptions")];

/// The SHA-256 of [`PIPE_CLIENT`] as reviewed, its line ends read as `\n`: the guarantee of the
/// exception. It holds only while the file's digest is this one: any change to the client shows
/// as a change to this line in the same commit, for a reviewer to read both (D39, D40).
const PIPE_CLIENT_SHA256: &str = "feac80cf40f0e83753bb1ab7dccf00e983fe0e3b7b9677390a6fbb84f9c820df";

/// SEC-04's source check over `sources` (path, production text): each code line that holds a
/// forbidden substring, except where [`SEC_04_EXCEPTIONS`] allows it and its bounds hold.
fn sec_04_findings(sources: &[(String, String)]) -> Vec<String> {
    sec_04_findings_with(sources, &SEC_04_EXCEPTIONS)
}

/// [`sec_04_findings`] with the list of exceptions given, so that a test can widen it: a list
/// other than the one pair of [`SEC_04_EXCEPTIONS`] is itself a finding.
fn sec_04_findings_with(sources: &[(String, String)], exceptions: &[(&str, &str)]) -> Vec<String> {
    let mut found = Vec::new();
    if exceptions != [(PIPE_CLIENT, "OpenOptions")] {
        found.push(format!(
            "SEC-04 has one exception, ({PIPE_CLIENT}, OpenOptions), and no other: {exceptions:?}"
        ));
    }
    for (path, text) in sources {
        for needle in SEC_04_FORBIDDEN {
            if exceptions.contains(&(path.as_str(), needle)) {
                found.extend(
                    sec_04_pipe_client_findings(text)
                        .into_iter()
                        .map(|f| format!("{path}: {f}")),
                );
            } else {
                for line in code_lines_with(text, needle) {
                    found.push(format!("{path}: {line}"));
                }
            }
        }
    }
    found
}

/// The hexadecimal SHA-256 of `text` with its line ends read as `\n`.
fn sha256_lf(text: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut hex = String::with_capacity(64);
    for b in Sha256::digest(text.replace("\r\n", "\n").as_bytes()) {
        hex.push(char::from(HEX[usize::from(b >> 4)]));
        hex.push(char::from(HEX[usize::from(b & 0x0f)]));
    }
    hex
}

/// The exception's bounds inside the pipe's client file: its digest is the pinned one, and its
/// text keeps the rules of [`sec_04_pipe_client_text_findings`].
fn sec_04_pipe_client_findings(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    let digest = sha256_lf(text);
    if digest != PIPE_CLIENT_SHA256 {
        found.push(format!(
            "the pipe client's SHA-256 is {digest}, not the pinned {PIPE_CLIENT_SHA256}: a \
             change to the client is reviewed, and pinned, in the same commit"
        ));
    }
    found.extend(sec_04_pipe_client_text_findings(text));
    found
}

/// The macros the client file may invoke: none.
const PIPE_CLIENT_MACROS: [&str; 0] = [];

/// Words the client file may not hold anywhere, comments included, as whole identifiers: the
/// options that create, truncate, extend or delete a file (`attributes` could carry
/// `FILE_FLAG_DELETE_ON_CLOSE`), `unsafe`, any `cfg` (a test module or a platform switch could
/// hide code), and what could pull other code in (`extern`, `mod`, `include*`, `macro_rules`,
/// `asm`).
const PIPE_CLIENT_NEVER: [&str; 15] = [
    "create",
    "create_new",
    "truncate",
    "append",
    "creation_disposition",
    "attributes",
    "unsafe",
    "cfg",
    "extern",
    "mod",
    "include",
    "include_str",
    "include_bytes",
    "macro_rules",
    "asm",
];

/// The client file's text with its `//` comments taken out. Only sound because the file has no
/// string or character literal that could hold `//`: the rules refuse every `"`.
fn without_line_comments(text: &str) -> String {
    text.lines()
        .map(|line| line.find("//").map_or(line, |at| &line[..at]))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Every macro invocation of `code`: an identifier, then `!`, then an opening bracket, with any
/// whitespace in between.
fn macro_invocations(code: &str) -> Vec<String> {
    let chars: Vec<char> = code.chars().collect();
    let mut found = Vec::new();
    for (at, &c) in chars.iter().enumerate() {
        if c != '!' {
            continue;
        }
        let next = chars[at + 1..].iter().find(|c| !c.is_whitespace());
        if !matches!(next, Some('(' | '[' | '{')) {
            continue;
        }
        let mut end = at;
        while end > 0 && chars[end - 1].is_whitespace() {
            end -= 1;
        }
        let mut start = end;
        while start > 0 && (chars[start - 1].is_alphanumeric() || chars[start - 1] == '_') {
            start -= 1;
        }
        if start < end {
            found.push(chars[start..end].iter().collect());
        }
    }
    found
}

/// The lexical rules the reviewed client file keeps (ADR-0043, decision 12): a best-effort
/// tripwire beside the pin, which is the guarantee (see [`SEC_04_EXCEPTIONS`]). Most of them read
/// the code without its `//` comments and its whitespace, so a space or a line break inside a
/// method chain or between an attribute's tokens changes nothing for them:
///
/// - no `"` and no block comment (in the raw text); no attribute (`#[` or `#!`, in the code
///   without whitespace); no macro but [`PIPE_CLIENT_MACROS`]; none of [`PIPE_CLIENT_NEVER`] as a
///   word anywhere;
/// - `OpenOptions` stands exactly three times: on its two `use` lines, exactly as written here
///   (so neither renames it), and in one `OpenOptions::new()`;
/// - one `.open(`, of `name.path()`;
/// - one `.custom_flags(`, of `FILE_FLAG_OVERLAPPED`, and one `.security_qos_flags(`, of
///   `SECURITY_IDENTIFICATION`, each constant defined once with its value and named nowhere
///   else.
fn sec_04_pipe_client_text_findings(text: &str) -> Vec<String> {
    let text = text.replace("\r\n", "\n");
    let mut found = Vec::new();
    for never in ["\"", "/*"] {
        if text.contains(never) {
            found.push(format!("`{never}` in the pipe client"));
        }
    }
    for word in text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')) {
        if PIPE_CLIENT_NEVER.contains(&word) {
            found.push(format!("`{word}` in the pipe client"));
        }
    }
    let code = without_line_comments(&text);
    for invoked in macro_invocations(&code) {
        if !PIPE_CLIENT_MACROS.contains(&invoked.as_str()) {
            found.push(format!("the macro `{invoked}!` in the pipe client"));
        }
    }
    let flat: String = code.chars().filter(|c| !c.is_whitespace()).collect();
    for never in ["#[", "#!"] {
        if flat.contains(never) {
            found.push(format!("an attribute (`{never}`) in the pipe client"));
        }
    }
    let exactly = |piece: &str, times: usize, found: &mut Vec<String>| {
        let n = flat.matches(piece).count();
        if n != times {
            found.push(format!(
                "`{piece}` stands {n} times in the pipe client, not {times}"
            ));
        }
    };
    exactly("OpenOptions", 3, &mut found);
    exactly("usestd::fs::OpenOptions;", 1, &mut found);
    exactly("usestd::os::windows::fs::OpenOptionsExt;", 1, &mut found);
    exactly("OpenOptions::new()", 1, &mut found);
    exactly(".open(", 1, &mut found);
    exactly(".open(name.path())", 1, &mut found);
    exactly(".custom_flags(", 1, &mut found);
    exactly(".custom_flags(FILE_FLAG_OVERLAPPED)", 1, &mut found);
    exactly(".security_qos_flags(", 1, &mut found);
    exactly(
        ".security_qos_flags(SECURITY_IDENTIFICATION)",
        1,
        &mut found,
    );
    exactly("FILE_FLAG_OVERLAPPED", 2, &mut found);
    exactly("constFILE_FLAG_OVERLAPPED:u32=0x4000_0000;", 1, &mut found);
    exactly("SECURITY_IDENTIFICATION", 2, &mut found);
    exactly(
        "constSECURITY_IDENTIFICATION:u32=0x0001_0000;",
        1,
        &mut found,
    );
    found
}

/// The pipe client's text as the source check reads it.
fn pipe_client() -> (String, String) {
    let text = read(PIPE_CLIENT);
    (PIPE_CLIENT.to_owned(), production_text(PIPE_CLIENT, &text))
}

/// The exception admits the client file as it is: its digest is the pinned one, its text keeps
/// the rules, and it is among the sources scanned, whole.
#[test]
fn sec_04_the_source_check_admits_the_pipe_client_as_it_is() {
    let (path, text) = pipe_client();
    assert_eq!(sha256_lf(&text), PIPE_CLIENT_SHA256, "the pin is current");
    assert_eq!(
        sec_04_pipe_client_text_findings(&text),
        Vec::<String>::new()
    );
    assert_eq!(
        sec_04_findings(&[(path, text.clone())]),
        Vec::<String>::new()
    );
    assert!(
        production_sources()
            .iter()
            .any(|(p, t)| p == PIPE_CLIENT && *t == text),
        "the client file is scanned, whole"
    );
}

/// Every way of widening the exception inside the client file is refused by the rules, whatever
/// its formatting, and by the pin; and a change the rules allow is still refused by the pin.
#[test]
#[allow(clippy::too_many_lines)] // one list of cases, each one line or two
fn sec_04_the_source_check_refuses_the_pipe_client_with_anything_more() {
    let (path, text) = pipe_client();
    let flag = ".custom_flags(FILE_FLAG_OVERLAPPED)";
    let qos = ".security_qos_flags(SECURITY_IDENTIFICATION)";
    let open = "let file = OpenOptions::new()";
    let opened = ".open(name.path())?;";
    assert!(
        text.contains(flag) && text.contains(qos) && text.contains(open) && text.contains(opened)
    );
    let after = |at: &str, added: &str| text.replacen(at, &format!("{at}\n        {added}"), 1);
    let cases = [
        ("create", after(flag, ".create(true)")),
        ("create_new", after(flag, ".create_new(true)")),
        ("truncate", after(flag, ".truncate(true)")),
        ("append", after(flag, ".append(true)")),
        ("disposition", after(flag, ".creation_disposition(2)")),
        ("attributes", after(flag, ".attributes(0x0400_0000)")),
        ("create split by a space", after(flag, ". create (true)")),
        ("create split by a line break", after(flag, ".\n        create(true)")),
        (
            "attributes split by a line break",
            after(flag, ".attributes\n        (0x0400_0000)"),
        ),
        (
            "another flag",
            text.replacen(flag, ".custom_flags(FILE_FLAG_OVERLAPPED | 0x0400_0000)", 1),
        ),
        (
            "another flag split by line breaks",
            text.replacen(
                flag,
                ".custom_flags(\n            FILE_FLAG_OVERLAPPED\n            | 0x0400_0000,\n        )",
                1,
            ),
        ),
        ("a second flag call", after(flag, flag)),
        (
            "a second flag call split by a space",
            after(flag, ". custom_flags (FILE_FLAG_OVERLAPPED)"),
        ),
        (
            "the flag's value changed",
            text.replacen("0x4000_0000;", "0x4400_0000;", 1),
        ),
        ("no quality of service", text.replacen(qos, "", 1)),
        (
            "impersonation level",
            text.replacen("0x0001_0000;", "0x0002_0000;", 1),
        ),
        (
            "a second call",
            format!("{text}\nfn more() -> io::Result<()> {{ OpenOptions::new().open(name) }}\n"),
        ),
        (
            "a second call spelled with spaces",
            format!("{text}\nfn more() {{ let _ = OpenOptions :: new (); }}\n"),
        ),
        (
            "the constructor in a string, the real open spelled otherwise",
            text.replacen(
                open,
                "let _shown = \"OpenOptions::new()\";\n    let file = <OpenOptions>::new()",
                1,
            ),
        ),
        (
            "the constructor in a block comment, the real open spelled otherwise",
            text.replacen(
                open,
                "/* OpenOptions::new() */\n    let file = <OpenOptions>::new()",
                1,
            ),
        ),
        (
            "the constructor in a line comment, the real open spelled otherwise",
            text.replacen(
                open,
                "// OpenOptions::new()\n    let file = <OpenOptions>::new()",
                1,
            ),
        ),
        (
            "another path opened",
            text.replacen(opened, ".open(r\"C:\\x\")?;", 1),
        ),
        (
            "a renaming use",
            text.replacen(
                "use std::fs::OpenOptions;",
                "use std::fs::OpenOptions as Opener;",
                1,
            ),
        ),
        (
            "a third use",
            text.replacen(
                "use std::fs::OpenOptions;",
                "use std::fs::OpenOptions;\nuse tokio::fs::OpenOptions as Other;",
                1,
            ),
        ),
        (
            "OpenOptions on another line",
            format!("{text}\ntype Opener = OpenOptions;\n"),
        ),
        (
            "a unit-test module hiding the rest",
            text.replacen(open, &format!("#[cfg(test)]\n    {open}"), 1),
        ),
        (
            "a test marker spelled with spaces",
            format!("{text}\n#[cfg( test )]\nmod tests {{}}\n"),
        ),
        ("an unsafe block", after(opened, "unsafe { }")),
        (
            "a macro",
            format!("{text}\nfn more() {{ let _ = concat !(1); }}\n"),
        ),
        (
            "another forbidden substring",
            format!("{text}\nfn more() {{ let _ = std::fs::write(\"x\", b\"\"); }}\n"),
        ),
        (
            "a file created",
            format!("{text}\nfn more() {{ let _ = std::fs::File::create(\"x\"); }}\n"),
        ),
    ];
    for (case, changed) in cases {
        assert_ne!(changed, text, "{case}: the change applies");
        assert!(
            !sec_04_pipe_client_text_findings(&changed).is_empty(),
            "{case} passed the rules"
        );
        assert!(
            !sec_04_findings(&[(path.clone(), changed)]).is_empty(),
            "{case} passed the check"
        );
    }
    // A change the rules allow, one byte of a comment, is still refused: by the pin.
    let one_byte = text.replacen("one function", "One function", 1);
    assert_ne!(one_byte, text);
    assert_eq!(
        sec_04_pipe_client_text_findings(&one_byte),
        Vec::<String>::new()
    );
    let found = sec_04_findings(&[(path.clone(), one_byte)]);
    assert!(
        found.len() == 1 && found[0].contains("SHA-256"),
        "{found:?}"
    );
    // Line ends are not a change: the pin reads `\r\n` as `\n`.
    let crlf = text.replace('\n', "\r\n");
    assert_eq!(sec_04_findings(&[(path, crlf)]), Vec::<String>::new());
}

/// The lexical rules on their own, without the digest (D40 G5): each mutant of the client file
/// is refused by the rule it breaks, whatever the pin says. The attribute introducers are split
/// by legal whitespace, so only the rule that reads the code without whitespace sees them.
#[test]
fn sec_04_the_lexical_rules_refuse_mutants_of_the_client_on_their_own() {
    let (_, text) = pipe_client();
    assert_eq!(
        sec_04_pipe_client_text_findings(&text),
        Vec::<String>::new()
    );
    let open = "pub(super) fn open(";
    assert!(text.contains(open));
    let before = |added: &str| text.replacen(open, &format!("{added}\n{open}"), 1);
    let cases = [
        ("an attribute", before("#[inline]"), "attribute"),
        (
            "an attribute split by a space",
            before("# [inline]"),
            "attribute",
        ),
        (
            "an attribute split by a line break",
            before("#\n[inline]"),
            "attribute",
        ),
        (
            "an inner attribute split by spaces",
            text.replacen("use std::io;", "# ! [allow(unused)]\nuse std::io;", 1),
            "attribute",
        ),
        ("a string", before("const NAME: &str = \"x\";"), "`\"`"),
        ("a block comment", before("/* x */"), "`/*`"),
        (
            "a macro split by spaces",
            before("const N: usize = line ! ();"),
            "macro",
        ),
        (
            "a forbidden word in a comment",
            before("// it may append"),
            "`append`",
        ),
        (
            "a second open spelled with spaces",
            format!(
                "{text}\nfn more(n: &PipeName) {{ let _ = OpenOptions :: new () . open (n.path()); }}\n"
            ),
            "stands",
        ),
    ];
    for (case, changed, rule) in cases {
        assert_ne!(changed, text, "{case}: the change applies");
        let found = sec_04_pipe_client_text_findings(&changed);
        assert!(
            found.iter().any(|f| f.contains(rule)),
            "{case}: not refused by its rule ({rule}): {found:?}"
        );
    }
}

/// A test-module marker in the client file does not hide what follows it from the check: the
/// file is collected whole, and the marker is itself refused.
#[test]
fn sec_04_a_test_module_marker_in_the_pipe_client_hides_nothing() {
    let (_, text) = pipe_client();
    let hidden = format!(
        "{text}\n#[cfg(test)]\nmod hidden {{\n    fn f() {{ let _ = std::fs::File::create(\"x\"); }}\n}}\n"
    );
    let collected = production_text(PIPE_CLIENT, &hidden);
    assert_eq!(collected, hidden, "collected whole");
    let found = sec_04_findings(&[(PIPE_CLIENT.to_owned(), collected)]);
    assert!(
        found.iter().any(|f| f.contains("File::create")),
        "the hidden code is seen: {found:?}"
    );
    assert!(found.iter().any(|f| f.contains("`cfg`")), "{found:?}");
    // Every other file is still read up to its unit-test module, as before.
    assert_eq!(
        production_text("src/app/src/main.rs", "fn a() {}\n#[cfg(test)]\nmod t {}\n"),
        "fn a() {}\n"
    );
}

/// `OpenOptions` anywhere else is refused, the client's own text included under another path;
/// every other forbidden substring is still refused everywhere; and a second entry in the list
/// of exceptions is refused, whatever file it names.
#[test]
fn sec_04_the_source_check_refuses_open_options_in_any_other_file() {
    let (_, text) = pipe_client();
    let plain = "use std::fs::OpenOptions;\nfn f() { let _ = OpenOptions::new(); }\n";
    for path in [
        "src/adapters/mcp/src/pipe/server.rs",
        "src/adapters/mcp/src/pipe/client2.rs",
        "src/adapters/mcp/src/pipe/mod.rs",
        "src/app/src/attach.rs",
        "src/adapters/mcp/src/pipe/client.rs.bak",
        "src/adapters/mcp/src/pipe/sub/client.rs",
    ] {
        for body in [&text, plain] {
            assert!(
                !sec_04_findings(&[(path.to_owned(), body.to_owned())]).is_empty(),
                "{path}"
            );
        }
        // The list widened to this file: the widening itself is refused.
        let widened = [(PIPE_CLIENT, "OpenOptions"), (path, "OpenOptions")];
        let found = sec_04_findings_with(&[(path.to_owned(), plain.to_owned())], &widened);
        assert!(
            found.iter().any(|f| f.contains("one exception")),
            "{path}: {found:?}"
        );
    }
    let swapped = [("src/adapters/mcp/src/pipe/server.rs", "OpenOptions")];
    assert_ne!(sec_04_findings_with(&[], &swapped), Vec::<String>::new());
    let other_needle = [(PIPE_CLIENT, "Command::new")];
    assert_ne!(
        sec_04_findings_with(&[], &other_needle),
        Vec::<String>::new()
    );
    for needle in SEC_04_FORBIDDEN {
        let line = format!("fn f() {{ let _ = \"{needle}\"; }}\n");
        for path in ["src/app/src/main.rs", PIPE_CLIENT] {
            let body = if path == PIPE_CLIENT {
                format!("{text}\n{line}")
            } else {
                line.clone()
            };
            assert!(
                !sec_04_findings(&[(path.to_owned(), body)]).is_empty(),
                "{needle} in {path}"
            );
        }
    }
}

/// ADR-0043, decision 12, for every open of the pipe: no production source of the product names
/// the pipe crate's own ways of connecting, which set no quality of service, so the
/// identification-level client is the only way in; and the server's wake-up at shutdown goes
/// through that client.
#[test]
fn sec_04_the_pipe_is_opened_only_through_the_identification_level_client() {
    const CONNECTING: [&str; 6] = [
        "connect_by_path",
        "ConnectWaitMode",
        "local_socket",
        "ConnectOptions",
        "WaitNamedPipe",
        "block_for_server",
    ];
    let sources = production_sources();
    let mut found = Vec::new();
    for (path, text) in &sources {
        for needle in CONNECTING {
            for line in code_lines_with(text, needle) {
                found.push(format!("{path}: {line}"));
            }
        }
    }
    assert!(found.is_empty(), "{found:#?}");
    let server = sources
        .iter()
        .find(|(p, _)| p == "src/adapters/mcp/src/pipe/server.rs")
        .map(|(_, t)| t.as_str())
        .expect("the pipe server is scanned");
    assert_eq!(
        code_lines_with(server, "super::connect(").len(),
        1,
        "the wake-up goes through the production client"
    );
    let module = read("src/adapters/mcp/src/pipe/mod.rs");
    assert_eq!(
        code_lines_with(&module, "client::open(").len(),
        1,
        "the production client opens through the pinned file, once"
    );
}

/// The broker's named pipe (ADR-0043, proposed) is not in the default build: the feature
/// `broker-pipe` is off by default, its crates (the adapter's two, the executable's one) are
/// optional and Windows only, pinned exactly (the pipe crate with its default features off), no
/// other crate turns the feature on, and the `windows` job of CI builds, lints and tests it.
#[test]
fn it_33_the_broker_pipe_feature_is_off_by_default_and_its_crates_are_windows_only() {
    let manifest: toml::Value = toml::from_str(&read("src/adapters/mcp/Cargo.toml")).unwrap();
    let features = manifest["features"].as_table().expect("features");
    assert_eq!(features["default"], toml::Value::Array(Vec::new()));
    assert_eq!(
        features["broker-pipe"],
        toml::Value::Array(vec!["dep:interprocess".into(), "dep:widestring".into()])
    );
    let plain = dependencies("src/adapters/mcp/Cargo.toml");
    assert!(!plain.contains("interprocess") && !plain.contains("widestring"));
    let windows = manifest["target"]["cfg(windows)"]["dependencies"]
        .as_table()
        .expect("Windows dependencies");
    for name in ["interprocess", "widestring"] {
        assert_eq!(windows[name]["optional"].as_bool(), Some(true), "{name}");
    }
    let workspace: toml::Value = toml::from_str(&read("Cargo.toml")).unwrap();
    let pinned = &workspace["workspace"]["dependencies"];
    assert_eq!(pinned["interprocess"]["version"].as_str(), Some("=2.4.9"));
    assert_eq!(
        pinned["interprocess"]["default-features"].as_bool(),
        Some(false)
    );
    assert_eq!(pinned["widestring"].as_str(), Some("=1.2.1"));
    // The executable turns on the adapter's feature with its own, also off by default, and
    // nothing else (T3: the switch and `attach`); no other crate mentions it.
    let app: toml::Value = toml::from_str(&read("src/app/Cargo.toml")).unwrap();
    let app_features = app["features"].as_table().expect("features");
    assert_eq!(app_features["default"], toml::Value::Array(Vec::new()));
    assert_eq!(
        app_features["broker-pipe"],
        toml::Value::Array(vec![
            "ommatix-adapter-mcp/broker-pipe".into(),
            "dep:winapi-util".into()
        ])
    );
    // Its one crate of its own (D57: the kind of an opened handle, so that the operator's grants
    // and ticket files are read only from a disk file): optional, Windows only, pinned, and in
    // no plain dependency table.
    assert!(!dependencies("src/app/Cargo.toml").contains("winapi-util"));
    assert_eq!(
        app["target"]["cfg(windows)"]["dependencies"]["winapi-util"]["optional"].as_bool(),
        Some(true)
    );
    assert_eq!(pinned["winapi-util"].as_str(), Some("=0.1.11"));
    assert!(
        app_features
            .iter()
            .filter(|(name, _)| *name != "broker-pipe")
            .all(|(_, enabled)| !enabled.to_string().contains("broker-pipe")),
        "only the feature of that name turns it on"
    );
    for other in [
        "src/acceptance/Cargo.toml",
        "src/adapters/accessibility/Cargo.toml",
        "src/adapters/capture/Cargo.toml",
        "src/adapters/input/Cargo.toml",
        "src/adapters/sim/Cargo.toml",
        "src/adapters/vision/Cargo.toml",
    ] {
        assert!(!read(other).contains("broker-pipe"), "{other}");
    }
    let ci = read(".github/workflows/ci.yml");
    for step in [
        "cargo build -p ommatix-adapter-mcp --features broker-pipe",
        "cargo clippy -p ommatix-adapter-mcp --features broker-pipe --all-targets -- -D warnings",
        "cargo test -p ommatix-adapter-mcp --features broker-pipe",
        "cargo clippy -p ommatix --features broker-pipe --all-targets -- -D warnings",
        "cargo test -p ommatix --features broker-pipe",
    ] {
        assert!(ci.contains(step), "{step}");
    }
}

#[test]
fn sec_04_only_the_known_places_print_and_stdout_belongs_to_the_demo_and_the_protocol() {
    // `print!`/`println!` only in the demo printer (the workspace lint denies it elsewhere).
    // `eprint!`/`eprintln!` only in the composition root, the dry-run actuator and the stop
    // notice; the first two print the engine's own sentences and counts.
    let stderr_allowed = [
        "src/app/src/main.rs",
        "src/app/src/demo.rs",
        "src/app/src/policy.rs",
        "src/adapters/input/src/dry_run.rs",
    ];
    let mut stdout_users = BTreeSet::new();
    let mut stderr_users = BTreeSet::new();
    for (path, text) in production_sources() {
        let code: Vec<&str> = text
            .lines()
            .map(str::trim)
            .filter(|l| !l.starts_with("//"))
            .collect();
        if code
            .iter()
            .any(|l| (l.contains("println!(") || l.contains("print!(")) && !l.contains("eprint"))
        {
            stdout_users.insert(path.clone());
        }
        if code.iter().any(|l| l.contains("eprint")) {
            stderr_users.insert(path);
        }
    }
    assert_eq!(
        stdout_users.iter().map(String::as_str).collect::<Vec<_>>(),
        ["src/app/src/demo.rs"]
    );
    let unexpected: Vec<_> = stderr_users
        .iter()
        .filter(|p| !stderr_allowed.contains(&p.as_str()))
        .collect();
    assert!(unexpected.is_empty(), "{unexpected:?}");
}

/// The package names of a Cargo.lock.
fn locked_packages(relative: &str) -> BTreeSet<String> {
    read(relative)
        .lines()
        .filter_map(|l| l.strip_prefix("name = \""))
        .map(|l| l.trim_end_matches('"').to_owned())
        .collect()
}

/// SEC-04: nothing in the dependency graph speaks HTTP, TLS or WebSockets, so nothing the
/// engine links could send a frame anywhere even by mistake. The operator's tools
/// (`tools/s4`) are separate crates with their own lockfiles and are checked too.
#[test]
fn sec_04_no_crate_in_any_lockfile_speaks_the_network() {
    let network = [
        "reqwest",
        "hyper",
        "ureq",
        "curl",
        "isahc",
        "surf",
        "attohttpc",
        "tungstenite",
        "tokio-tungstenite",
        "h2",
        "native-tls",
        "openssl",
        "rustls",
        "socket2",
        "mio",
        "tonic",
        "axum",
        "warp",
        "actix-web",
        "tiny_http",
        "rouille",
    ];
    for lock in [
        "Cargo.lock",
        "tools/s4/testapp/Cargo.lock",
        "tools/s4/testeditor/Cargo.lock",
    ] {
        let packages = locked_packages(lock);
        assert!(packages.len() > 10, "{lock}");
        let found: Vec<_> = network.iter().filter(|n| packages.contains(**n)).collect();
        assert!(found.is_empty(), "{lock}: {found:?}");
    }
}

/// The names under `[dependencies]` of a crate's manifest.
fn dependencies(relative: &str) -> BTreeSet<String> {
    let manifest: toml::Value = toml::from_str(&read(relative)).unwrap();
    manifest
        .get("dependencies")
        .and_then(toml::Value::as_table)
        .map(|t| t.keys().cloned().collect())
        .unwrap_or_default()
}

/// AGENTS.md §3, as the dependency table: the domain has no I/O and no serialisation (it
/// cannot serialise a frame), the application sees only the domain, an adapter never sees
/// another adapter, and the acceptance crate is never linked into the binary.
#[test]
fn sec_04_and_doc_01_crate_dependencies_follow_the_hexagon() {
    let domain = dependencies("src/domain/Cargo.toml");
    assert!(
        domain.is_subset(&BTreeSet::from([
            "rstar".to_owned(),
            "thiserror".to_owned(),
            "unicode-normalization".to_owned()
        ])),
        "{domain:?}"
    );
    let application = dependencies("src/application/Cargo.toml");
    assert!(
        application.is_subset(&BTreeSet::from([
            "ommatix-domain".to_owned(),
            "thiserror".to_owned()
        ])),
        "{application:?}"
    );
    let adapters = [
        ("accessibility", "ommatix-adapter-accessibility"),
        ("capture", "ommatix-adapter-capture"),
        ("vision", "ommatix-adapter-vision"),
        ("input", "ommatix-adapter-input"),
        ("mcp", "ommatix-adapter-mcp"),
        ("sim", "ommatix-adapter-sim"),
    ];
    for (dir, name) in adapters {
        let deps = dependencies(&format!("src/adapters/{dir}/Cargo.toml"));
        let other_adapters: Vec<_> = deps
            .iter()
            .filter(|d| d.starts_with("ommatix-adapter-") && d.as_str() != name)
            .collect();
        assert!(
            other_adapters.is_empty(),
            "{name} depends on {other_adapters:?}"
        );
        assert!(
            !deps.contains("ommatix"),
            "{name} depends on the composition root"
        );
    }
    assert!(dependencies("src/acceptance/Cargo.toml").is_empty());
    // The binary is the only place where adapters meet.
    let app = dependencies("src/app/Cargo.toml");
    assert!(app.contains("ommatix-adapter-mcp") && app.contains("ommatix-adapter-vision"));
}

// ---- REL-01 ----

fn cargo_metadata() -> Value {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let output = std::process::Command::new(cargo)
        .args(["metadata", "--locked", "--offline", "--format-version", "1"])
        .current_dir(root())
        .output()
        .expect("cargo runs");
    assert!(
        output.status.success(),
        "{}",
        metadata_failure(&String::from_utf8_lossy(&output.stderr))
    );
    serde_json::from_slice(&output.stdout).expect("cargo metadata prints JSON")
}

/// The message for a failed `cargo metadata --locked --offline`. `cargo metadata` resolves the
/// crates of every target in Cargo.lock, while a build downloads only the host's: on a machine
/// that has only built, the missing crates make the offline run fail. That case names the fix
/// (`cargo fetch --locked`); the test never fetches by itself and never passes without
/// resolving.
fn metadata_failure(stderr: &str) -> String {
    let offline_download_refused =
        stderr.contains("failed to download") && stderr.contains("--offline was specified");
    if offline_download_refused {
        format!(
            "cargo metadata --locked --offline needs the crates of every target in Cargo.lock, \
             and this machine has only the ones its builds downloaded. Run `cargo fetch --locked` \
             once (it needs the network) and run the tests again. Cargo said: {}",
            stderr.trim()
        )
    } else {
        format!("cargo metadata --locked: {stderr}")
    }
}

/// Regression for the clean-machine failure (REL-01, session A): the offline refusal turns into
/// an actionable message, and any other failure keeps cargo's own text.
#[test]
fn rel_01_an_offline_metadata_failure_names_cargo_fetch() {
    let refused = "error: failed to download `android_system_properties v0.1.6`

Caused by:
  attempting to make an HTTP request, but --offline was specified
";
    let message = metadata_failure(refused);
    assert!(message.contains("cargo fetch --locked"), "{message}");
    assert!(message.contains("android_system_properties"), "{message}");
    assert!(
        !message.contains("  and"),
        "stray spaces in the message: {message}"
    );
    let other = "error: the lock file needs to be updated but --locked was passed";
    let message = metadata_failure(other);
    assert!(!message.contains("cargo fetch"), "{message}");
    assert!(message.contains(other), "{message}");
}

/// REL-01: Cargo.lock is committed (not ignored) and current: the workspace resolves from
/// it without changing it, offline. The two test programs of S4 carry their own.
#[test]
fn rel_01_the_lockfiles_are_committed_and_current() {
    for lock in [
        "Cargo.lock",
        "tools/s4/testapp/Cargo.lock",
        "tools/s4/testeditor/Cargo.lock",
    ] {
        assert!(root().join(lock).is_file(), "{lock} is missing");
    }
    let ignored: Vec<String> = read(".gitignore")
        .lines()
        .map(|l| l.trim().trim_start_matches('/').to_owned())
        .filter(|l| l == "Cargo.lock" || l == "**/Cargo.lock" || l == "*.lock")
        .collect();
    assert!(ignored.is_empty(), "the lockfile is ignored: {ignored:?}");
    let before = read("Cargo.lock");
    let metadata = cargo_metadata();
    assert_eq!(before, read("Cargo.lock"), "resolving changed Cargo.lock");
    let packages = metadata["packages"].as_array().unwrap();
    assert!(packages.len() > 100, "{} packages", packages.len());
}

fn version_of(text: &str) -> (u32, u32, u32) {
    let mut parts = text.split('.').map(|p| p.parse::<u32>().expect("a number"));
    (
        parts.next().unwrap(),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
    )
}

/// REL-01: the toolchain is one release, with the components the checks need, and not
/// older than the minimum the workspace declares.
#[test]
fn rel_01_the_toolchain_is_pinned_to_one_release() {
    let toolchain: toml::Value = toml::from_str(&read("rust-toolchain.toml")).unwrap();
    let channel = toolchain["toolchain"]["channel"].as_str().unwrap();
    assert!(
        channel.split('.').count() == 3 && channel.split('.').all(|p| p.parse::<u32>().is_ok()),
        "the channel must be a release like 1.99.0, not {channel:?}"
    );
    let components: BTreeSet<&str> = toolchain["toolchain"]["components"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(toml::Value::as_str)
        .collect();
    assert!(components.contains("rustfmt") && components.contains("clippy"));
    let workspace: toml::Value = toml::from_str(&read("Cargo.toml")).unwrap();
    let minimum = workspace["workspace"]["package"]["rust-version"]
        .as_str()
        .unwrap();
    assert!(
        version_of(channel) >= version_of(minimum),
        "{channel} < {minimum}"
    );
    // The CI installs the very release the file pins, in every job that builds.
    let ci = read(".github/workflows/ci.yml");
    let installed: Vec<&str> = ci
        .lines()
        .filter_map(|l| l.trim().strip_prefix("toolchain:"))
        .map(str::trim)
        .collect();
    assert!(!installed.is_empty(), "no CI job installs a toolchain");
    assert!(
        installed.iter().all(|v| *v == channel),
        "CI installs {installed:?}, the file pins {channel}"
    );
    assert!(
        !ci.contains("rust-toolchain@stable"),
        "a CI job builds with whatever stable is"
    );
}

/// REL-01: the Python of the checks is pinned to exact versions.
#[test]
fn rel_01_the_python_checks_are_pinned() {
    let requirements = read("docs/thesis/requirements-validacion.txt");
    let pins: Vec<&str> = requirements
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect();
    assert_ne!(pins.len(), 0);
    for pin in pins {
        assert!(pin.contains("=="), "{pin} is not an exact pin");
    }
}

/// Every `key = "<64 hex>"` of a configuration whose key ends in `_sha256`.
fn pinned_digests(config: &str) -> Vec<(String, String)> {
    config
        .lines()
        .map(str::trim)
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| {
            let (key, value) = l.split_once('=')?;
            let key = key.trim();
            let value = value.trim().trim_matches('"');
            (key.ends_with("_sha256") && value.len() == 64)
                .then(|| (key.to_owned(), value.to_owned()))
        })
        .collect()
}

fn sha256_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    Sha256::digest(bytes)
        .iter()
        .fold(String::new(), |mut hex, b| {
            let _ = write!(hex, "{b:02x}");
            hex
        })
}

/// REL-01: every digest the operator configurations of the spike pin (the manifests, the
/// ONNX Runtime and DirectML libraries) is in the S0 report with its origin and licence,
/// and every pinned manifest is the manifest this repository ships, byte for byte.
#[test]
fn rel_01_every_pinned_digest_is_listed_with_its_provenance() {
    let report = read("docs/thesis/S0_RESULTADOS.md");
    let manifests: BTreeMap<String, String> = files("docs/thesis/plantillas", &["json"], &[])
        .into_iter()
        .filter(|(name, _)| name.contains("model_manifest"))
        .map(|(name, path)| (sha256_hex(&std::fs::read(path).unwrap()), name))
        .collect();
    let configs = files("tools/s0", &["toml"], &[]);
    assert!(configs.len() >= 3, "{} configurations", configs.len());
    let mut pinned = 0;
    for (name, path) in configs {
        for (key, digest) in pinned_digests(&std::fs::read_to_string(path).unwrap()) {
            pinned += 1;
            assert!(
                report.contains(&digest),
                "{name}: {key} = {digest} is not in S0_RESULTADOS.md"
            );
            if key == "detector_manifest_sha256" {
                assert!(
                    manifests.contains_key(&digest),
                    "{name}: {digest} is not the digest of a shipped manifest ({:?})",
                    manifests.values().collect::<Vec<_>>()
                );
            }
        }
    }
    assert!(pinned >= 8, "{pinned} pins checked");
    // The weights the shipped manifests name are the digests the report lists.
    for name in manifests.values() {
        let manifest: Value = serde_json::from_str(&read(name)).unwrap();
        if manifest["status"] != "SELECCIONADO" {
            continue;
        }
        for artifact in manifest["artifacts"].as_array().unwrap() {
            if artifact["role"] == "detector" {
                let digest = artifact["sha256"].as_str().unwrap();
                assert!(
                    report.contains(digest),
                    "{name}: weights {digest} are not in the report"
                );
            }
        }
    }
}

/// REL-01: the hardware and software the measurements ran on are recorded in the form the
/// dossier asks (chapter 03 §3.6): nothing left null.
#[test]
fn rel_01_the_hardware_of_the_measurements_is_recorded() {
    let profile: Value =
        serde_json::from_str(&read("docs/thesis/plantillas/hardware_profile.s0.json")).unwrap();
    assert_eq!(profile["status"], "MEDIDO_S0");
    for (key, value) in profile.as_object().unwrap() {
        assert!(!value.is_null(), "{key} is not recorded");
    }
    for key in [
        "os_build",
        "cpu_model",
        "ram_gib",
        "gpu_model",
        "vram_gib",
        "driver",
        "power_plan",
    ] {
        assert!(profile.get(key).is_some(), "{key}");
    }
    // The template stays a template: nothing measured is invented in it.
    let template: Value =
        serde_json::from_str(&read("docs/thesis/plantillas/hardware_profile.json")).unwrap();
    assert_eq!(template["status"], "PENDIENTE_S0");
}

/// REL-01: no dependency is without a licence and none is under a licence that the MIT
/// licence of the weights and the project's own terms would not carry (GPL family without
/// the library exception). The distinct licence expressions are listed in
/// `docs/thesis/S4_REPRODUCIBILIDAD.md`.
#[test]
fn rel_01_every_dependency_has_a_licence_and_none_is_copyleft() {
    let metadata = cargo_metadata();
    let mut expressions = BTreeSet::new();
    let mut without = Vec::new();
    for package in metadata["packages"].as_array().unwrap() {
        let name = package["name"].as_str().unwrap();
        if name.starts_with("ommatix") {
            continue;
        }
        match package["license"].as_str() {
            Some(licence) => {
                expressions.insert(licence.to_owned());
            }
            None if package["license_file"].is_string() => {}
            None => without.push(name.to_owned()),
        }
    }
    assert!(without.is_empty(), "no licence: {without:?}");
    let copyleft: Vec<_> = expressions
        .iter()
        .filter(|e| e.contains("GPL") && !e.contains("LGPL"))
        .collect();
    assert!(copyleft.is_empty(), "{copyleft:?}");
    let listed = read("docs/thesis/S4_REPRODUCIBILIDAD.md");
    let unlisted: Vec<_> = expressions
        .iter()
        .filter(|e| !listed.contains(e.as_str()))
        .collect();
    assert!(
        unlisted.is_empty(),
        "licences missing from S4_REPRODUCIBILIDAD.md: {unlisted:#?}"
    );
}

/// REL-01: the repository declares its own licences where a reader and the build look for them.
/// Every manifest of the product inherits or names `MIT OR Apache-2.0`, the two test
/// applications name it too, the licence texts sit at the root, both READMEs state the terms,
/// and the reproducibility report lists the third-party components that are never committed.
#[test]
fn rel_01_the_repository_declares_its_licences() {
    for (name, _) in files("src", &["toml"], &[]) {
        if name.ends_with("Cargo.toml") {
            let text = read(&name);
            assert!(
                text.contains("license.workspace = true")
                    || text.contains("license = \"MIT OR Apache-2.0\""),
                "{name} neither inherits nor declares the licence"
            );
        }
    }
    for manifest in [
        "Cargo.toml",
        "tools/s4/testapp/Cargo.toml",
        "tools/s4/testeditor/Cargo.toml",
    ] {
        let text = read(manifest);
        assert!(
            text.contains("license = \"MIT OR Apache-2.0\""),
            "{manifest} does not declare MIT OR Apache-2.0"
        );
        assert!(
            !text.contains("UNLICENSED"),
            "{manifest} still says UNLICENSED"
        );
    }
    for file in ["LICENSE-MIT", "LICENSE-APACHE", "LICENSE-DOCS"] {
        assert!(root().join(file).is_file(), "{file} is missing at the root");
    }
    assert!(read("LICENSE-MIT").contains("Copyright (c) 2026 Juan Carlos Andrade Unigarro"));
    assert!(read("LICENSE-DOCS").contains("Creative Commons Attribution 4.0 International"));
    for readme in ["README.md", "README.es.md"] {
        let text = read(readme);
        assert!(
            text.contains("LICENSE-MIT") && text.contains("LICENSE-DOCS"),
            "{readme} does not state the licences"
        );
    }
    let report = read("docs/thesis/S4_REPRODUCIBILIDAD.md");
    for component in ["icon_detect_v3", "ONNX Runtime", "DirectML.dll"] {
        assert!(
            report.contains(component),
            "{component} is not listed in S4_REPRODUCIBILIDAD.md"
        );
    }
}

/// Asserts that every repository path a document names in code spans exists, and returns how
/// many it checked. A span is a path if it has a `/`, no space, `<` or `%`, and a file
/// extension the repository uses.
fn assert_paths_exist(guide: &str) -> usize {
    let mut paths = 0;
    for part in guide.split('`').skip(1).step_by(2) {
        let looks_like_a_path = part.contains('/')
            && !part.contains(' ')
            && !part.contains('<')
            && !part.contains('%')
            && !part.starts_with("http")
            && part.rsplit_once('.').is_some_and(|(_, ext)| {
                [
                    "md", "rs", "py", "json", "toml", "csv", "lock", "yml", "txt", "feature",
                ]
                .contains(&ext)
            });
        if looks_like_a_path {
            paths += 1;
            let relative = part.trim_start_matches("./");
            assert!(
                root().join(relative).exists()
                    || root().join("docs/thesis").join(relative).exists(),
                "{part} does not exist"
            );
        }
    }
    paths
}

/// REL-01: the reproduction guide names files that exist, and the commands it gives are
/// the ones the repository defines.
#[test]
fn rel_01_the_reproduction_guide_points_at_files_that_exist() {
    let guide = read("docs/thesis/S4_REPRODUCIBILIDAD.md");
    let paths = assert_paths_exist(&guide);
    assert!(paths >= 10, "{paths} paths checked");
    for command in [
        "cargo test --workspace",
        "cargo clippy --workspace --all-targets -- -D warnings",
        "python referencia_ejecutable/run_tests.py",
        "python validar_paquete.py",
        "core_latency",
        "tools/repro/environment.py",
    ] {
        assert!(
            guide.contains(command),
            "the guide does not give {command:?}"
        );
    }
}

/// REL-01: the install and rollback guide and the document of the pending supervised
/// sessions name only repository paths that exist, and give the steps the Definition of
/// Done asks for: build, verify, connect a client, roll back and check that nothing is
/// left. The options, features and digests they cite are checked by
/// `tools/repro/test_install_guide.py`.
#[test]
fn rel_01_the_install_guide_points_at_files_that_exist() {
    let install = read("docs/thesis/S4_INSTALACION_Y_REVERSION.md");
    let sessions = read("docs/thesis/S4_SESIONES_PENDIENTES.md");
    for (name, text, at_least) in [("install", &install, 5), ("sessions", &sessions, 1)] {
        let paths = assert_paths_exist(text);
        assert!(paths >= at_least, "{name}: {paths} paths checked");
    }
    for step in [
        "cargo build --release --locked",
        "tools/repro/environment.py",
        "--operator-dir",
        "git worktree add",
        "Remove-Item -Recurse",
        "## 8. Reversión",
        "mcpServers",
        "rel_01_the_install_guide_points_at_files_that_exist",
    ] {
        assert!(install.contains(step), "the install guide lacks {step:?}");
    }
    for tool in ["tools/perf/soak.py", "tools/perf/dpi_probe.py"] {
        assert!(
            sessions.contains(tool),
            "the sessions document lacks {tool}"
        );
        assert!(root().join(tool).is_file(), "{tool} is missing");
    }
}

// ---- DOC-01 ----

/// The statuses the matrices use. A new one is a deliberate edit of this list and of the
/// validator, with its entry in the changelog.
const PLAN_STATUSES: &[&str] = &[
    "IMPLEMENTADO_EN_RUST_S1",
    "IMPLEMENTADO_EN_RUST_S2",
    "IMPLEMENTADO_EN_RUST_S4",
    "IMPLEMENTADO_EN_RUST_EXPERIMENTAL",
    "EJECUTADO_SUPERVISADO",
    "EJECUTADO_SUPERVISADO_PARCIAL",
    "EJECUTADO_PARCIAL_SPIKE_S0",
    "PENDIENTE_PRODUCTO",
];
const SCENARIO_STATUSES: &[&str] = &[
    "EJECUTADO_SOBRE_NUCLEO_S1",
    "EJECUTADO_SOBRE_NUCLEO_S2",
    "EJECUTADO_SOBRE_CONTRATO_S2",
    "EJECUTADO_SOBRE_CONTRATO_S3_DOBLE",
    "EJECUTADO_SOBRE_NUCLEO_EXPERIMENTAL",
];
/// The statuses of the requirements. `ACEPTADO_POR_ALCANCE` (ADR-0029) marks a requirement the
/// owner accepted by an explicit scope change (chapter 06 §6.7): it is not met, and its
/// evidence cites the note that accepts it.
const REQUIREMENT_STATUSES: &[&str] = &[
    "PENDIENTE_IMPLEMENTACION_O_VALIDACION",
    "ACEPTADO_POR_ALCANCE",
];
const SCOPE_ACCEPTED: &str = "ACEPTADO_POR_ALCANCE";

fn rust_sources() -> String {
    files("src", &["rs"], &[])
        .into_iter()
        .map(|(_, path)| std::fs::read_to_string(path).unwrap())
        .collect::<Vec<_>>()
        .join("\n")
}

/// DOC-01: a Rust test accredits a planned test only when it carries its identifier
/// (AGENTS.md §4). Every planned test the matrix marks implemented in Rust has one.
#[test]
fn doc_01_every_test_marked_implemented_in_rust_has_a_rust_test_that_carries_its_id() {
    let sources = rust_sources();
    let mut missing = Vec::new();
    let mut implemented = 0;
    for row in csv("docs/thesis/matrices/plan_pruebas.csv") {
        if !row["estado_aceptacion_producto"].starts_with("IMPLEMENTADO_EN_RUST") {
            continue;
        }
        implemented += 1;
        let prefix = format!("fn {}_", row["id"].to_lowercase().replace('-', "_"));
        if !sources.contains(&prefix) {
            missing.push(row["id"].clone());
        }
    }
    assert!(implemented >= 50, "{implemented} rows");
    assert!(
        missing.is_empty(),
        "no Rust test carries the ID of {missing:?}"
    );
}

/// DOC-01: the other way round: a test function named like a planned test (`ut_07_…`,
/// `sec_03_…`) names one the matrix has.
#[test]
fn doc_01_every_rust_test_named_after_a_planned_test_names_one_that_exists() {
    let planned: BTreeSet<String> = csv("docs/thesis/matrices/plan_pruebas.csv")
        .into_iter()
        .map(|r| r["id"].clone())
        .collect();
    let mut unknown = BTreeSet::new();
    let mut named = 0;
    for token in rust_sources().split("fn ").skip(1) {
        let name: String = token
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        let mut parts = name.split('_');
        let (Some(prefix), Some(number)) = (parts.next(), parts.next()) else {
            continue;
        };
        let known_prefix = ["ut", "it", "ct", "sec", "perf", "rel", "doc", "ev"].contains(&prefix);
        if known_prefix && number.len() == 2 && number.chars().all(|c| c.is_ascii_digit()) {
            named += 1;
            let id = format!("{}-{number}", prefix.to_uppercase());
            if !planned.contains(&id) {
                unknown.insert(id);
            }
        }
    }
    assert!(named > 100, "{named} tests named after a planned test");
    assert!(
        unknown.is_empty(),
        "tests named after planned tests the matrix lacks: {unknown:?}"
    );
}

/// DOC-01: the scenarios the acceptance suite has step definitions for are the scenarios
/// the matrix says were executed, and the matrix lists every scenario of the feature files.
#[test]
fn doc_01_the_scenario_matrix_and_the_acceptance_suite_agree() {
    let suite = read("src/acceptance/tests/thesis.rs");
    let start = suite
        .find("const IMPLEMENTED")
        .expect("the list of implemented scenarios");
    let block = &suite[start..start + suite[start..].find("];").unwrap()];
    let implemented: BTreeSet<String> = block
        .split('"')
        .skip(1)
        .step_by(2)
        .map(str::to_owned)
        .collect();
    let rows = csv("docs/thesis/matrices/gherkin_trazabilidad.csv");
    let executed: BTreeSet<String> = rows
        .iter()
        .filter(|r| r["status"].starts_with("EJECUTADO"))
        .map(|r| r["scenario"].clone())
        .collect();
    assert_eq!(implemented, executed);
    for row in &rows {
        assert!(
            SCENARIO_STATUSES.contains(&row["status"].as_str()),
            "{row:?}"
        );
    }
    let mut in_features = BTreeSet::new();
    for (_, path) in files("docs/thesis/features", &["feature"], &[]) {
        for line in std::fs::read_to_string(path).unwrap().lines() {
            if let Some(rest) = line.trim().strip_prefix("Escenario: ") {
                in_features.insert(rest.split_whitespace().next().unwrap().to_owned());
            }
        }
    }
    let in_matrix: BTreeSet<String> = rows.iter().map(|r| r["scenario"].clone()).collect();
    assert_eq!(in_features, in_matrix);
}

/// DOC-01: every status in the plan is from the vocabulary of the matrices; a status the
/// vocabulary lacks is a decision, not a typo.
#[test]
fn doc_01_every_status_is_from_the_vocabulary_of_the_matrices() {
    for row in csv("docs/thesis/matrices/plan_pruebas.csv") {
        assert!(
            PLAN_STATUSES.contains(&row["estado_aceptacion_producto"].as_str()),
            "{}: {}",
            row["id"],
            row["estado_aceptacion_producto"]
        );
    }
    for row in csv("docs/thesis/matrices/requisitos_trazabilidad.csv") {
        assert!(
            REQUIREMENT_STATUSES.contains(&row["estado_producto"].as_str()),
            "{}: {}",
            row["id"],
            row["estado_producto"]
        );
    }
}

/// The scope note a requirement accepted by a scope change cites (ADR-0029): the scope block
/// of chapter 06 (§6.7), or a CHANGELOG entry written `CHANGELOG 1.0.N` that exists. Returns
/// the problem with the row, if it has one. A row with any other status needs no note.
fn scope_note_problem(
    row: &BTreeMap<String, String>,
    scope_block: &str,
    changelog: &str,
) -> Option<String> {
    if row["estado_producto"] != SCOPE_ACCEPTED {
        return None;
    }
    let evidence = &row["evidencia"];
    let cites_block = evidence.contains("docs/thesis/06_PLAN_INTEGRACION_DOD_Y_ROADMAP.md")
        && evidence.contains("§6.7")
        && scope_block.contains("\n## 6.7 ");
    let cites_entry = cited_changelog_versions(evidence)
        .iter()
        .any(|version| changelog.contains(&format!("\n## {version} ")));
    (!cites_block && !cites_entry).then(|| {
        format!(
            "{} is accepted by scope but its evidence cites no scope note: {evidence}",
            row["id"]
        )
    })
}

/// The versions a text cites as `CHANGELOG 1.0.N`.
fn cited_changelog_versions(text: &str) -> Vec<String> {
    text.split("CHANGELOG ")
        .skip(1)
        .map(|rest| {
            rest.chars()
                .take_while(|c| c.is_ascii_digit() || *c == '.')
                .collect::<String>()
                .trim_end_matches('.')
                .to_owned()
        })
        .filter(|version| !version.is_empty())
        .collect()
}

/// DOC-01 (ADR-0029): every requirement the owner accepted by a scope change cites its scope
/// note, and the requirements that carry the status are the ones the owner named.
#[test]
fn doc_01_a_requirement_accepted_by_scope_cites_its_scope_note() {
    let scope_block = read("docs/thesis/06_PLAN_INTEGRACION_DOD_Y_ROADMAP.md");
    let changelog = read("docs/thesis/CHANGELOG.md");
    let rows = csv("docs/thesis/matrices/requisitos_trazabilidad.csv");
    for row in &rows {
        assert_eq!(scope_note_problem(row, &scope_block, &changelog), None);
    }
    let accepted: BTreeSet<String> = rows
        .iter()
        .filter(|row| row["estado_producto"] == SCOPE_ACCEPTED)
        .map(|row| row["id"].clone())
        .collect();
    let named =
        BTreeSet::from(["RNF-02", "RNF-03", "RNF-05", "RNF-06", "RNF-07"].map(str::to_owned));
    assert_eq!(accepted, named);
}

/// DOC-01 (ADR-0029): the rule refuses an acceptance with no note, or with a note that does
/// not resolve, and leaves the other statuses alone.
#[test]
fn doc_01_the_scope_rule_refuses_an_acceptance_without_a_note() {
    let scope_block = read("docs/thesis/06_PLAN_INTEGRACION_DOD_Y_ROADMAP.md");
    let changelog = read("docs/thesis/CHANGELOG.md");
    let row = |status: &str, evidence: &str| {
        BTreeMap::from([
            ("id".to_owned(), "RNF-99".to_owned()),
            ("estado_producto".to_owned(), status.to_owned()),
            ("evidencia".to_owned(), evidence.to_owned()),
        ])
    };
    let refused = [
        "EV-99 sin ejecutar; fuera del MVP",
        "fuera del MVP (docs/adr/0023-licence-and-reduced-mvp-scope.md, apartado c)",
        "aceptado por cambio de alcance: CHANGELOG 1.0.999",
        "aceptado por cambio de alcance: docs/thesis/06_PLAN_INTEGRACION_DOD_Y_ROADMAP.md (c)",
    ];
    for evidence in refused {
        assert!(
            scope_note_problem(&row(SCOPE_ACCEPTED, evidence), &scope_block, &changelog).is_some(),
            "accepted without a note: {evidence}"
        );
    }
    let accepted = [
        "aceptado por cambio de alcance: docs/thesis/06_PLAN_INTEGRACION_DOD_Y_ROADMAP.md §6.7 (c)",
        "aceptado por cambio de alcance; CHANGELOG 1.0.60",
    ];
    for evidence in accepted {
        assert_eq!(
            scope_note_problem(&row(SCOPE_ACCEPTED, evidence), &scope_block, &changelog),
            None,
            "{evidence}"
        );
    }
    let pending = row(
        "PENDIENTE_IMPLEMENTACION_O_VALIDACION",
        "EV-99 sin ejecutar",
    );
    assert_eq!(scope_note_problem(&pending, &scope_block, &changelog), None);
}

// ---- the perf tools read the wire names the engine really emits (box 7, C5) ----

/// The strings inside the parentheses of `NAME = ("a", "b", ...)` in a Python source; the tuple
/// may span several lines (up to the line that closes it), and `#` comments are left out.
fn python_string_tuple(source: &str, name: &str) -> Vec<String> {
    let start = source
        .lines()
        .position(|l| l.starts_with(&format!("{name} = (")))
        .unwrap_or_else(|| panic!("{name} is not defined"));
    let mut tuple = String::new();
    for line in source.lines().skip(start) {
        let code = line.split('#').next().unwrap_or_default();
        tuple.push_str(code);
        tuple.push('\n');
        if code.contains(')') {
            break;
        }
    }
    tuple
        .split('"')
        .skip(1)
        .step_by(2)
        .map(str::to_owned)
        .collect()
}

/// C5 of S0 §19.4 counts the observations whose plan record says `work = full`. A fake producer
/// and a fake consumer once agreed on `full_refresh`, a name the engine never emits. The names
/// the Python tools read are bound here to the real serializer: `WorkKind::as_str` as the MCP
/// adapter's `dto::plan_meta` copies it into `_meta`, under the adapter's own key.
#[test]
fn plan_work_names_in_the_perf_tools_are_the_wire_names() {
    use ommatix_adapter_mcp::{PLAN_META_KEY, dto};
    use ommatix_application::contract::{ObservationPlan, WorkKind};

    let wire = |work: WorkKind| {
        let meta = dto::plan_meta(&ObservationPlan {
            work,
            ..ObservationPlan::default()
        });
        meta["work"].as_str().expect("work is a string").to_owned()
    };
    let names = [WorkKind::Full, WorkKind::Regions, WorkKind::Idle].map(wire);
    assert_eq!(names, ["full", "regions", "idle"]);

    let common = read("tools/perf/perf_common.py");
    assert_eq!(python_string_tuple(&common, "PLAN_WORK_KINDS"), names);
    assert!(
        common.contains(&format!("PLAN_WORK_FULL = \"{}\"", wire(WorkKind::Full))),
        "PLAN_WORK_FULL is the wire name of a full refresh"
    );
    assert!(
        common.contains(&format!("PLAN_KEY = \"{PLAN_META_KEY}\"")),
        "the tools read the plan under the adapter's key"
    );
    // The consumer names no plan kind of its own.
    let soak = read("tools/perf/soak.py");
    for invented in ["\"full_refresh\"", "'full_refresh'", "\"nothing\""] {
        assert!(
            !soak.contains(invented),
            "soak.py spells a plan kind {invented}"
        );
    }
}

/// The keys of the `timings_meta` object in the order `dto.rs` writes them: the `"x_us":` lines of
/// that function's `json!` literal. `serde_json` keeps object keys sorted unless its
/// `preserve_order` feature is on (a dependency may switch it on), so the wire order cannot be read
/// back from the value; it is read from the source, and the value is checked against it as a set.
fn timings_meta_source_keys(dto_source: &str) -> Vec<String> {
    let start = dto_source
        .find("pub fn timings_meta(")
        .expect("dto.rs defines timings_meta");
    let body = &dto_source[start..];
    let body = &body[..body.find("\n}\n").expect("timings_meta ends")];
    body.lines()
        .filter_map(|l| l.trim().strip_prefix('"'))
        .filter_map(|l| l.split_once("\":"))
        .map(|(key, _)| key.to_owned())
        .collect()
}

/// The soak keeps the stage timings of its slow observations under closed names (box 7, S0
/// §19.6). They are the keys of the adapter's `timings_meta` without `_us`, so that a stage added
/// to or renamed in the engine cannot leave the tool silently dropping it, and a fake producer
/// and consumer cannot agree on a name the engine never emits.
#[test]
fn timing_stage_names_in_the_perf_tools_are_the_wire_names() {
    use ommatix_adapter_mcp::{ACCESSIBILITY_META_KEY, TIMINGS_META_KEY, dto};
    use ommatix_application::contract::StageTimings;

    let meta = dto::timings_meta(&StageTimings::default());
    let object = meta.as_object().expect("timings_meta is an object");
    let strip = |key: &str| {
        key.strip_suffix("_us")
            .unwrap_or_else(|| panic!("the wire key {key} ends in _us"))
            .to_owned()
    };

    // The serializer's keys, as a set, from the real value.
    let mut serialized: Vec<String> = object.keys().map(|k| strip(k)).collect();
    serialized.sort();

    // The wire order, from the serializer's source (the value may not keep it).
    let in_order: Vec<String> = timings_meta_source_keys(&read("src/adapters/mcp/src/dto.rs"))
        .iter()
        .map(|k| strip(k))
        .collect();
    let mut sorted_source = in_order.clone();
    sorted_source.sort();
    assert_eq!(
        sorted_source, serialized,
        "dto.rs's source keys are the serialized ones"
    );
    assert_eq!(in_order.len(), 10, "ten stage timings");

    let common = read("tools/perf/perf_common.py");
    assert_eq!(python_string_tuple(&common, "TIMING_STAGES"), in_order);
    assert!(
        common.contains(&format!("TIMINGS_KEY = \"{TIMINGS_META_KEY}\"")),
        "the tools read the timings under the adapter's key"
    );
    assert!(
        common.contains(&format!("ACCESSIBILITY_KEY = \"{ACCESSIBILITY_META_KEY}\"")),
        "the tools read the accessibility evidence under the adapter's key"
    );
    // The completeness flag the tool reads is the one the adapter writes.
    let complete = dto::accessibility_meta(true);
    assert_eq!(complete["complete"], true);
    assert_eq!(dto::accessibility_meta(false)["complete"], false);
    assert!(
        common.contains("\"complete\""),
        "perf_common reads the `complete` key"
    );
}
