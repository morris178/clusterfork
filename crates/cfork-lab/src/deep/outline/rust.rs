//! What Rust says about types.

use super::*;

/// A function as far as its body, and where it goes on after that.
struct Head {
    name: String,
    returns: Expr,
    next: usize,
}

/// Macros whose value has a type that everybody knows.
fn of_macro(name: &str) -> Option<&'static str> {
    Some(match name {
        "format" | "concat" | "stringify" | "include_str" | "env" | "line" => "str",
        "matches" | "cfg" => "bool",
        _ => return None,
    })
}

impl Reader<'_, '_> {
    /// The names between `::` without what only says where one is in the file: in a module within
    /// the file, `super` is the file.
    pub(super) fn rust_path(&self, mut path: Vec<String>) -> Vec<String> {
        let mut inner = self.modules.get();
        while inner > 0 && path.len() > 1 && path[0] == "super" {
            path.remove(0);
            inner -= 1;
        }
        while path.len() > 1 && path[0] == "self" {
            path.remove(0);
        }
        path
    }

    // ---- types ----

    /// A type from here on, and what comes after it.
    pub(super) fn rust_type(&self, start: usize, end: usize) -> (Type, usize) {
        let out = self.deeper(|| Some(self.rust_type_here(start, end)));
        out.unwrap_or((Type::Unknown, end))
    }

    fn rust_type_here(&self, start: usize, end: usize) -> (Type, usize) {
        let mut at = start;
        while at < end
            && (self.is(at, "&")
                || self.is(at, "*")
                || self.is(at, "!")
                || self.is(at, "?")
                || matches!(
                    self.name(at),
                    Some("mut" | "const" | "dyn" | "impl" | "unsafe" | "for" | "extern")
                )
                || self.what(at) == Some(What::Text))
        {
            let is_for = self.is_name(at, "for");
            at += 1;
            if is_for && self.is(at, "<") {
                at = self.angle(at, end).map_or(end, |n| n + 1);
            }
        }
        if at >= end {
            return (Type::Unknown, end);
        }
        let (one, mut at) = if self.is(at, "(") {
            let close = self.close(at, end);
            let all = self.types(at + 1, close);
            let single = all.len() == 1 && !self.is(close.wrapping_sub(1), ",");
            let one = if single { all[0].clone() } else { Type::Tuple(all) };
            (one, close + 1)
        } else if self.is(at, "[") {
            let close = self.close(at, end);
            let (of, _) = self.rust_type(at + 1, close);
            (Type::Named(vec!["[]".into()], vec![of]), close + 1)
        } else if self.is(at, "<") {
            // `<T as Sum>::Output`: what that is only the implementation says.
            let close = self.angle(at, end).unwrap_or(end);
            let mut at = close + 1;
            while at < end && (self.are(at, "::") || self.name(at).is_some()) {
                at += if self.are(at, "::") { 2 } else { 1 };
            }
            (Type::Unknown, at)
        } else if let Some(name) = self.name(at) {
            self.rust_type_path(name, at, end)
        } else {
            return (Type::Unknown, at + 1);
        };
        // `impl Sum + Send + 'static`
        let mut more = Vec::new();
        while self.is(at, "+") && at < end {
            if at + 1 < end && (self.name(at + 1).is_some() || self.is(at + 1, "?")) {
                let (next, to) = self.rust_type(at + 1, end);
                more.push(next);
                at = to.max(at + 1);
            } else {
                at += 1;
            }
        }
        if more.is_empty() {
            return (one, at.min(end));
        }
        more.insert(0, one);
        (Type::Both(more), at.min(end))
    }

    fn rust_type_path(&self, first: &str, start: usize, end: usize) -> (Type, usize) {
        let mut at = start + 1;
        if matches!(first, "fn" | "Fn" | "FnMut" | "FnOnce") && self.is(at, "(") {
            let close = self.close(at, end);
            at = close + 1;
            let mut value = Expr::Nothing;
            if self.are(at, "->") {
                let (of, next) = self.rust_type(at + 2, end);
                (value, at) = (Expr::Is(of), next);
            }
            return (Type::Of(Box::new(Expr::Fun(Box::new(value)))), at);
        }
        let mut path = vec![first.to_string()];
        let mut args = Vec::new();
        while at < end {
            if self.are(at, "::") && self.name(at + 2).is_some() && at + 2 < end {
                path.push(self.all[at + 2].text.into());
                at += 3;
                continue;
            }
            let open = if self.are(at, "::") { at + 2 } else { at };
            if self.is(open, "<")
                && let Some(close) = self.angle(open, end)
            {
                let parts = self.split(open + 1, close, ",");
                // `Iterator<Item = Cart>`
                let named = |&(a, b): &Lines| {
                    let from = if self.is(a + 1, "=") { a + 2 } else { a };
                    self.typ(from, b)
                };
                args = parts.iter().map(named).collect();
                at = close + 1;
                continue;
            }
            break;
        }
        if path.len() == 2 && path[0] == "Self" {
            // `Self::Item`
            return (self.type_of_own(&path[1]), at);
        }
        (self.type_named(path, args), at)
    }

    /// `type Item = Cart;` in the `impl` that is read now.
    fn type_of_own(&self, name: &str) -> Type {
        let params = self.params.borrow();
        let key = format!("Self::{name}");
        params.iter().rev().find(|p| p.0 == key).and_then(|p| p.1.clone()).unwrap_or_default()
    }

    /// What is in `<T: Sum, const N: usize>`, and where it goes on.
    fn rust_params(&self, at: usize, end: usize) -> (Vec<(String, Option<Type>)>, usize) {
        let close = if self.is(at, "<") { self.angle(at, end) } else { None };
        let Some(close) = close else { return (vec![], at) };
        let mut out: Vec<(String, Option<Type>)> = Vec::new();
        let parts = self.split(at + 1, close, ",");
        // All of the names first, as they are there for each other.
        for &(a, _) in &parts {
            if let Some(name) = self.name(a).filter(|n| *n != "const") {
                out.push((name.into(), None));
            }
        }
        for (a, b) in parts {
            if self.name(a).is_some() && self.is(a + 1, ":") && a + 2 < b {
                let must = self.with_params(out.clone(), || self.typ(a + 2, b));
                let name = self.all[a].text;
                out.iter_mut().filter(|p| p.0 == name).for_each(|p| p.1 = Some(must.clone()));
            }
        }
        (out, close + 1)
    }

    /// Adds what a `where` says about them.
    fn rust_where(&self, start: usize, end: usize, params: &mut [(String, Option<Type>)]) {
        let Some(at) = self.find(start, end, |at| self.is_name(at, "where")) else { return };
        for (a, b) in self.split(at + 1, end, ",") {
            if let Some(name) = self.name(a).filter(|_| self.is(a + 1, ":") && a + 2 < b) {
                let must = self.with_params(params.to_vec(), || self.typ(a + 2, b));
                for one in params.iter_mut().filter(|p| p.0 == name) {
                    one.1 = Some(match one.1.take() {
                        Some(before) => Type::Both(vec![before, must.clone()]),
                        None => must.clone(),
                    });
                }
            }
        }
    }

