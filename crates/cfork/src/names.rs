//! Names in lines of text: which ones a line defines, and which it uses.

use crate::code::{self, Kind};
use crate::imports;

/// Those a line may have from elsewhere. In a text, "format" is a word like any other unless it is
/// written as code; `formatPrice` is a name everywhere.
pub fn used<'a>(path: &str, line: &'a str) -> impl Iterator<Item = &'a str> {
    let text = is_text(path, line);
    words(line)
        .filter(|w| w.len() > 2 && !w.starts_with(|c: char| c.is_ascii_digit()))
        .filter(move |w| !text || !is_word(w) || is_code(line, w))
}

/// The name a line defines. "Type words in the box" in a text defines none.
pub fn defines(path: &str, line: &[u8]) -> Option<String> {
    let name = definition(line)?;
    let all = std::str::from_utf8(line).ok()?;
    let follows = all[end(all, name)..].trim_start();
    let real = !is_word(name) || follows.starts_with(['(', '=', '{', '<', ':']);
    (real || !is_text(path, all)).then(|| name.to_string())
}

/// What a file defines for others, in its order. All at its top level, if it doesn't say what is
/// for others.
pub fn offered(path: &str, text: &str) -> Vec<String> {
    let kind = code::kind(path);
    let top = text.lines().filter(|l| !l.starts_with([' ', '\t']) && !l.starts_with("module."));
    let all: Vec<(&str, String)> =
        top.filter_map(|l| Some((l, defines(path, l.as_bytes())?))).collect();
    let public = |(line, name): &&(&str, String)| match kind {
        Some(Kind::Js) => line.starts_with("export "),
        Some(Kind::Rust) => line.starts_with("pub"),
        Some(Kind::Python) => !name.starts_with('_'),
        Some(Kind::Go) => name.starts_with(char::is_uppercase),
        None => true,
    };
    let mut names: Vec<String> = all.iter().filter(public).map(|(_, n)| n.clone()).collect();
    if kind == Some(Kind::Js) {
        // `export { total, label as name }`
        let given = imports::scan(path, text).given.into_iter().map(|(name, _)| name);
        names.extend(given.filter(|n| n != "default"));
    }
    if names.is_empty() {
        names = all.into_iter().map(|(_, n)| n).collect();
    }
    let mut seen = std::collections::HashSet::new();
    names.retain(|n| seen.insert(n.clone()));
    names
}

/// Whether a name is written like any word, so that the same one elsewhere says nothing.
pub fn is_word(name: &str) -> bool {
    let rest = || name.chars().skip(1);
    name.chars().all(char::is_alphabetic)
        && (rest().all(char::is_lowercase) || name.chars().all(char::is_uppercase))
}

/// Whether a line is written for people: prose, markup, a comment. Told from the line alone, so
/// when in doubt it is code.
fn is_text(path: &str, line: &str) -> bool {
    let line = line.trim();
    let kind = path.rsplit('/').next().unwrap_or(path).rsplit_once('.').map_or("", |k| k.1);
    match &kind.to_ascii_lowercase()[..] {
        "md" | "markdown" | "txt" | "rst" | "adoc" | "html" | "htm" | "xml" | "svg" | "css"
        | "scss" | "less" => {
            // A script in a page, or an example.
            let import = ["import ", "export ", "from "].iter().any(|w| line.starts_with(w))
                && line.contains(['"', '\'', '{']);
            let statement = line.ends_with(';') && !line.contains(['<', '&', ':']);
            return !import && !statement;
        }
        "jsx" | "tsx" | "js" | "mdx" | "vue" | "svelte" | "astro" | "php" | "erb" => {
            let tag = line.strip_prefix('<').is_some_and(|l| {
                l.starts_with(|c: char| c.is_ascii_alphabetic() || matches!(c, '/' | '!' | '>'))
            });
            let plain = |w: &&str| w.chars().all(|c| c.is_alphabetic() || c == '\'');
            let sentence = !line.contains(['(', ')', '{', '}', '[', ']', '=', ';', '"', '`'])
                && !["import ", "export ", "return "].iter().any(|w| line.starts_with(w))
                && line.split(' ').filter(plain).count() > 3;
            if tag || line.contains("</") || sentence {
                return true;
            }
        }
        _ => {}
    }
    ["//", "/*", "* ", "*/", "# ", "-- ", "<!--"].iter().any(|c| line.starts_with(c))
}

/// Whether a word in a text is written as code: `word`, word(…), a.word(…), <Word>, {word}.
fn is_code(line: &str, word: &str) -> bool {
    let end = end(line, word);
    let (before, after) = (&line[..end - word.len()], &line[end..]);
    let method = || {
        let rest = after.strip_prefix('.')?;
        let name = rest.find(|c: char| !c.is_alphanumeric() && c != '_')?;
        Some(name > 0 && rest[name..].starts_with('('))
    };
    after.starts_with('(')
        || before.ends_with('`') && after.starts_with('`')
        || word.starts_with(char::is_uppercase)
            && before.ends_with(['<', '/'])
            && before.contains('<')
        || before.matches('{').count() > before.matches('}').count()
        || method() == Some(true)
}

/// Where a part of a line ends in it.
fn end(line: &str, part: &str) -> usize {
    part.as_ptr() as usize - line.as_ptr() as usize + part.len()
}

