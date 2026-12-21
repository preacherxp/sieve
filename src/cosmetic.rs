//! Changed Java and Kotlin sources whose code did not change: only their comments, Javadoc,
//! indentation or Java line breaks differ from the comparison base. Their bytecode is the same
//! apart from line numbers, so class-level selection does not count them as changes.
use crate::Result;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    process::Command,
};

#[derive(Default)]
pub struct Comparison {
    pub unchanged: BTreeSet<String>,
    pub stable_constants: BTreeSet<String>,
    pub annotation_fallback: Option<String>,
}

/// Read each base source once. An annotation that disappears can erase the only
/// evidence that a framework used to discover a class, e.g. a Spring event listener.
pub fn compare(workspace: &Path, base: &str, sources: &BTreeSet<String>) -> Comparison {
    let mut result = Comparison::default();
    for path in sources {
        let kotlin = path.ends_with(".kt");
        if !(kotlin || path.ends_with(".java")) {
            continue;
        }
        let (Ok(after), Ok(before)) = (
            std::fs::read_to_string(workspace.join(path)),
            at_base(workspace, base, path),
        ) else {
            continue;
        };
        let (Some(old), Some(new)) = (code(&before, kotlin), code(&after, kotlin)) else {
            if before.contains('@') || (!kotlin && before.contains("\\u")) {
                result.annotation_fallback = Some(format!("cannot verify annotations in {path}"));
            }
            continue;
        };
        if old.text == new.text {
            result.unchanged.insert(path.clone());
        } else if let Some((name, _)) = old.annotations.iter().find(|(name, count)| {
            new.annotations.get(*name).copied().unwrap_or(0) < **count
                && !inert(&workspace.join(path), &old.text, name)
        }) {
            result.annotation_fallback = Some(format!("{path} lost an occurrence of @{name}"));
        } else if !kotlin
            && matches!((final_statements(&old.text), final_statements(&new.text)), (Some(a), Some(b)) if a == b)
        {
            result.stable_constants.insert(path.clone());
        }
    }
    result
}

/// Whether no framework finds a class by this annotation, so losing it hides nothing: the
/// changed class and its users stay selected by their references. `text` is the
/// comment-free source that used it. Unknown annotations are not inert.
fn inert(file: &Path, text: &str, name: &str) -> bool {
    const BUILT_IN: &[&str] = &[
        "Deprecated",
        "FunctionalInterface",
        "Override",
        "SafeVarargs",
        "Suppress",
        "SuppressWarnings",
    ];
    const LIBRARIES: &[&str] = &[
        "com.fasterxml.jackson.annotation.",
        "org.jetbrains.annotations.",
        "org.jspecify.annotations.",
        "org.junit.jupiter.api.",
        "org.junit.jupiter.params.",
    ];
    const NAMES: &[&str] = &[
        "jakarta.annotation.Nonnull",
        "jakarta.annotation.Nullable",
        "javax.annotation.Nonnull",
        "javax.annotation.Nullable",
        "org.junit.After",
        "org.junit.AfterClass",
        "org.junit.Before",
        "org.junit.BeforeClass",
        "org.junit.Ignore",
        "org.junit.Rule",
        "org.junit.Test",
    ];
    // Kotlin use-site targets: `@field:JsonProperty`.
    let name = name.rsplit(':').next().unwrap_or(name);
    let first = name.split('.').next().unwrap_or(name);
    let mut imports = text
        .split([';', '\n'])
        .filter_map(|line| line.trim_start().strip_prefix("import "))
        .map(str::trim)
        .filter(|import| {
            import
                .rsplit(|c: char| c == '.' || c.is_whitespace())
                .next()
                == Some(first)
        });
    match (imports.next(), imports.next()) {
        // A project annotation can shadow a built-in one from its own package.
        (None, _) if BUILT_IN.contains(&name) => ["java", "kt"]
            .iter()
            .all(|e| !file.with_file_name(format!("{name}.{e}")).exists()),
        // Aliases contain a space, so they match nothing below.
        (Some(import), None) => {
            NAMES.contains(&import)
                || LIBRARIES.iter().any(|l| import.starts_with(l))
                    && !import.contains(char::is_whitespace)
        }
        _ => false,
    }
}