    // ---- items ----

    /// Everything that is defined between two places.
    pub(super) fn rust_items(&self, start: usize, end: usize) {
        let mut at = start;
        while at < end {
            at = self.rust_item(at, end).max(at + 1);
        }
    }

    /// One item or sign, and where it goes on.
    fn rust_item(&self, start: usize, end: usize) -> usize {
        let first = self.line(start);
        let (mut at, derives) = self.rust_attributes(start, end);
        while let Some(word) = self.name(at).filter(|_| at < end) {
            match word {
                "pub" => {
                    at += 1;
                    if self.is(at, "(") {
                        at = self.close(at, end) + 1;
                    }
                }
                "default" | "unsafe" | "async" | "auto" | "safe" if self.name(at + 1).is_some() => {
                    at += 1
                }
                "const"
                    if matches!(self.name(at + 1), Some("fn" | "unsafe" | "async" | "extern")) =>
                {
                    at += 1
                }
                "extern" if self.what(at + 1) == Some(What::Text) => at += 2,
                _ => break,
            }
        }
        let Some(word) = self.name(at).filter(|_| at < end) else {
            // `extern "C" { … }`
            return if self.is(at, "{") { at + 1 } else { self.next(at, end) };
        };
        let name = self.name(at + 1);
        match (word, name) {
            ("fn", Some(_)) => {
                let head = self.rust_fn(at, end);
                let lines = (first, self.line(head.next.saturating_sub(1)));
                self.value(&head.name, head.returns, lines);
                head.next
            }
            ("struct" | "union" | "enum" | "trait", Some(name)) => {
                self.rust_def(word, name, at + 2, end, first, derives)
            }
            ("impl", _) => self.rust_impl(at + 1, end, first),
            ("type", Some(name)) => {
                let (params, next) = self.rust_params(at + 2, end);
                let over = self.find(next, end, |n| self.is(n, ";")).unwrap_or(end);
                if self.is(next, "=") {
                    let names = params.iter().map(|p| p.0.clone()).collect();
                    let of = self.with_params(params, || self.typ(next + 1, over));
                    let lines = (first, self.line(over));
                    let def = Def { lines, alias: Some(of), params: names, ..Def::default() };
                    self.define(name, def);
                }
                over + 1
            }
            ("const" | "static", Some(_)) => {
                let at = at + 1 + usize::from(self.is_name(at + 1, "mut"));
                let over = self.find(at, end, |n| self.is(n, ";")).unwrap_or(end);
                if let Some(name) = self.name(at).filter(|_| self.is(at + 1, ":")) {
                    let (of, _) = self.rust_type(at + 2, over);
                    self.value(name, Expr::Is(of), (first, self.line(over)));
                }
                over + 1
            }
            ("mod", Some(_)) if self.is(at + 2, "{") => {
                let close = self.close(at + 2, end);
                self.modules.set(self.modules.get() + 1);
                self.deeper(|| self.rust_items(at + 3, close));
                self.modules.set(self.modules.get() - 1);
                close + 1
            }
            ("macro_rules", _) if self.is(at + 1, "!") => self.next(at + 3, end),
            ("use" | "extern" | "mod", _) => {
                self.find(at, end, |n| self.is(n, ";")).unwrap_or(end) + 1
            }
            _ if self.rust_call(at, end) => {
                let open = self.find(at, end, |n| ["(", "{", "["].iter().any(|s| self.is(n, s)));
                let open = open.unwrap_or(at);
                let close = self.close(open, end);
                let name = self.all[open - 2].text;
                self.rust_made(name, first, open, close);
                close + 1
            }
            _ => at + 1,
        }
    }

    /// Whether a macro is called here: `shop::make! { … }`.
    fn rust_call(&self, mut at: usize, end: usize) -> bool {
        while self.name(at).is_some() && self.are(at + 1, "::") && at < end {
            at += 3;
        }
        self.name(at).is_some()
            && self.is(at + 1, "!")
            && ["(", "{", "["].iter().any(|s| self.is(at + 2, s))
    }

    /// What a macro makes: what its rules say, if they are known. Otherwise what looks like a
    /// definition in what it gets, as in `lazy_static! { static ref TOTAL: u8 = 1; }`.
    fn rust_made(&self, name: &str, first: usize, open: usize, close: usize) {
        const LEAVE: &[&str] = &["assert", "compile_error", "include", "println", "macro_rules"];
        if LEAVE.contains(&name) || self.made > 4 {
            return;
        }
        let Some(found) = (self.macros)(name) else {
            return self.rust_given(first, open, close);
        };
        let Some(new) = found.expand(self.inside(open, close)) else { return };
        let all = new.tokens(self.line(open));
        let mut inner = Reader::new(self.kind, &all, "", self.macros);
        inner.made = self.made + 1;
        inner.modules.set(self.modules.get());
        inner.own.replace(self.own.borrow().clone());
        inner.rust_items(0, all.len());
        let new = inner.out.into_inner();
        let lines = (first, self.line(close));
        let mut out = self.out.borrow_mut();
        let made = |one: &str| {
            let by = Some(name.to_string());
            let token = (open..close).find(|&n| self.is_name(n, one));
            Made { name: one.into(), line: token.map_or(first, |n| self.line(n)), by }
        };
        for (name, mut def) in new.types {
            def.lines = lines;
            def.parts.iter_mut().for_each(|p| p.lines = lines);
            out.made.push(made(&name));
            out.types.entry(name).or_insert(def);
        }
        for (name, (value, _)) in new.values {
            out.made.push(made(&name));
            out.values.entry(name).or_insert((value, lines));
        }
        out.impls.extend(new.impls.into_iter().map(|mut one| {
            one.lines = lines;
            one.parts.iter_mut().for_each(|p| p.lines = lines);
            one
        }));
    }

