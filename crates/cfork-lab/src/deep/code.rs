//! Code as its names, strings and signs. What is in a comment or a string is no name, and that is
//! all this has to know about a language: it reads a file once, and never fails.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Js,
    Rust,
    Python,
    Go,
}

/// The languages whose imports are followed.
pub fn kind(path: &str) -> Option<Kind> {
    let name = path.rsplit('/').next().unwrap_or(path);
    Some(match name.rsplit_once('.')?.1 {
        "js" | "jsx" | "mjs" | "cjs" | "ts" | "tsx" | "mts" | "cts" => Kind::Js,
        "vue" | "svelte" | "astro" => Kind::Js,
        "rs" => Kind::Rust,
        "py" | "pyi" => Kind::Python,
        "go" => Kind::Go,
        _ => return None,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum What {
    Name,
    /// Without its quotes.
    Text,
    Sign,
    Number,
    /// What a string begins with that has code in it, `"a {b} c"`. The code follows in brackets,
    /// and then comes the `End` with the rest.
    Start,
    End,
}

#[derive(Clone, Copy, Debug)]
pub struct Token<'a> {
    pub what: What,
    pub text: &'a str,
    /// From 0.
    pub line: usize,
    /// Directly after the one before, without a space.
    pub close: bool,
}

impl Token<'_> {
    pub fn is(&self, sign: &str) -> bool {
        self.what == What::Sign && self.text == sign
    }

    pub fn is_name(&self, name: &str) -> bool {
        self.what == What::Name && self.text == name
    }
}

pub fn tokens<'a>(path: &str, text: &'a str) -> Vec<Token<'a>> {
    let Some(kind) = kind(path) else { return vec![] };
    let mut all = Vec::new();
    for (part, line) in parts(path, text) {
        let mut reader = Reader::new(kind, part, line, true);
        reader.read(false);
        if reader.open {
            // A lone backtick in the text of a page. Better no templates than no names after it.
            reader = Reader::new(kind, part, line, false);
            reader.read(false);
        }
        all.extend(reader.out);
    }
    if all.is_empty() || !is_page(path) {
        return all;
    }
    // What the page around the script uses.
    let inside: Vec<(usize, usize)> =
        parts(path, text).iter().map(|(p, n)| (*n, n + p.matches('\n').count())).collect();
    for (line, text) in text.lines().enumerate() {
        if !inside.iter().any(|(a, b)| (*a..=*b).contains(&line)) {
            let name = |text| Token { what: What::Name, text, line, close: false };
            all.extend(crate::names::used(path, text).map(name));
        }
    }
    all.sort_by_key(|t| t.line);
    all
}

fn is_page(path: &str) -> bool {
    [".vue", ".svelte", ".astro"].iter().any(|k| path.ends_with(k))
}

/// The scripts of a file with the line each begins in: all of it, if it is no page.
fn parts<'a>(path: &str, text: &'a str) -> Vec<(&'a str, usize)> {
    if !is_page(path) {
        return vec![(text, 0)];
    }
    let line = |at: usize| text[..at].matches('\n').count();
    let mut out = Vec::new();
    let mut at = 0;
    if path.ends_with(".astro") && text.starts_with("---") {
        at = text[3..].find("\n---").map_or(text.len(), |n| n + 3);
        out.push((&text[3..at], 0));
    }
    while let Some(n) = text[at..].find("<script") {
        let Some(start) = text[at + n..].find('>').map(|m| at + n + m + 1) else { break };
        let end = text[start..].find("</script").map_or(text.len(), |m| start + m);
        out.push((&text[start..end], line(start)));
        at = end;
    }
    out
}

struct Reader<'a> {
    kind: Kind,
    all: &'a str,
    at: usize,
    line: usize,
    /// Where the last token ended.
    last: usize,
    templates: bool,
    /// Whether a template did not end.
    open: bool,
    out: Vec<Token<'a>>,
}