/// The comment-free statements of a Java source that declare something `final`, counted.
/// `None` when constants may be declared without the keyword: interface and annotation
/// fields are implicitly final, and Lombok can add the modifier.
fn final_statements(text: &str) -> Option<BTreeMap<String, usize>> {
    if text.contains("lombok") {
        return None;
    }
    let b = text.as_bytes();
    let mut statements = BTreeMap::new();
    let mut finish = |statement: &[u8]| -> Option<()> {
        let statement = std::str::from_utf8(statement).ok()?.trim();
        let words: BTreeSet<&str> = statement
            .split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$'))
            .collect();
        if words.contains("interface") {
            return None;
        }
        if words.contains("final") {
            *statements.entry(statement.to_owned()).or_insert(0) += 1;
        }
        Some(())
    };
    let (mut start, mut i) = (0, 0);
    while i < b.len() {
        // Literals stay whole: a `;` inside one does not end the statement.
        i = if b[i..].starts_with(b"\"\"\"") {
            find(b, i + 3, b"\"\"\"")? + 3
        } else if matches!(b[i], b'"' | b'\'') {
            literal(b, i)?
        } else if matches!(b[i], b';' | b'{' | b'}') {
            finish(&b[start..i])?;
            start = i + 1;
            i + 1
        } else {
            i + 1
        };
    }
    finish(&b[start..])?;
    Some(statements)
}

fn at_base(workspace: &Path, base: &str, path: &str) -> Result<String> {
    // `REV:./PATH` resolves the path from the workspace, wherever the repository root is.
    let output = Command::new("git")
        .current_dir(workspace)
        .args(["show", "--end-of-options", &format!("{base}:./{path}")])
        .output()?;
    if !output.status.success() {
        return Err(format!("{path} is not in {base}").into());
    }
    Ok(String::from_utf8(output.stdout)?)
}

#[derive(PartialEq)]
struct Code {
    text: String,
    annotations: BTreeMap<String, usize>,
}

fn escaped(prefix: &str) -> bool {
    prefix.bytes().rev().take_while(|&b| b == b'\\').count() % 2 == 1
}

/// Collapse whitespace outside literals, keeping Kotlin statement boundaries.
/// `None` when escape processing or nested template syntax could change token boundaries.
fn code(text: &str, kotlin: bool) -> Option<Code> {
    // Account for every Unicode escape. Java translates them before lexing.
    let mut escapes = text.matches("\\u").count();
    let mut check_escapes = |fragment: &str| -> Option<()> {
        if escapes == 0 {
            return Some(());
        }
        for (at, _) in fragment.match_indices("\\u") {
            escapes -= 1;
            // An even run of backslashes spells literal text, e.g. "\\u must be followed by ...".
            if !kotlin && escaped(&fragment[..at]) {
                continue;
            }
            let value = u16::from_str_radix(fragment.get(at + 2..at + 6)?, 16).ok()?;
            if value < 128 && (kotlin || b"\n\r\"'*/\\".contains(&(value as u8))) {
                return None;
            }
        }
        Some(())
    };
    let b = text.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut annotations = BTreeMap::new();
    let mut separator = None;
    let mut i = 0;
    while i < b.len() {
        let rest = &b[i..];
        let start = i;
        if rest.starts_with(b"//") {
            while i < b.len() && !matches!(b[i], b'\n' | b'\r') {
                i += 1;
            }
        } else if rest.starts_with(b"/*") {
            // Kotlin block comments nest; Java's end at the first `*/`.
            let mut depth = 0;
            loop {
                if i >= b.len() {
                    return None;
                }
                if b[i..].starts_with(b"/*") && (kotlin || depth == 0) {
                    depth += 1;
                    i += 2;
                } else if b[i..].starts_with(b"*/") {
                    depth -= 1;
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    i += 1;
                }
            }
        }
        if i != start {
            check_escapes(&text[start..i])?;
            separator.get_or_insert(b' ');
            continue;
        }
        if b[i].is_ascii_whitespace() {
            if kotlin && matches!(b[i], b'\n' | b'\r') {
                separator = Some(b'\n');
            } else {
                separator.get_or_insert(b' ');
            }
            i += 1;
            continue;
        }
        if let Some(sep) = separator.take().filter(|_| !out.is_empty()) {
            out.push(sep);
        }
        if b[i] == b'@' {
            let name = text[i + 1..]
                .trim_start()
                .split(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '$' | '.' | ':')))
                .next()?;
            *annotations.entry(name.to_owned()).or_default() += 1;
        }
        let end = if rest.starts_with(b"\"\"\"") {
            let close = if kotlin {
                // Backslashes do not escape quotes in a raw Kotlin string.
                i + 3 + text[i + 3..].find("\"\"\"")?
            } else {
                find(b, i + 3, b"\"\"\"")?
            };
            // A raw string may end in more quotes, which belong to its content.
            if kotlin && b.get(close + 3) == Some(&b'"') {
                return None;
            }
            close + 3
        } else if matches!(b[i], b'"' | b'\'') || (kotlin && b[i] == b'`') {
            literal(b, i)?
        } else {
            i + 1
        };
        if matches!(b[i], b'"' | b'\'') {
            let literal = &text[i..end];
            check_escapes(literal)?;
            if kotlin && b[i] == b'"' {
                let raw = literal.starts_with("\"\"\"");
                for (offset, _) in literal.match_indices("${") {
                    if !raw && escaped(&literal[..offset]) {
                        continue;
                    }
                    let (expression, _) = literal[offset + 2..].split_once('}')?;
                    if !matches!(expression, "'$'" | "'\"'")
                        && !expression
                            .bytes()
                            .all(|c| c.is_ascii_alphanumeric() || b"_.():".contains(&c))
                    {
                        return None;
                    }
                }
            }
        }
        out.extend_from_slice(&b[i..end]);
        i = end;
    }
    if escapes != 0 {
        return None;
    }
    Some(Code {
        text: String::from_utf8(out).ok()?,
        annotations,
    })
}