    fn rust_given(&self, first: usize, open: usize, close: usize) {
        let mut at = open + 1;
        while at < close {
            let start = at;
            let word = self.name(at);
            let mut next = at + 1;
            // `static ref` of `lazy_static!`, and `struct` of `bitflags!`.
            while matches!(self.name(next), Some("ref" | "mut")) {
                next += 1;
            }
            match (word, self.name(next)) {
                (Some("static" | "const"), Some(name)) if self.is(next + 1, ":") => {
                    let over = self.find(next, close, |n| self.is(n, ";")).unwrap_or(close);
                    let to = self.find(next, over, |n| self.is(n, "=")).unwrap_or(over);
                    let of = self.typ(next + 2, to);
                    self.value(name, Expr::Is(of), (first, self.line(over)));
                    let line = self.line(next);
                    self.out.borrow_mut().made.push(Made { name: name.into(), line, by: None });
                    at = over + 1;
                }
                (
                    Some("struct" | "enum" | "fn" | "trait" | "type" | "impl" | "mod"),
                    Some(name),
                ) => {
                    let known =
                        |o: &Outline| o.types.contains_key(name) || o.values.contains_key(name);
                    let before = known(&self.out.borrow());
                    at = self.rust_item(at, close).max(at + 1);
                    let mut out = self.out.borrow_mut();
                    if !before && known(&out) {
                        out.made.push(Made { name: name.into(), line: self.line(next), by: None });
                        if let Some(def) = out.types.get_mut(name) {
                            def.open = true;
                        }
                    }
                }
                _ => at = self.next(at, close),
            }
            debug_assert!(at > start);
        }
    }

    /// After the attributes, with what is derived, and in which line.
    fn rust_attributes(&self, start: usize, end: usize) -> (usize, Vec<(String, usize)>) {
        let (mut at, mut out) = (start, Vec::new());
        while self.is(at, "#") && at < end {
            let open = at + 1 + usize::from(self.is(at + 1, "!"));
            if !self.is(open, "[") {
                break;
            }
            let close = self.close(open, end);
            // Also in `cfg_attr(feature = "x", derive(Clone))`.
            for n in open..close {
                if self.is_name(n, "derive") && self.is(n + 1, "(") {
                    for (_, b) in self.split(n + 2, self.close(n + 1, close), ",") {
                        out.extend(
                            self.name(b - 1).map(|name| (name.to_string(), self.line(b - 1))),
                        );
                    }
                }
            }
            at = close + 1;
        }
        (at, out)
    }

    /// `struct`, `enum`, `union` and `trait`, after their name.
    fn rust_def(
        &self,
        word: &str,
        name: &str,
        at: usize,
        end: usize,
        first: usize,
        derives: Vec<(String, usize)>,
    ) -> usize {
        let (mut params, next) = self.rust_params(at, end);
        let is_end = |n: usize| self.is(n, "{") || self.is(n, ";");
        let body = self.find(next, end, is_end).unwrap_or(end);
        self.rust_where(next, body, &mut params);
        let names: Vec<String> = params.iter().map(|p| p.0.clone()).collect();
        let close = if self.is(body, "{") { self.close(body, end) } else { body };
        let lines = (first, self.line(close));
        let mut def = Def { lines, params: names.clone(), ..Def::default() };
        for (one, line) in &derives {
            def.parts.extend(derived(one, *line, name, &names));
        }
        if let Some((_, line)) = derives.iter().find(|d| d.0 == "Builder") {
            // `CartBuilder` of derive_builder.
            let builder = format!("{name}Builder");
            let made = Made { name: builder.clone(), line: *line, by: None };
            self.out.borrow_mut().made.push(made);
            self.define(&builder, Def { lines: (*line, *line), open: true, ..Def::default() });
        }
        self.with_params(params.clone(), || match word {
            "trait" => {
                if self.is(next, ":") {
                    let to = self.find(next, body, |n| self.is_name(n, "where")).unwrap_or(body);
                    def.above.push(self.typ(next + 1, to));
                }
                let own = self.own.replace(Type::Named(vec![name.into()], vec![]));
                def.parts.extend(self.deeper(|| self.rust_parts(body + 1, close)));
                self.own.replace(own);
            }
            "enum" => {
                for (a, b) in self.split(body + 1, close, ",") {
                    self.rust_variant(name, a, b, &mut def);
                }
            }
            _ if self.is(body, "{") => def.parts.extend(self.rust_fields(body + 1, close)),
            _ => {
                if let Some(open) = (next..body).find(|&n| self.is(n, "(")) {
                    def.parts.extend(self.rust_tuple(open + 1, self.close(open, body)));
                }
            }
        });
        self.define(name, def);
        close + 1
    }

    fn rust_variant(&self, of: &str, a: usize, b: usize, def: &mut Def) {
        let (at, _) = self.rust_attributes(a, b);
        let Some(name) = self.name(at).filter(|_| at < b) else { return };
        let params = def.params.iter().map(|p| Type::Param(p.clone(), None)).collect();
        let this = Expr::Is(Type::Named(vec![of.into()], params));
        let lines = (self.line(a), self.line(b - 1));
        let parts = if self.is(at + 1, "(") {
            self.rust_tuple(at + 2, self.close(at + 1, b))
        } else if self.is(at + 1, "{") {
            self.rust_fields(at + 2, self.close(at + 1, b))
        } else {
            vec![]
        };
        let value = if self.is(at + 1, "(") { Expr::Fun(Box::new(this)) } else { this };
        def.parts.push(Part { name: name.into(), lines, value, set: false });
        let params = def.params.clone();
        let alone = Def { lines, parts, params, ..Def::default() };
        self.out.borrow_mut().types.entry(format!("{of}::{name}")).or_insert(alone);
    }

    fn rust_fields(&self, start: usize, end: usize) -> Vec<Part> {
        let mut out = Vec::new();
        for (a, b) in self.split(start, end, ",") {
            let (mut at, _) = self.rust_attributes(a, b);
            if self.is_name(at, "pub") {
                at += 1;
                at = if self.is(at, "(") { self.close(at, b) + 1 } else { at };
            }
            if let Some(name) = self.name(at).filter(|_| self.is(at + 1, ":") && at + 2 < b) {
                let value = Expr::Is(self.typ(at + 2, b));
                let lines = (self.line(a), self.line(b - 1));
                out.push(Part { name: name.into(), lines, value, set: false });
            }
        }
        out
    }

    fn rust_tuple(&self, start: usize, end: usize) -> Vec<Part> {
        let mut out = Vec::new();
        for (n, (a, b)) in self.split(start, end, ",").into_iter().enumerate() {
            let (mut at, _) = self.rust_attributes(a, b);
            if self.is_name(at, "pub") {
                at += 1;
                at = if self.is(at, "(")
                    && at + 1 < b
                    && matches!(self.name(at + 1), Some("crate" | "super" | "in" | "self"))
                {
                    self.close(at, b) + 1
                } else {
                    at
                };
            }
            let value = Expr::Is(self.typ(at, b));
            let lines = (self.line(a), self.line(b - 1));
            out.push(Part { name: n.to_string(), lines, value, set: false });
        }
        out
    }