/// The name a line defines, if it looks like a definition in one of the common languages.
fn definition(line: &[u8]) -> Option<&str> {
    const BEFORE: &[&str] = &[
        "def",
        "fn",
        "func",
        "function",
        "class",
        "struct",
        "enum",
        "trait",
        "interface",
        "type",
        "const",
        "static",
        "let",
        "var",
        "val",
        "module",
        "mod",
        "macro_rules",
    ];
    let text = std::str::from_utf8(line).ok()?.trim_start();
    if text.starts_with(['#', '/', '*']) && !text.starts_with("#define") {
        return None;
    }
    // A method in Go: "func (c *Cart) Total() int".
    let method = text.strip_prefix("func (").and_then(|t| t.split_once(')'));
    if let Some((_, rest)) = method {
        return words(rest).next().filter(|w| w.len() > 2);
    }
    let exported = text.starts_with("export ");
    let mut words = words(text);
    for _ in 0..5 {
        let word = words.next()?;
        // "let" and "const" count only at the top level; inside a function they are nobody
        // else's business.
        let local = matches!(word, "let" | "var" | "val" | "const")
            && line.first().is_some_and(|c| matches!(c, b' ' | b'\t'))
            && !exported;
        if BEFORE.contains(&word) && !local {
            return words.find(|w| *w != "mut").filter(|w| w.len() > 2);
        }
        if !matches!(
            word,
            "pub"
                | "crate"
                | "export"
                | "default"
                | "async"
                | "static"
                | "public"
                | "private"
                | "protected"
                | "abstract"
                | "final"
                | "unsafe"
                | "extern"
                | "inline"
                | "define"
        ) {
            return None;
        }
    }
    None
}

pub fn words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_alphanumeric() && c != '_').filter(|w| !w.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn definitions() {
        let d = |s: &str| defines("a.ts", s.as_bytes());
        assert_eq!(d("def total(items):").as_deref(), Some("total"));
        assert_eq!(d("    pub(crate) async fn load_all(&self) {").as_deref(), Some("load_all"));
        assert_eq!(d("export const PRICES = {").as_deref(), Some("PRICES"));
        assert_eq!(d("export default function Cart() {").as_deref(), Some("Cart"));
        assert_eq!(d("    let total = 1;"), None);
        assert_eq!(d("\tconst total = 1;"), None);
        assert_eq!(d("\tvar total int"), None);
        assert_eq!(d("\texport let total = 1;").as_deref(), Some("total"));
        assert_eq!(d("func (cart *Cart) Total() int {").as_deref(), Some("Total"));
        assert_eq!(d("func Total(cart *Cart) int {").as_deref(), Some("Total"));
        assert_eq!(d("    return total(items)"), None);
        assert_eq!(d("// function of time"), None);
    }

    #[test]
    fn what_is_for_others() {
        let o = |path: &str, text: &str| offered(path, text).join(" ");
        let text = "type Row = {};\nexport type Whom = Row;\nexport function whom(a: Row) {\n  const inner = 1;\n}\nconst last = 1;\nexport { last };\n";
        assert_eq!(o("a.ts", text), "Whom whom last");
        assert_eq!(o("a.js", "function total() {}\nmodule.exports = total;\n"), "total");
        assert_eq!(o("a.py", "def _own():\n    pass\n\n\nclass Cart:\n    def add(a):\n"), "Cart");
        assert_eq!(
            o("a.rs", "fn own() {}\npub(crate) fn total() {}\npub enum All {}\n"),
            "total All"
        );
        assert_eq!(o("a.go", "func own() {}\nfunc Total() int {\n"), "Total");
    }

    #[test]
    fn a_text_has_words_and_code_has_names() {
        let names = |path: &str, line: &str| used(path, line).collect::<Vec<_>>().join(" ");
        let none = |path: &str, line: &str| assert_eq!(names(path, line), "", "{path}: {line}");
        none("a.html", "  <p class=\"words\">Choose a format (any), or type words.</p>");
        none("a.html", "Choose the format &amp; count words;");
        none("a.css", "main .words { ");
        none("README.md", "- FORMAT: Words of any format.");
        none("a.tsx", "<p>Any format</p>");
        none("a.tsx", "    It doesn't matter which format the words have.");
        none("a.rs", "    // The format of words.");
        none("a.py", "# The format of words.");
        assert_eq!(names("a.html", "<p>Try formatPrice or user_id</p>"), "formatPrice user_id");
        assert_eq!(names("a.html", "<b onclick=\"format(1)\">Any words</b>"), "format");
        assert_eq!(names("a.html", "  const all = words;"), "const all words");
        assert_eq!(names("a.md", "Call `format` before words.map(x)"), "format words map");
        assert_eq!(names("a.tsx", "<Words of={format} /> any label"), "Words format");
        assert_eq!(names("a.tsx", "  return words"), "return words");
        assert_eq!(names("a.tsx", "  format, words, label, other,"), "format words label other");
        assert_eq!(names("a.py", "if words and format:"), "words and format");
        assert_eq!(names("a.rs", "*words = format;"), "words format");
        let d = |path: &str, line: &str| defines(path, line.as_bytes());
        assert_eq!(d("a.md", "type words in the box"), None);
        assert_eq!(d("a.html", "function words(a) {").as_deref(), Some("words"));
        assert_eq!(d("a.html", "const words = []").as_deref(), Some("words"));
        assert_eq!(d("a.go", "type words struct {").as_deref(), Some("words"));
    }
}