/// The index of `needle` at or after `from`, outside backslash escapes.
fn find(b: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    let mut i = from;
    while i + needle.len() <= b.len() {
        if b[i] == b'\\' {
            i += 2;
            continue;
        }
        if b[i..].starts_with(needle) {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// The end of a one-line string, character or backtick literal starting at `start`.
fn literal(b: &[u8], start: usize) -> Option<usize> {
    let quote = b[start];
    let mut i = start + 1;
    while i < b.len() {
        match b[i] {
            b'\\' if quote != b'`' => i += 2,
            b'\n' => return None,
            c if c == quote => return Some(i + 1),
            _ => i += 1,
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn same_code(before: &str, after: &str, kotlin: bool) -> bool {
        matches!((code(before, kotlin), code(after, kotlin)), (Some(a), Some(b)) if a == b)
    }

    #[test]
    fn literal_contents_do_not_hide_annotation_removals() {
        for (literal, kotlin) in [
            (r#""\u4e2d \uD83D\uDCA9""#, false),
            (r#""\u0000\u000B" /* \u00A0 */"#, false),
            (r#""\\u must be followed by digits" // \u00ff"#, false),
            (r#""${this.name} ${items.map(::escape)}""#, true),
            (r#""""${args}""""#, true),
            (r#""""${'$'}name ${'"'}""""#, true),
            (r#""\${some literal text}""#, true),
        ] {
            let annotated = format!("@EventListener {literal}");
            let before = code(&annotated, kotlin).unwrap();
            let after = code(literal, kotlin).unwrap();
            assert_eq!(before.annotations["EventListener"], 1);
            assert!(after.annotations.is_empty());
            assert!(!same_code(literal, "\"different\"", kotlin));
        }
        for uncertain in [
            r#""\u0022 //""#,
            r#""\u005c""#,
            r#"@\u4e2d "ok""#,
            r#""\\\u0022 //""#,
            r"/* \u002a/ @Marker */",
            r"// \u000d @Marker",
        ] {
            assert!(code(uncertain, false).is_none());
        }
        assert!(code(r#""${run { @Marker f() }}""#, true).is_none());
        assert!(code(r#""\\${f("x")}""#, true).is_none());
    }

    #[test]
    fn only_known_annotations_are_inert() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("A.java");
        let check = |source: &str, name: &str, kotlin: bool| {
            let code = code(source, kotlin).unwrap();
            assert!(code.annotations.contains_key(name), "{source}");
            inert(&file, &code.text, name)
        };
        let jackson = "package a;\nimport com.fasterxml.jackson.annotation.JsonProperty;\n";
        for (source, name, kotlin) in [
            ("class A { @Override public int f() {} }", "Override", false),
            (&format!("{jackson}class A {{ @JsonProperty int x; }}"), "JsonProperty", false),
            (&jackson.replace(';', "").replace("Property\n", "Property\nclass A(@field:JsonProperty val x: Int)"), "field:JsonProperty", true),
            ("import com.fasterxml.jackson.annotation.JsonSubTypes; @JsonSubTypes.Type class A {}", "JsonSubTypes.Type", false),
            ("import org.junit.jupiter.api.Disabled; @Disabled class A {}", "Disabled", false),
        ] {
            assert!(check(source, name, kotlin), "{source}");
        }
        for (source, name, kotlin) in [
            ("import org.springframework.context.event.EventListener; class A { @EventListener void f() {} }", "EventListener", false),
            // The import may come from anywhere, or is not visible.
            ("import com.fasterxml.jackson.annotation.*; @JsonProperty class A {}", "JsonProperty", false),
            ("import acme.Override; @Override class A {}", "Override", false),
            ("import org.junit.jupiter.api.Test as Fast\n@Fast class A", "Fast", true),
            ("import org.springframework.stereotype.Component as Test\n@Test class A", "Test", true),
            ("@interface A {}", "interface", false),
        ] {
            assert!(!check(source, name, kotlin), "{source}");
        }
        std::fs::write(temp.path().join("Override.java"), "@interface Override {}").unwrap();
        assert!(!check(
            "class A { @Override int f() {} }",
            "Override",
            false
        ));
    }

    #[test]
    fn comments_and_layout_are_not_code() {
        let java = "package a;\n\nclass A {\n    int f(int x) {\n        return x + 1;\n    }\n}\n";
        for same in [
            "package a;\n\n/** Docs. */\nclass A {\n    // note\n    int f(int x) {\n        return x + 1; /* why */\n    }\n}\n",
            "package a;\nclass A {\n  int f(int x) {\n    return x\n        + 1;\n  }\n}\n",
            "package a; class A { int f(int x) { return x + 1; } }",
        ] {
            assert!(same_code(java, same, false), "{same}");
        }
        for different in [
            "package a;\nclass A {\n    int f(int x) {\n        return x + 2;\n    }\n}\n",
            // Spacing that joins or splits tokens is a change, as is anything in a literal.
            "package a;\nclass A {\n    int f(int x) {\n        return x+1;\n    }\n}\n",
        ] {
            assert!(!same_code(java, different, false), "{different}");
        }
        let strings = |body: &str| format!("class S {{ String s = {body}; }}");
        for (a, b) in [
            ("\"a  b\"", "\"a b\""),
            ("\"// not a comment\"", "\"// other\""),
            ("\"/* x */\"", "\"/* y */\""),
            ("\"\\\" // quoted\"", "\"\\\" // other\""),
            ("'\"'+\"// x\"", "'\"'+\"// y\""),
            ("\"\"\"\n  a  // b\n  \"\"\"", "\"\"\"\n  a  // c\n  \"\"\""),
        ] {
            assert!(!same_code(&strings(a), &strings(b), false), "{a} vs {b}");
        }
    }

    #[test]
    fn uncertain_sources_count_as_changed() {
        // Java decodes `\u000a` before comments: this line comment ends early.
        let escaped = "class A { // \\u000a int x; \n}";
        assert!(!same_code(escaped, escaped, false));
        assert!(!same_code("class A { /* open", "class A { /* open", false));
        // Kotlin templates can hold quotes; raw strings may end in extra quotes.
        let template = "val s = \"${f(\"x\")} // y\"";
        assert!(!same_code(template, template, true));
        let raw = "val s = \"\"\"a\"\"\"\"";
        assert!(!same_code(raw, raw, true));
    }

    #[test]
    fn constants_are_stable_only_while_every_final_statement_is() {
        let base = "class Limits {\n    private static final int BASE = 10;\n    public static final int MAX = BASE * 2;\n    static final String SEP = \"a;b\";\n    int twice(int x) { return x * 2; }\n}\n";
        let statements = |text: &str| final_statements(&code(text, false).unwrap().text);
        let stable = |after: &str| statements(base) == statements(after);
        // A method body changes no constant.
        assert!(stable(&base.replace("return x * 2;", "return x + x;")));
        assert!(stable(
            &base.replace("    int twice", "    // note\n    int twice")
        ));
        for changed in [
            base.replace("MAX = BASE * 2", "MAX = BASE * 3"),
            // A private constant feeds the public one.
            base.replace("BASE = 10", "BASE = 11"),
            // A `;` inside a literal does not split the declaration.
            base.replace("\"a;b\"", "\"a;c\""),
            base.replace(
                "    int twice",
                "    public static final int MIN = 0;\n    int twice",
            ),
        ] {
            assert!(!stable(&changed), "{changed}");
        }
        // Interface and annotation fields are constants without `final`; Lombok adds it.
        assert!(final_statements("interface Codes { int OK = 0; }").is_none());
        assert!(final_statements("@interface Tag { int SIZE = 1; }").is_none());
        assert!(final_statements(
            "@lombok.experimental.FieldDefaults(makeFinal = true) class C { static int X = 1; }"
        )
        .is_none());
    }

    #[test]
    fn kotlin_comments_nest_and_backticks_are_names() {
        let base = "fun f() = 1";
        assert!(same_code(
            base,
            "/* outer /* inner */ still */ fun f() = 1",
            true
        ));
        // In Java the first `*/` closes the comment, leaving code behind.
        assert!(!same_code(
            "class A {}",
            "/* outer /* inner */ still */ class A {}",
            false
        ));
        assert!(!same_code("fun `a  b`() = 1", "fun `a b`() = 1", true));
        let charge = "val total = fee + weight";
        assert!(!same_code(charge, "val total = fee\n    + weight", true));
        assert!(same_code(
            "val x = 1\nreturn x",
            "val x = 1 // note\r\n  return x",
            true
        ));
    }
}