    fn rust_impl(&self, at: usize, end: usize, first: usize) -> usize {
        let (mut params, next) = self.rust_params(at, end);
        let Some(body) = self.find(next, end, |n| self.is(n, "{") || self.is(n, ";")) else {
            return end;
        };
        let close = if self.is(body, "{") { self.close(body, end) } else { body };
        self.rust_where(next, body, &mut params);
        let names = params.iter().map(|p| p.0.clone()).collect();
        self.with_params(params, || {
            let (one, after) = self.rust_type(next, body);
            let (by, of) = match self.is_name(after, "for") {
                true => (Some(one), self.rust_type(after + 1, body).0),
                false => (None, one),
            };
            let own = self.own.replace(of.clone());
            // `type Item = Cart;` counts for all that is in there.
            let mut types = Vec::new();
            let mut at = body + 1;
            while at < close {
                if self.is_name(at, "type") && self.is(at + 2, "=") {
                    let over = self.find(at, close, |n| self.is(n, ";")).unwrap_or(close);
                    let key = format!("Self::{}", self.all[at + 1].text);
                    types.push((key, Some(self.typ(at + 3, over))));
                    at = over;
                }
                at = self.next(at, close);
            }
            let mut parts = self
                .with_params(types.clone(), || self.deeper(|| self.rust_parts(body + 1, close)));
            // What `Deref` leads to, and what an iterator gives.
            parts.extend(types.into_iter().filter_map(|(name, of)| {
                let name = name.trim_start_matches("Self::").to_string();
                Some(Part { name, lines: (first, first), value: Expr::Itself(of?), set: false })
            }));
            self.own.replace(own);
            let lines = (first, self.line(close));
            let one = Impl { of, by, lines, parts, params: names };
            self.out.borrow_mut().impls.push(one);
        });
        close + 1
    }

    /// What an `impl` or a trait has.
    fn rust_parts(&self, start: usize, end: usize) -> Vec<Part> {
        let mut out = Vec::new();
        let mut at = start;
        while at < end {
            let first = at;
            let (next, _) = self.rust_attributes(at, end);
            at = next;
            // A macro makes methods, too.
            if self.rust_call(at, end) {
                let open =
                    at + 2 + (at..end).take_while(|&n| !self.is(n, "!")).count().saturating_sub(1);
                let close = self.close(open, end);
                if let Some(new) = (self.macros)(self.all[open - 2].text)
                    .and_then(|m| m.expand(self.inside(open, close)))
                    && self.made < 5
                {
                    let all = new.tokens(self.line(open));
                    let mut inner = Reader::new(self.kind, &all, "", self.macros);
                    inner.made = self.made + 1;
                    inner.own.replace(self.own.borrow().clone());
                    let lines = (self.line(first), self.line(close));
                    let parts = self.deeper(|| inner.rust_parts(0, all.len()));
                    out.extend(parts.into_iter().map(|p| Part { lines, ..p }));
                }
                at = close + 1;
                continue;
            }
            let word = (at..end.min(at + 12)).find(|&n| {
                !matches!(
                    self.name(n),
                    Some(
                        "pub"
                            | "crate"
                            | "super"
                            | "default"
                            | "unsafe"
                            | "async"
                            | "extern"
                            | "in"
                    )
                ) && !(self.is_name(n, "const")
                    && matches!(self.name(n + 1), Some("fn" | "unsafe" | "async" | "extern")))
                    && !self.is(n, "(")
                    && !self.is(n, ")")
                    && self.what(n) != Some(What::Text)
            });
            let at_word = word.unwrap_or(at);
            match (self.name(at_word), self.name(at_word + 1)) {
                (Some("fn"), Some(_)) => {
                    let head = self.rust_fn(at_word, end);
                    let lines = (self.line(first), self.line(head.next.saturating_sub(1)));
                    out.push(Part { name: head.name, lines, value: head.returns, set: false });
                    at = head.next.max(at + 1);
                }
                (Some("const"), Some(name)) => {
                    let over = self.find(at_word, end, |n| self.is(n, ";")).unwrap_or(end);
                    let (of, _) = self.rust_type(at_word + 3, over);
                    let lines = (self.line(first), self.line(over));
                    out.push(Part { name: name.into(), lines, value: Expr::Is(of), set: false });
                    at = over + 1;
                }
                _ => at = self.next(at_word, end).max(at + 1),
            }
        }
        out
    }

    /// A function from its `fn`, with everything in it.
    fn rust_fn(&self, at: usize, end: usize) -> Head {
        let name = self.name(at + 1).unwrap_or_default().to_string();
        let is_async = at > 0
            && (self.is_name(at - 1, "async")
                || self.is_name(at - 1, "unsafe") && at > 1 && self.is_name(at - 2, "async"));
        let (mut params, open) = self.rust_params(at + 2, end);
        if !self.is(open, "(") {
            return Head { name, returns: Expr::Unknown, next: open.max(at + 2) };
        }
        let close = self.close(open, end);
        let body = self.find(close + 1, end, |n| self.is(n, "{") || self.is(n, ";"));
        let body = body.unwrap_or(end);
        self.rust_where(close + 1, body, &mut params);
        let over = if self.is(body, "{") { self.close(body, end) } else { body };
        let returns = self.with_params(params, || {
            let scope = (body, over);
            for (n, (a, b)) in self.split(open + 1, close, ",").into_iter().enumerate() {
                let (a, _) = self.rust_attributes(a, b);
                if n == 0
                    && let Some(own) = (a..b).find(|&n| self.is_name(n, "self"))
                    && !self.is(own + 1, ":")
                {
                    let own = self.own.borrow().clone();
                    self.bind("self", scope, scope, body, Expr::Is(own), true);
                    continue;
                }
                let Some(colon) = self.find(a, b, |n| {
                    self.is(n, ":") && !self.are(n, "::") && !(n > 0 && self.are(n - 1, "::"))
                }) else {
                    continue;
                };
                let of = Expr::Is(self.typ(colon + 1, b));
                self.rust_pattern(a, colon, of, scope, body);
            }
            let returns = match self.are(close + 1, "->") {
                true => {
                    let to =
                        self.find(close + 3, body, |n| self.is_name(n, "where")).unwrap_or(body);
                    Expr::Is(self.typ(close + 3, to))
                }
                false => Expr::Is(Type::Tuple(vec![])),
            };
            if self.is(body, "{") && self.made == 0 {
                self.deeper(|| self.rust_body(body + 1, over));
            }
            returns
        });
        let returns =
            if is_async { Expr::Later(Box::new(returns)) } else { Expr::Fun(Box::new(returns)) };
        Head { name, returns, next: over + 1 }
    }

    // ---- in functions ----