fn in_name(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

impl<'a> Reader<'a> {
    fn new(kind: Kind, all: &'a str, line: usize, templates: bool) -> Self {
        Reader { kind, all, at: 0, line, last: usize::MAX, templates, open: false, out: vec![] }
    }

    fn rest(&self) -> &'a str {
        &self.all[self.at..]
    }

    fn push(&mut self, what: What, text: &'a str, line: usize, start: usize) {
        self.out.push(Token { what, text, line, close: start == self.last });
        self.last = self.at;
    }

    /// Goes on to a place and counts the lines on the way.
    fn skip(&mut self, to: usize) {
        let to = to.min(self.all.len());
        self.line += self.all.as_bytes()[self.at..to].iter().filter(|&&b| b == b'\n').count();
        self.at = to;
    }

    /// To the end of the file, or to the `}` that ends what a string has in it.
    fn read(&mut self, inner: bool) {
        use Kind::*;
        let mut depth = 0;
        while let Some(c) = self.rest().chars().next() {
            let (rest, start) = (self.rest(), self.at);
            let next = rest[c.len_utf8()..].chars().next().unwrap_or('\0');
            let is_comment = match self.kind {
                Python => c == '#',
                // Not the one in https://, which a page may have outside of a string.
                Js => c == '/' && next == '/' && !self.all[..start].ends_with(':'),
                _ => c == '/' && next == '/',
            };
            if c.is_whitespace() {
                self.skip(start + c.len_utf8());
            } else if is_comment {
                self.skip(start + rest.find('\n').unwrap_or(rest.len()));
            } else if self.kind != Python && c == '/' && next == '*' {
                self.comment();
            } else if in_name(c) || c == '$' && self.kind == Js {
                self.word(c);
            } else if !self.quoted(c, next) {
                self.at += c.len_utf8();
                match c {
                    '{' => depth += 1,
                    '}' if depth == 0 && inner => return,
                    '}' => depth -= 1,
                    _ => {}
                }
                self.push(What::Sign, &rest[..c.len_utf8()], self.line, start);
            }
        }
        self.open |= inner;
    }

    fn comment(&mut self) {
        // In Rust there can be another one in it.
        let (mut depth, mut at) = (0, self.at);
        let bytes = self.all.as_bytes();
        while at < bytes.len() {
            let two = &bytes[at..(at + 2).min(bytes.len())];
            match two {
                b"/*" if depth == 0 || self.kind == Kind::Rust => (depth, at) = (depth + 1, at + 2),
                b"*/" => (depth, at) = (depth - 1, at + 2),
                _ => at += 1,
            }
            if depth == 0 {
                break;
            }
        }
        self.skip(at);
    }

    fn word(&mut self, first: char) {
        let (rest, start) = (self.rest(), self.at);
        let js = self.kind == Kind::Js;
        let end = rest.find(|c: char| !in_name(c) && !(js && c == '$')).unwrap_or(rest.len());
        let word = &rest[..end];
        let quote = rest[end..].chars().next().unwrap_or('\0');
        let is_prefix = match self.kind {
            Kind::Python => {
                matches!(quote, '"' | '\'')
                    && end < 3
                    && word.chars().all(|c| "rbuftRBUFT".contains(c))
            }
            Kind::Rust => {
                matches!(word, "r" | "b" | "br" | "c" | "cr")
                    && rest[end..].trim_start_matches('#').starts_with('"')
                    || word == "b" && quote == '\''
            }
            _ => false,
        };
        if is_prefix {
            self.at += end;
            if self.string(quote, word) {
                return;
            }
            self.at = start;
        }
        self.at += end;
        let what = if first.is_ascii_digit() { What::Number } else { What::Name };
        self.push(what, word, self.line, start);
    }

    /// Reads a string or a pattern, if one starts here.
    fn quoted(&mut self, c: char, next: char) -> bool {
        matches!(c, '"' | '\'' | '`') && self.string(c, "")
            || c == '/' && self.kind == Kind::Js && self.is_pattern(next) && self.pattern()
    }

    /// Takes a string, if this begins one.
    fn string(&mut self, quote: char, prefix: &str) -> bool {
        use Kind::*;
        let start = self.at;
        let before = self.all[..start - prefix.len()].chars().next_back().unwrap_or(' ');
        let last = self.out.last().filter(|_| self.last == start).map_or("", |t| t.text);
        match (self.kind, quote) {
            // In "don't", which a page has outside of a string. But: `from'./cart'`.
            (Js, '\'') if in_name(before) => {
                let words = ["from", "import", "case", "return", "typeof", "in", "of", "else"];
                if !words.contains(&last) {
                    return false;
                }
            }
            (Js, '`') if !self.templates => return false,
            (Rust, '\'') => return self.letter(),
            (Python | Rust, '`') => return false,
            (Go, '\'') => {
                let end = plain_end(&self.all[start + 1..], '\'', false);
                self.one_letter(start + 1 + end + 1);
                return true;
            }
            _ => {}
        }
        let rest = self.rest();
        if self.kind == Rust && prefix.contains('r') {
            let signs = rest.len() - rest.trim_start_matches('#').len();
            let close = format!("\"{}", &rest[..signs]);
            let from = signs + 1;
            let end = rest[from..].find(&close).map_or(rest.len(), |n| from + n);
            return self.text(from, end, end + close.len());
        }
        if self.kind == Python {
            let mark = if rest.starts_with("\"\"\"") || rest.starts_with("'''") { 3 } else { 1 };
            return self.python(mark, prefix.contains(['f', 'F', 't', 'T']));
        }
        if self.kind == Js && quote == '`' {
            return self.template();
        }
        if self.kind == Go && quote == '`' {
            let end = rest[1..].find('`').map_or(rest.len(), |n| n + 1);
            return self.text(1, end, end + 1);
        }
        let end = 1 + plain_end(&rest[1..], quote, self.kind == Rust);
        let closed = rest[end..].starts_with(quote);
        self.text(1, end, end + usize::from(closed));
        if self.kind == Rust {
            self.named_in(&rest[1..end]);
        }
        true
    }

    /// After the code in a string. Everything after the last of it is at `from`.
    fn end(&mut self, from: usize, to: usize) {
        let text = &self.all[from.min(to)..to];
        self.out.push(Token { what: What::End, text, line: self.line, close: true });
    }

    /// A string from here, by where its text begins and ends, and where it is over.
    fn text(&mut self, from: usize, end: usize, over: usize) -> bool {
        let (rest, start, line) = (self.rest(), self.at, self.line);
        self.skip(start + over);
        self.push(What::Text, &rest[from.min(end)..end], line, start);
        true
    }

    /// `'a'`, or the name of a lifetime.
    fn letter(&mut self) -> bool {
        let (rest, start) = (&self.rest()[1..], self.at + 1);
        let first = rest.chars().next().map_or(0, char::len_utf8);
        if rest.starts_with('\\') {
            self.one_letter(start + plain_end(rest, '\'', false) + 1);
        } else if rest[first..].starts_with('\'') {
            self.one_letter(start + first + 1);
        } else {
            let end = rest.find(|c| !in_name(c)).unwrap_or(rest.len());
            self.skip(start + end);
        }
        true
    }

    /// Says only that there is a value: `f('a')` has an argument.
    fn one_letter(&mut self, over: usize) {
        let (start, line) = (self.at, self.line);
        self.skip(over);
        self.push(What::Number, &self.all[self.at..self.at], line, start);
    }

    /// What `println!("{total}")` uses.
    fn named_in(&mut self, text: &'a str) {
        let (first, last) = (self.out.len(), self.last);
        for (at, _) in text.match_indices('{') {
            let inside = &text[at + 1..];
            let end = inside.find(|c| !in_name(c)).unwrap_or(0);
            if end > 0
                && inside[end..].starts_with(['}', ':'])
                && !inside.starts_with(char::is_numeric)
            {
                self.around(self.line, |me| {
                    me.push(What::Name, &inside[..end], me.line, usize::MAX - 1)
                });
            }
        }
        if self.out.len() > first {
            self.out[first - 1].what = What::Start;
            self.out[first - 1].text = &text[..text.find('{').unwrap_or(0)];
            self.out.push(Token { what: What::End, text: "", line: self.line, close: true });
        }
        self.last = last;
    }

    fn python(&mut self, mark: usize, holes: bool) -> bool {
        let close = &self.rest()[..mark];
        let (start, line) = (self.at, self.line);
        self.at += mark;
        let from = self.at;
        let (mut first, mut after) = (true, from);
        loop {
            let rest = self.rest();
            let Some(n) = rest.find(['\\', '{', '\n', '"', '\'']) else {
                self.skip(self.all.len());
                break;
            };
            self.at += n;
            let rest = &rest[n..];
            if let Some(after) = rest.strip_prefix('\\') {
                let more = after.chars().next().map_or(0, char::len_utf8);
                self.skip(self.at + 1 + more);
            } else if rest.starts_with(close) || rest.starts_with('\n') && mark == 1 {
                break;
            } else if holes && rest.starts_with('{') && !rest.starts_with("{{") {
                if first {
                    self.push(What::Start, &self.all[from..self.at], line, start);
                    first = false;
                }
                self.at += 1;
                self.hole();
                after = self.at;
            } else {
                self.skip(self.at + if rest.starts_with("{{") { 2 } else { 1 });
            }
        }
        let end = self.at;
        if self.rest().starts_with(close) {
            self.at += mark;
        }
        if first {
            self.push(What::Text, &self.all[from..end], line, start);
        } else {
            self.end(after, end);
        }
        self.last = self.at;
        true
    }

    fn template(&mut self) -> bool {
        let (start, line) = (self.at, self.line);
        self.at += 1;
        let from = self.at;
        let (mut whole, mut after) = (true, from);
        loop {
            let rest = self.rest();
            let Some(n) = rest.find(['\\', '$', '`']) else {
                self.open = true;
                self.skip(self.all.len());
                return true;
            };
            self.skip(self.at + n);
            let rest = &rest[n..];
            if rest.starts_with('`') {
                break;
            } else if rest.starts_with("${") {
                if whole {
                    self.push(What::Start, &self.all[from..self.at], line, start);
                    whole = false;
                }
                self.at += 2;
                self.hole();
                after = self.at;
            } else if let Some(after) = rest.strip_prefix('\\') {
                let more = after.chars().next().map_or(0, char::len_utf8);
                self.skip(self.at + 1 + more);
            } else {
                self.at += 1;
            }
        }
        let end = self.at;
        self.at += 1;
        if whole {
            self.push(What::Text, &self.all[from..end], line, start);
        } else {
            self.end(after, end);
        }
        self.last = self.at;
        true
    }

    /// Code in a string. Apart from what is around it.
    fn hole(&mut self) {
        self.last = usize::MAX;
        self.around(self.line, |me| me.read(true));
    }

    fn around(&mut self, line: usize, what: impl FnOnce(&mut Self)) {
        let sign = |text, line| Token { what: What::Sign, text, line, close: false };
        self.out.push(sign("(", line));
        what(self);
        self.out.push(sign(")", self.line));
    }

    /// Whether a `/` begins a regular expression: after a value it divides.
    fn is_pattern(&self, next: char) -> bool {
        let Some(last) = self.out.last() else { return true };
        !matches!(next, '>' | '/')
            && match last.what {
                What::Sign => "(,=:[!&|?{;+-*%~^".contains(last.text),
                What::Name => matches!(last.text, "return" | "typeof" | "case" | "in" | "of"),
                _ => false,
            }
    }

    fn pattern(&mut self) -> bool {
        let (mut class, mut escaped) = (false, false);
        for (i, c) in self.rest().char_indices().skip(1) {
            match c {
                '\n' => return false,
                _ if escaped => escaped = false,
                '\\' => escaped = true,
                '[' => class = true,
                ']' => class = false,
                '/' if !class => {
                    let rest = &self.rest()[i + 1..];
                    let flags = rest.find(|c| !in_name(c)).unwrap_or(rest.len());
                    self.at += i + 1 + flags;
                    let here = &self.all[self.at..self.at];
                    self.push(What::Number, here, self.line, usize::MAX - 1);
                    return true;
                }
                _ => {}
            }
        }
        false
    }
}