    /// The names that get a value between two places.
    fn rust_body(&self, start: usize, end: usize) {
        // The blocks around a place.
        let mut blocks: Vec<Lines> = vec![(start, end)];
        let mut at = start;
        while at < end {
            while blocks.len() > 1 && blocks[blocks.len() - 1].1 <= at {
                blocks.pop();
            }
            let block = *blocks.last().expect("one stays");
            if self.is(at, "{") {
                blocks.push((at + 1, self.close(at, end)));
            } else if self.is(at, "|") && self.rust_begins(at) {
                let (_, next) = self.rust_closure(at, block.1);
                at = next.max(at + 1);
                continue;
            }
            match self.name(at) {
                Some("fn") if self.name(at + 1).is_some() => {
                    let head = self.rust_fn(at, end);
                    self.bind(&head.name, block, block, block.0, head.returns, true);
                    at = head.next.max(at + 1);
                    continue;
                }
                Some("struct" | "enum" | "impl" | "trait" | "union") if self.starts(at) => {
                    at = self.rust_item(at, end).max(at + 1);
                    continue;
                }
                Some("const" | "static") if self.is(at + 2, ":") => {
                    if let Some(name) = self.name(at + 1) {
                        let (of, _) = self.rust_type(at + 3, block.1);
                        self.bind(name, block, block, block.0, Expr::Is(of), true);
                    }
                }
                Some("let") => self.rust_let(at, block, end),
                Some("for") if self.starts(at) || self.is(at.wrapping_sub(1), ":") => {
                    let is_in = |n| self.is_name(n, "in");
                    let is_open = |n| self.is(n, "{");
                    if let Some(to) = self.find(at + 1, block.1, is_in)
                        && let Some(open) = self.find(to + 1, block.1, is_open)
                    {
                        let of = Expr::Item(Box::new(self.expr(to + 1, open)));
                        let scope = (open, self.close(open, block.1));
                        self.rust_pattern(at + 1, to, of, scope, open);
                    }
                }
                Some("match") => {
                    if let Some(open) = self.find(at + 1, block.1, |n| self.is(n, "{")) {
                        let of = self.expr(at + 1, open);
                        self.rust_arms(open, self.close(open, block.1), &of);
                    }
                }
                _ => {}
            }
            at += 1;
        }
    }

    /// Whether a statement can begin here.
    fn starts(&self, at: usize) -> bool {
        at == 0
            || [";", "{", "}", "]", ")"].iter().any(|s| self.is(at - 1, s))
            || matches!(self.name(at - 1), Some("pub" | "unsafe"))
    }

    /// `let a = b;`, `if let Some(a) = b {`, `let Some(a) = b else {`
    fn rust_let(&self, at: usize, block: Lines, end: usize) {
        let conditional = at > 0
            && (matches!(self.name(at - 1), Some("if" | "while"))
                || self.is(at - 1, "&") && self.rust_in_condition(at));
        let stops = |n: usize| self.is(n, ";") || self.is(n, "=") && !self.rust_compares(n);
        let Some(to) = self.find(at + 1, block.1, stops) else { return };
        let colon =
            |n: usize| self.is(n, ":") && !self.are(n, "::") && !(n > 0 && self.are(n - 1, "::"));
        let colon = self.find(at + 1, to, colon);
        let is_end = |n: usize| match conditional {
            true => self.is(n, "{") && !self.rust_is_literal(n) || self.are(n, "&&"),
            false => self.is(n, ";") || self.is_name(n, "else") && !self.is(n - 1, "}"),
        };
        let over = if self.is(to, "=") { self.find(to + 1, block.1, is_end) } else { Some(to) };
        let over = over.unwrap_or(block.1);
        let value = match colon {
            Some(colon) => {
                let of = self.typ(colon + 1, to);
                // `let all: Vec<_> = …`
                if of == Type::Unknown { self.expr(to + 1, over) } else { Expr::Is(of) }
            }
            None if self.is(to, "=") => self.expr(to + 1, over),
            None => self.rust_set_later(at + 1, to, block.1),
        };
        let scope = if conditional {
            let mut open = over;
            // Past the other conditions.
            while open < block.1 && !(self.is(open, "{") && !self.rust_is_literal(open)) {
                open = self.next(open, block.1);
            }
            (over, self.close(open, end))
        } else {
            (over, block.1)
        };
        self.rust_pattern(at + 1, colon.unwrap_or(to), value, scope, over);
    }

    /// Whether the `&&` before a `let` goes on an `if let … && let …`.
    fn rust_in_condition(&self, at: usize) -> bool {
        (at.saturating_sub(300)..at)
            .rev()
            .take_while(|&n| !self.is(n, ";") && !self.is(n, "}"))
            .any(|n| matches!(self.name(n), Some("if" | "while")))
    }

    fn rust_compares(&self, at: usize) -> bool {
        self.are(at, "==")
            || self.are(at, "=>")
            || at > 0
                && self.all[at].close
                && ["=", "!", "<", ">", "."].iter().any(|s| self.is(at - 1, s))
    }

    /// `let cart; … cart = Cart::new();`
    fn rust_set_later(&self, name: usize, to: usize, end: usize) -> Expr {
        let Some(name) = self.name(to.saturating_sub(1)).filter(|_| to > name) else {
            return Expr::Unknown;
        };
        let end = end.min(to + 2000);
        let set = (to..end)
            .find(|&n| self.is_name(n, name) && self.is(n + 1, "=") && !self.rust_compares(n + 1));
        let Some(set) = set else { return Expr::Unknown };
        let over = self.find(set + 2, end, |n| self.is(n, ";") || self.is(n, "}")).unwrap_or(end);
        self.expr(set + 2, over)
    }

    /// Binds the names in a pattern to what they are of a value.
    fn rust_pattern(&self, start: usize, end: usize, of: Expr, scope: Lines, at: usize) {
        self.deeper(|| self.rust_pattern_here(start, end, of, scope, at));
    }

    fn rust_pattern_here(&self, mut start: usize, end: usize, of: Expr, scope: Lines, at: usize) {
        let end = self.find(start, end, |n| self.is(n, "|") && n > start).unwrap_or(end);
        while start < end
            && (self.is(start, "&")
                || self.is(start, "|")
                || matches!(self.name(start), Some("ref" | "mut" | "box")))
        {
            start += 1;
        }
        if start >= end {
            return;
        }
        if self.is(start, "(") {
            let parts = self.split(start + 1, self.close(start, end), ",");
            if let ([(a, b)], false) = (&parts[..], self.is(self.close(start, end) - 1, ",")) {
                return self.rust_pattern(*a, *b, of, scope, at);
            }
            for (n, (a, b)) in parts.into_iter().enumerate() {
                if self.are(a, "..") {
                    break;
                }
                self.rust_pattern(a, b, Expr::Part(Box::new(of.clone()), n), scope, at);
            }
            return;
        }
        if self.is(start, "[") {
            for (a, b) in self.split(start + 1, self.close(start, end), ",") {
                let item = Expr::Item(Box::new(of.clone()));
                self.rust_pattern(a, b, item, scope, at);
            }
            return;
        }
        let Some(first) = self.name(start) else { return };
        if self.is(start + 1, "@") {
            self.bind(first, scope, scope, at, of.clone(), true);
            return self.rust_pattern(start + 2, end, of, scope, at);
        }
        let (mut path, mut next) = (vec![first.to_string()], start + 1);
        while self.are(next, "::") && self.name(next + 2).is_some() {
            path.push(self.all[next + 2].text.into());
            next += 3;
        }
        let this = || Expr::Is(self.type_named(path.clone(), vec![]));
        if self.is(next, "(") && next < end {
            let parts = self.split(next + 1, self.close(next, end), ",");
            for (n, (a, b)) in parts.into_iter().enumerate() {
                if self.are(a, "..") {
                    break;
                }
                let part = match &path[path.len() - 1][..] {
                    "Some" | "Ok" | "Ready" if n == 0 => Expr::Inner(Box::new(of.clone())),
                    "Err" if n == 0 => Expr::Fail(Box::new(of.clone())),
                    _ => Expr::Member(Box::new(this()), n.to_string()),
                };
                self.rust_pattern(a, b, part, scope, at);
            }
        } else if self.is(next, "{") && next < end {
            for (a, b) in self.split(next + 1, self.close(next, end), ",") {
                let mut name = a;
                while matches!(self.name(name), Some("ref" | "mut")) {
                    name += 1;
                }
                let Some(field) = self.name(name) else { continue };
                let part = Expr::Member(Box::new(this()), field.into());
                if self.is(name + 1, ":") {
                    self.rust_pattern(name + 2, b, part, scope, at);
                } else {
                    self.bind(field, scope, scope, at, part, true);
                }
            }
        } else if path.len() == 1 && next >= end && !first.starts_with(char::is_uppercase) {
            self.bind(first, scope, scope, at, of, true);
        }
    }

    /// The arms of a `match`.
    fn rust_arms(&self, open: usize, close: usize, of: &Expr) {
        let mut at = open + 1;
        while at < close {
            let Some(arrow) = self.find(at, close, |n| self.are(n, "=>")) else { break };
            let guard = self.find(at, arrow, |n| self.is_name(n, "if")).unwrap_or(arrow);
            let body = arrow + 2;
            let over = match self.is(body, "{") {
                true => self.close(body, close) + 1,
                false => self.find(body, close, |n| self.is(n, ",")).unwrap_or(close),
            };
            self.rust_pattern(at, guard, of.clone(), (guard, over), guard);
            at = over + usize::from(self.is(over, ","));
            at = at.max(arrow + 2);
        }
    }

    /// Whether a `|` begins a function and is no "or".
    fn rust_begins(&self, at: usize) -> bool {
        at == 0
            || ["(", ",", "=", "{", ";", ":", "|"].iter().any(|s| self.is(at - 1, s))
                && !(self.is(at - 1, "|") && self.all[at].close)
            || matches!(self.name(at - 1), Some("move" | "return" | "else" | "in" | "async"))
            || self.is(at - 1, ">") && at > 1 && self.is(at - 2, "=")
    }

    /// `|a, b| a + b` from its first `|`: what it is, and where its names end. What it gets is
    /// said by the method that takes it.
    fn rust_closure(&self, at: usize, end: usize) -> (Expr, usize) {
        let close = if self.are(at, "||") {
            at + 1
        } else {
            match self.find(at + 1, end, |n| self.is(n, "|")) {
                Some(close) => close,
                None => return (Expr::Unknown, at + 1),
            }
        };
        let mut body = close + 1;
        let mut value = None;
        if self.are(body, "->") {
            let (of, next) = self.rust_type(body + 2, end);
            (value, body) = (Some(Expr::Is(of)), next);
        }
        let is_end = |n: usize| self.is(n, ",") || self.is(n, ";");
        let over = match self.is(body, "{") {
            true => self.close(body, end) + 1,
            false => self.find(body, end, is_end).unwrap_or(end),
        };
        // A bracket that closes around it ends it, too.
        let before = at - usize::from(at > 0 && self.is_name(at - 1, "move"));
        let called = || {
            let open = (0..before)
                .rev()
                .take(200)
                .find(|&n| self.is(n, "(") && self.pair[n] != NONE && self.pair[n] >= at)?;
            let mut dot = open.checked_sub(1)?;
            if self.is(dot, ">") {
                dot = self.angle_back(dot, 0)?.checked_sub(3)?;
            }
            let name = self.name(dot)?;
            (dot > 1 && self.is(dot - 1, ".")).then_some((name, dot - 2))
        };
        let method = called();
        let receiver = method.map(|(name, before)| {
            let (of, from) = self.chain(before, 0);
            (name, if from == NONE { Expr::Unknown } else { of })
        });
        for (n, (a, b)) in self.split(at + 1, close, ",").into_iter().enumerate() {
            let colon = |n: usize| {
                self.is(n, ":") && !self.are(n, "::") && !(n > 0 && self.are(n - 1, "::"))
            };
            let colon = self.find(a, b, colon);
            let of = match (colon, &receiver) {
                (Some(colon), _) if !self.is_name(colon + 1, "_") => {
                    Expr::Is(self.typ(colon + 1, b))
                }
                (_, Some((method, of))) => {
                    Expr::Handed(Box::new(of.clone()), method.to_string(), n)
                }
                _ => Expr::Unknown,
            };
            self.rust_pattern(a, colon.unwrap_or(b), of, (close, over), close);
        }
        let value = value.unwrap_or_else(|| self.expr(body, over));
        (Expr::Fun(Box::new(value)), close + 1)
    }

    // ---- expressions ----

    pub(super) fn rust_expr(&self, start: usize, end: usize) -> Option<Expr> {
        match self.name(start) {
            Some("move") => return self.rust_expr(start + 1, end),
            Some("if") => return Some(self.rust_if(start, end)),
            Some("match") => {
                let open = self.find(start + 1, end, |n| self.is(n, "{"))?;
                let close = self.close(open, end);
                return (close + 1 >= end).then(|| self.rust_match(open, close));
            }
            Some("unsafe" | "loop") if self.is(start + 1, "{") => {
                return Some(self.rust_block(start + 1, end));
            }
            Some("async") => {
                let open = self.find(start, end, |n| self.is(n, "{"))?;
                let value = self.rust_block(open, end);
                return Some(Expr::Wrap("Future", Box::new(value)));
            }
            Some("return" | "break" | "continue") => return Some(Expr::Nothing),
            _ => {}
        }
        if self.is(start, "|") {
            return Some(self.rust_returns(start, end));
        }
        if self.is(start, "{") && self.close(start, end) + 1 >= end {
            return Some(self.rust_block(start, end));
        }
        let mut sum = None;
        let mut at = start;
        while at < end {
            let before = at > start && self.is_value(at - 1);
            if self.is_name(at, "as") {
                return Some(Expr::Is(self.typ(at + 1, end)));
            }
            if self.are(at, "::") && self.is(at + 2, "<") {
                at = self.angle(at + 2, end).map_or(end, |n| n + 1);
                continue;
            }
            if self.is(at, "<") && at == start {
                // `<T as Sum>::new()`
                return Some(Expr::Unknown);
            }
            if self.are(at, "..") && !(at > 0 && self.are(at - 1, "..")) {
                return Some(is("Range"));
            }
            if before
                && (self.are(at, "&&")
                    || self.are(at, "||")
                    || self.are(at, "==")
                    || self.are(at, "!="))
            {
                return Some(is("bool"));
            }
            if before
                && (self.is(at, "<") || self.is(at, ">"))
                && !self.are(at, "<<")
                && !self.are(at, ">>")
            {
                return Some(is("bool"));
            }
            if before
                && ["+", "-", "*", "/", "%", "&", "|", "^", "<", ">"].iter().any(|s| self.is(at, s))
            {
                sum.get_or_insert(at);
            }
            if before && self.is(at, "=") && !self.rust_compares(at) {
                return Some(Expr::Nothing);
            }
            at = self.next(at, end);
        }
        sum.map(|at| Expr::Sum(Box::new(self.expr(start, at))))
    }