/// Where a string ends, without its closing quote. In most languages it can't go on in the next
/// line, so there a quote that is none does no more harm.
fn plain_end(text: &str, quote: char, lines: bool) -> usize {
    let mut escaped = false;
    for (i, c) in text.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            '\n' if !lines => return i,
            _ if c == quote => return i,
            _ => {}
        }
    }
    text.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(path: &str, text: &str) -> String {
        let all = tokens(path, text);
        let names: Vec<&str> =
            all.iter().filter(|t| t.what == What::Name).map(|t| t.text).collect();
        names.join(" ")
    }

    #[test]
    fn only_code_has_names() {
        let same =
            |path: &str, text: &str, want: &str| assert_eq!(names(path, text), want, "{text}");
        same("a.ts", "a /* b */ 'c' \"d\\\" e\" f // g", "a f");
        same("a.ts", "a(`b ${c + `${d}` + {e: 1}.e} f`) + g$", "a c d e e g$");
        same("a.ts", "x = /[/'\"`]b/g; y = c / d / e", "x y c d e");
        same("a.ts", "import a from'./a'", "import a from");
        same("a.tsx", "<p title=\"b\">Don't {c} </p>\n<br /> {d}", "p title Don t c p br d");
        same(
            "a.tsx",
            "<a>https://b.c {d}</a> {e}\n<i>one ` here</i> {f}",
            "a https b c d a e i one here i f",
        );
        same(
            "a.rs",
            "a<'b>('c', '\\'', b'd', \"e\", r#\"f \"g\" h\"#, r#type) /* i /* j */ k */ l",
            "a r type l",
        );
        same("a.rs", "a(\"{b} {{ {c:?} {0}\\\n d\")", "a b c");
        same("a.py", "a = 'b' # c\n\"\"\"d\n'e'\"\"\"\nf = rb'g\\'h'", "a f");
        same("a.py", "a(f\"b {c['d']:>{e}} {{f}}\") + g", "a c e g");
        same("a.go", "a('b', '\\'', `c\n\"d`, \"e\") // f", "a");
        same(
            "a.vue",
            "<script setup>\nimport a from 'b'\n</script>\n<p>c {{ dee }} e</p>",
            "import a from dee",
        );
        same("a.md", "a", "");
    }

    #[test]
    fn lines_and_neighbours() {
        let all = tokens("a.ts", "`\n\n`\na.b /*\n*/ ?.c\n`${\nd}`");
        let lines: Vec<String> =
            all.iter().map(|t| format!("{}{}", t.text.trim(), t.line)).collect();
        let want = ["0", "a3", ".3", "b3", "?4", ".4", "c4", "5", "(5", "d6", ")6", "6"];
        assert_eq!(lines, want);
        assert!(all[2].close && all[3].close && !all[4].close);
    }

    /// Nothing that is typed may end the daemon.
    #[test]
    fn half_of_a_file() {
        let text = "r#\"é\"# 'é' b'é \"é{é}\\é\" `é${é}é` /é[é]é/ '''é''' f'{é}' /* é */ 'é";
        let ends = text.char_indices().map(|(i, _)| i).chain([text.len()]);
        for (end, start) in ends.clone().flat_map(|a| ends.clone().map(move |b| (a, b))) {
            for path in ["a.ts", "a.rs", "a.py", "a.go", "a.vue", "a.astro"] {
                tokens(path, text.get(start..end).unwrap_or_default());
            }
        }
    }
}