    /// What a closure returns, without noting its names once more.
    fn rust_returns(&self, at: usize, end: usize) -> Expr {
        let close = if self.are(at, "||") {
            Some(at + 1)
        } else {
            self.find(at + 1, end, |n| self.is(n, "|"))
        };
        let Some(close) = close else { return Expr::Unknown };
        let body = close + 1;
        let value = if self.are(body, "->") {
            Expr::Is(self.rust_type(body + 2, end).0)
        } else {
            self.expr(body, end)
        };
        Expr::Fun(Box::new(value))
    }

    /// The last value in a block.
    fn rust_block(&self, open: usize, end: usize) -> Expr {
        let close = self.close(open, end);
        let mut from = open + 1;
        let mut at = from;
        while at < close {
            if self.is(at, ";") {
                from = at + 1;
            } else if self.is(at, "{") && self.close(at, close) + 1 < close {
                let next = self.close(at, close) + 1;
                // `if a { … } b`: a statement of its own.
                let goes_on = self.is(next, ".")
                    || self.is(next, "?")
                    || self.is_name(next, "else")
                    || self.is(next, ")")
                    || self.is(next, ",")
                    || self.is(next, ";");
                let is_statement = matches!(
                    self.name(from),
                    Some("if" | "for" | "while" | "match" | "loop" | "unsafe")
                );
                if !goes_on && is_statement {
                    from = next;
                }
            }
            at = self.next(at, close);
        }
        let (from, _) = self.rust_attributes(from, close);
        if from >= close { Expr::Is(Type::Tuple(vec![])) } else { self.expr(from, close) }
    }

    fn rust_if(&self, start: usize, end: usize) -> Expr {
        let mut all = Vec::new();
        let mut at = start;
        while self.is_name(at, "if") && at < end {
            let is_open = |n: usize| self.is(n, "{") && !self.rust_is_literal(n);
            let Some(open) = self.find(at + 1, end, is_open) else { return Expr::Unknown };
            all.push(self.rust_block(open, end));
            at = self.close(open, end) + 1;
            if !self.is_name(at, "else") {
                break;
            }
            at += 1;
            if self.is(at, "{") {
                all.push(self.rust_block(at, end));
                at = self.close(at, end) + 1;
                break;
            }
        }
        // `if a { b } else { c }.d()` is no value of these.
        if at < end { Expr::Unknown } else { Expr::Either(all) }
    }

    fn rust_match(&self, open: usize, close: usize) -> Expr {
        let mut all = Vec::new();
        let mut at = open + 1;
        while at < close && all.len() < 12 {
            let Some(arrow) = self.find(at, close, |n| self.are(n, "=>")) else { break };
            let body = arrow + 2;
            let over = match self.is(body, "{") && !self.is(self.close(body, close) + 1, ".") {
                true => self.close(body, close) + 1,
                false => self.find(body, close, |n| self.is(n, ",")).unwrap_or(close),
            };
            let value = self.expr(body, over);
            if !all.contains(&value) {
                all.push(value);
            }
            at = (over + usize::from(self.is(over, ","))).max(arrow + 2);
        }
        Expr::Either(all)
    }

    /// Whether a `{` comes after a type: `Cart {`. After `if a == MAX {` nobody could tell, so only
    /// what is written like a type counts.
    fn rust_is_literal(&self, open: usize) -> bool {
        matches!(self.rust_literal(open, 0).0, Expr::New(_))
    }

    pub(super) fn rust_literal(&self, open: usize, start: usize) -> (Expr, usize) {
        let unknown = (Expr::Unknown, NONE);
        let Some(mut last) = open.checked_sub(1).filter(|l| *l >= start) else { return unknown };
        if self.is(last, ">") {
            let Some(from) = self.angle_back(last, start) else { return unknown };
            let colons = from >= 2 && self.are(from - 2, "::");
            let Some(before) = from.checked_sub(if colons { 3 } else { 1 }) else { return unknown };
            last = before;
        }
        let Some(name) = self.name(last) else { return unknown };
        let like_type = name.starts_with(char::is_uppercase)
            && (name.len() == 1 || name.chars().any(char::is_lowercase));
        if !like_type {
            return unknown;
        }
        let (value, from) = self.rust_name(last, start);
        let before = from.checked_sub(1);
        // `impl Cart {`, `-> Cart {`, `for Cart {`
        let no_value = before.is_some_and(|b| {
            matches!(
                self.name(b),
                Some(
                    "impl"
                        | "for"
                        | "struct"
                        | "enum"
                        | "trait"
                        | "union"
                        | "mod"
                        | "dyn"
                        | "as"
                        | "where"
                )
            ) || b > 0 && self.are(b - 1, "->")
                || self.is(b, "+")
                || self.is(b, ":") && !self.rust_colon_is_value(b)
                || self.is(b, "&") && b > 1 && self.are(b - 2, "->")
                || self.is(b, ">") && b > 0 && !self.is(b - 1, "=")
        });
        if no_value { unknown } else { (Expr::New(Box::new(value)), from) }
    }

    /// Whether a value follows a `:`, as in `Shop { cart: Cart { … } }`, and no type or bound.
    fn rust_colon_is_value(&self, colon: usize) -> bool {
        let mut depth = 0;
        for at in (colon.saturating_sub(400)..colon).rev() {
            match self.all[at].text {
                "}" | ")" | "]" if self.what(at) == Some(What::Sign) => depth += 1,
                "{" if self.what(at) == Some(What::Sign) && depth == 0 => return true,
                "{" | "(" | "[" if self.what(at) == Some(What::Sign) => {
                    if depth == 0 {
                        return false;
                    }
                    depth -= 1;
                }
                ";" if depth == 0 => return false,
                _ => {}
            }
        }
        false
    }

    /// A name with the modules before it.
    pub(super) fn rust_name(&self, end: usize, start: usize) -> (Expr, usize) {
        let (mut path, mut args) = (vec![self.all[end].text.to_string()], vec![]);
        let mut from = end;
        while from >= start + 3 && self.are(from - 2, "::") {
            let mut before = from - 3;
            if self.is(before, ">") {
                let Some(open) = self.angle_back(before, start) else {
                    return (Expr::Unknown, NONE);
                };
                args = self.types(open + 1, before);
                let colons = open >= start + 3 && self.are(open - 2, "::");
                if !colons && (open == start || self.name(open - 1).is_none()) {
                    // `<Cart>::new`, `<Cart as Sum>::add`
                    let of = self.rust_qualified(open, before);
                    let value = Expr::Itself(of);
                    let mut value = value;
                    for name in &path {
                        value = Expr::Member(Box::new(value), name.clone());
                    }
                    return (value, open);
                }
                before = open - if colons { 3 } else { 1 };
            }
            let Some(name) = self.name(before) else { break };
            path.insert(0, name.into());
            from = before;
        }
        if path.len() == 1 {
            let name = self.all[end].text;
            if self.is_keyword(name) {
                return (Expr::Unknown, NONE);
            }
            let value = match name {
                "None" => Expr::Nothing,
                "Self" => Expr::Itself(self.own_at(end)),
                _ => self.plain(name, end),
            };
            return (value, from);
        }
        if path[0] == "Self" {
            let mut value = Expr::Itself(self.own_at(end));
            for name in &path[1..] {
                value = Expr::Member(Box::new(value), name.clone());
            }
            return (value, from);
        }
        let value = Expr::Name(self.rust_path(path), if self.made > 0 { NONE } else { end });
        (if args.is_empty() { value } else { Expr::With(Box::new(value), args) }, from)
    }

    /// What `Self` is at a place. While all is read it is known, but not later, for single uses.
    fn own_at(&self, at: usize) -> Type {
        let own = self.own.borrow().clone();
        if own != Type::Unknown {
            return own;
        }
        match self.out.borrow().named("self", at) {
            Some(Expr::Is(of)) => of,
            _ => self.rust_own_around(at),
        }
    }

    /// The type of the `impl` around a place.
    fn rust_own_around(&self, at: usize) -> Type {
        let mut open = at;
        let mut tries = 0;
        while open > 0 && tries < 200_000 {
            open -= 1;
            tries += 1;
            if self.pair[open] != NONE && self.pair[open] < open {
                open = self.pair[open];
                continue;
            }
            if !self.is(open, "{") {
                continue;
            }
            let from =
                (0..open).rev().take(80).take_while(|&n| !self.is(n, ";") && !self.is(n, "}"));
            let Some(word) = from
                .into_iter()
                .find(|&n| matches!(self.name(n), Some("impl" | "trait")) && self.starts(n))
            else {
                continue;
            };
            let after = if self.is_name(word, "trait") {
                word + 1
            } else {
                self.rust_params(word + 1, open).1
            };
            let (one, next) = self.rust_type(after, open);
            return if self.is_name(next, "for") { self.rust_type(next + 1, open).0 } else { one };
        }
        Type::Unknown
    }

    /// What is before the `::` of a name, if it can be a type.
    pub(super) fn rust_before(&self, at: usize) -> Option<Expr> {
        let before = at.checked_sub(3)?;
        if self.is(before, ">") {
            let open = self.angle_back(before, 0)?;
            let colons = open >= 3 && self.are(open - 2, "::");
            if open == 0 || !colons && self.name(open - 1).is_none() {
                return Some(Expr::Itself(self.rust_qualified(open, before)));
            }
            let last = open - if colons { 3 } else { 1 };
            return Some(self.rust_name(last, 0).0);
        }
        let name = self.name(before)?;
        // Modules are followed as paths.
        let is_type = name.starts_with(char::is_uppercase) || is_basic(name);
        let in_use = (0..before)
            .rev()
            .take(60)
            .take_while(|&n| !self.is(n, ";"))
            .any(|n| self.is_name(n, "use"));
        (is_type && !in_use).then(|| self.rust_name(before, 0).0)
    }

    /// `Cart` in `<Cart as Sum>`, between the signs.
    fn rust_qualified(&self, open: usize, close: usize) -> Type {
        let to = self.find(open + 1, close, |n| self.is_name(n, "as")).unwrap_or(close);
        self.typ(open + 1, to)
    }

    pub(super) fn rust_macro(&self, name: usize, open: usize, close: usize) -> Expr {
        match self.all[name].text {
            "vec" => self.list(open, close),
            "dbg" => self.expr(open + 1, close),
            "write" | "writeln" => Expr::Wrap("Result", Box::new(Expr::Is(Type::Tuple(vec![])))),
            "panic" | "todo" | "unreachable" | "bail" | "unimplemented" => Expr::Nothing,
            other => of_macro(other).map_or(Expr::Unknown, is),
        }
    }
}

/// Types that have small letters.
fn is_basic(name: &str) -> bool {
    matches!(
        name,
        "str"
            | "u8"
            | "u16"
            | "u32"
            | "u64"
            | "u128"
            | "usize"
            | "i8"
            | "i16"
            | "i32"
            | "i64"
            | "i128"
            | "isize"
            | "f32"
            | "f64"
            | "char"
            | "bool"
    )
}

/// What a type can do because it derives something, as far as everybody knows the names.
fn derived(of: &str, line: usize, own: &str, params: &[String]) -> Vec<Part> {
    let this = || {
        let params = params.iter().map(|p| Type::Param(p.clone(), None)).collect();
        Expr::Is(Type::Named(vec![own.into()], params))
    };
    let parsed = || Expr::Wrap("Result", Box::new(this()));
    let one = |name: &str, value: Expr| Part {
        name: name.into(),
        lines: (line, line),
        value: Expr::Fun(Box::new(value)),
        set: false,
    };
    match of {
        "Clone" => vec![one("clone", this()), one("clone_from", Expr::Unknown)],
        "Default" => vec![one("default", this())],
        "PartialEq" => vec![one("eq", is("bool")), one("ne", is("bool"))],
        "PartialOrd" => {
            ["partial_cmp", "lt", "le", "gt", "ge"].map(|n| one(n, Expr::Unknown)).into()
        }
        "Ord" => {
            let mut all = vec![one("cmp", is("Ordering"))];
            all.extend(["max", "min", "clamp"].map(|n| one(n, this())));
            all
        }
        "Hash" => vec![one("hash", Expr::Nothing)],
        "Serialize" => vec![one("serialize", Expr::Unknown)],
        "Deserialize" => vec![one("deserialize", parsed())],
        "Parser" => vec![
            one("parse", this()),
            one("parse_from", this()),
            one("try_parse", parsed()),
            one("try_parse_from", parsed()),
            one("command", Expr::Unknown),
        ],
        "ValueEnum" => vec![
            one("value_variants", Expr::List(Box::new(this()))),
            one("to_possible_value", Expr::Unknown),
        ],
        _ => vec![],
    }
}
