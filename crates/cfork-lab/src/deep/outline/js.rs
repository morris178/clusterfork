//! What JavaScript and TypeScript say about types.

use super::*;

/// What may come before the name of a part of a class or an interface.
const BEFORE: &[&str] = &[
    "public",
    "private",
    "protected",
    "static",
    "readonly",
    "abstract",
    "async",
    "get",
    "set",
    "override",
    "declare",
    "accessor",
];

/// Types around another one that has the same parts.
const SAME: &[&str] = &[
    "Partial",
    "Required",
    "Readonly",
    "NonNullable",
    "Pick",
    "Omit",
    "DeepPartial",
    "NoInfer",
    "Mutable",
];

impl Reader<'_, '_> {
    /// All that is between two places, with what is in its functions.
    pub(super) fn js(&self, start: usize, end: usize) {
        let mut blocks = vec![(start, end)];
        let mut at = start;
        while at < end {
            while blocks.len() > 1 && blocks[blocks.len() - 1].1 <= at {
                blocks.pop();
            }
            let block = *blocks.last().expect("one stays");
            if self.is(at, "{") {
                blocks.push((at + 1, self.close(at, end)));
                at += 1;
                continue;
            }
            let after_dot = at > 0 && self.is(at - 1, ".");
            match self.name(at).filter(|_| !after_dot) {
                Some("class") if !self.is(at + 1, ":") && !self.is(at + 1, "=") => {
                    self.js_class(at, end, block);
                }
                Some("interface") if self.name(at + 1).is_some() => self.js_interface(at, end),
                Some("type") if self.name(at + 1).is_some() => self.js_alias(at, block.1),
                Some("enum") if self.name(at + 1).is_some() && self.is(at + 2, "{") => {
                    self.js_enum(at, end);
                }
                Some("function") => self.js_function(at, block),
                Some("const" | "let" | "var") => self.js_let(at, block),
                Some("instanceof") => self.js_instance(at, block),
                Some("export") if self.is_name(at + 1, "default") => {
                    let over = self.js_value_end(at + 2, block.1);
                    let value = self.expr(at + 2, over);
                    self.value(
                        "default",
                        value,
                        (self.line(at), self.line(over.saturating_sub(1))),
                    );
                }
                Some("if" | "for" | "while" | "switch" | "with") => {}
                Some(_) => {
                    self.js_set(at, block);
                    self.js_method(at);
                }
                None => {}
            }
            if self.are(at, "=>") {
                self.js_arrow_names(at, block);
            }
            at += 1;
        }
    }

    /// `total(a, b) {` in an object, and `catch (e) {`. A name that it gets is not the one that
    /// is called the same further out.
    fn js_method(&self, at: usize) {
        let Some(close) = Some(at + 1).filter(|n| self.is(*n, "(")).map(|n| self.pair[n]) else {
            return;
        };
        if close == NONE {
            return;
        }
        let open = match self.is(close + 1, ":") {
            true => self.js_type_end(close + 2, self.all.len()),
            false => close + 1,
        };
        if self.is(open, "{") {
            self.js_given_names(at + 1, close, (open, self.close(open, self.all.len())));
        }
    }

    fn js_top(&self, block: Lines) -> bool {
        block.0 == 0
    }

    // ---- types ----

    pub(super) fn js_type(&self, start: usize, end: usize) -> Type {
        let start = start + usize::from(self.is(start, "|") || self.is(start, "&"));
        if start >= end {
            return Type::Unknown;
        }
        // `(a: A) => B`, also with `new` before it.
        let arrow = self.js_find(start, end, |n| self.are(n, "=>"));
        if let Some(arrow) = arrow {
            let returns = Expr::Is(self.typ(arrow + 2, end));
            return Type::Of(Box::new(Expr::Fun(Box::new(returns))));
        }
        if self.js_find(start, end, |n| self.is(n, "?") && !self.is(n + 1, ".")).is_some() {
            return Type::Unknown;
        }
        for (sign, both) in [("|", false), ("&", true)] {
            let parts = self.js_split(start, end, sign);
            if parts.len() > 1 {
                let none = |t: &Type| match t {
                    Type::Named(path, _) => matches!(&path[0][..], "null" | "undefined" | "void"),
                    _ => false,
                };
                let mut all: Vec<Type> = parts.iter().map(|(a, b)| self.typ(*a, *b)).collect();
                all.retain(|t| !none(t));
                return match all.len() {
                    0 => named("null"),
                    1 => all.remove(0),
                    _ if both => Type::Both(all),
                    _ => Type::Either(all),
                };
            }
        }
        // `Cart[]` and `Cart["total"]`
        if self.is(end - 1, "]") && self.pair[end - 1] != NONE && self.pair[end - 1] > start {
            let open = self.pair[end - 1];
            let of = self.typ(start, open);
            if open + 1 == end - 1 {
                return Type::Named(vec!["[]".into()], vec![of]);
            }
            return match self.what(open + 1) {
                Some(What::Text) if open + 2 == end - 1 => {
                    let name = self.all[open + 1].text.to_string();
                    Type::Of(Box::new(Expr::Member(Box::new(Expr::Is(of)), name)))
                }
                Some(What::Name | What::Number) => {
                    Type::Of(Box::new(Expr::At(Box::new(Expr::Is(of)))))
                }
                _ => Type::Unknown,
            };
        }
        match self.what(start) {
            Some(What::Text | What::Start) => return named("str"),
            Some(What::Number) => return named("int"),
            _ => {}
        }
        if self.is(start, "(") {
            let close = self.close(start, end);
            return if close + 1 == end { self.typ(start + 1, close) } else { Type::Unknown };
        }
        if self.is(start, "[") {
            let parts = self.split(start + 1, self.close(start, end), ",");
            let one = |&(a, b): &Lines| {
                // `[first: A, second?: B]`
                let colon = self.find(a, b, |n| self.is(n, ":"));
                self.typ(colon.map_or(a, |n| n + 1), b)
            };
            return Type::Tuple(parts.iter().map(one).collect());
        }
        if self.is(start, "{") {
            let close = self.close(start, end);
            if close + 1 != end {
                return Type::Unknown;
            }
            let def = self.js_parts(start, close, false, named(&format!("{{{start}}}")));
            return self.nameless(start, def);
        }
        let Some(first) = self.name(start) else { return Type::Unknown };
        match first {
            "readonly" | "unique" | "infer" | "asserts" if start + 1 < end => {
                return self.typ(start + 1, end);
            }
            "keyof" => return named("str"),
            "typeof" => return Type::Of(Box::new(self.expr(start + 1, end))),
            "new" | "abstract" => return Type::Unknown,
            "any" | "unknown" | "never" | "object" => return Type::Unknown,
            "this" => return self.own.borrow().clone(),
            _ => {}
        }
        if self.is_name(start + 1, "is") && start + 2 < end {
            return named("bool");
        }
        if self.is(start + 1, "<") && start + 1 < end && SAME.contains(&first) {
            let close = self.angle(start + 1, end).unwrap_or(end);
            let parts = self.split(start + 2, close, ",");
            return parts.first().map_or(Type::Unknown, |(a, b)| self.typ(*a, *b));
        }
        if first == "Awaited" && self.is(start + 1, "<") {
            let close = self.angle(start + 1, end).unwrap_or(end);
            let inner = Expr::Is(self.typ(start + 2, close));
            return Type::Of(Box::new(Expr::Inner(Box::new(inner))));
        }
        if first == "import" {
            return Type::Unknown;
        }
        let (mut path, mut at) = (vec![first.to_string()], start + 1);
        while self.is(at, ".") && at + 1 < end {
            let Some(next) = self.name(at + 1) else { return Type::Unknown };
            path.push(next.into());
            at += 2;
        }
        let mut args = Vec::new();
        if self.is(at, "<") && at < end {
            let Some(close) = self.angle(at, end) else { return Type::Unknown };
            args = self.types(at + 1, close);
            at = close + 1;
        }
        if at < end {
            return Type::Unknown;
        }
        if let ("ReturnType", [Type::Of(of)]) = (first, &args[..]) {
            return Type::Of(Box::new(Expr::Call(of.clone(), None)));
        }
        self.type_named(path, args)
    }

    /// Like `find`, but not in `<…>` either.
    fn js_find(&self, start: usize, end: usize, what: impl Fn(usize) -> bool) -> Option<usize> {
        let mut at = start;
        while at < end {
            if what(at) {
                return Some(at);
            }
            let angle = self.is(at, "<").then(|| self.angle(at, end)).flatten();
            at = angle.map_or_else(|| self.next(at, end), |n| n + 1);
        }
        None
    }

    fn js_split(&self, start: usize, end: usize, sign: &str) -> Vec<Lines> {
        let (mut out, mut from) = (Vec::new(), start);
        while let Some(at) = self.js_find(from, end, |n| self.is(n, sign)) {
            out.push((from, at));
            from = at + 1;
        }
        out.push((from, end));
        out.retain(|(a, b)| a < b);
        out
    }

    /// Where a type ends that begins here.
    fn js_type_end(&self, start: usize, end: usize) -> usize {
        let mut at = start;
        while at < end {
            let ends = [",", ";", ")", "]", "}"].iter().any(|s| self.is(at, s))
                || self.is(at, "=") && !self.are(at, "=>")
                // `(a): Cart {`, but `a: { b: 1 }` and `a: B | {`.
                || self.is(at, "{") && at > start && !self.js_goes_on(at - 1)
                || at > start && self.line(at) > self.line(at - 1) && !self.js_goes_on(at - 1)
                    && !["|", "&", ".", "=", ":", "?"].iter().any(|s| self.is(at, s))
                || self.are(at, "=>") && at > start && !self.is(at - 1, ")");
            if ends {
                return at;
            }
            let angle = self.is(at, "<").then(|| self.angle(at, end)).flatten();
            at = angle.map_or_else(|| self.next(at, end), |n| n + 1);
        }
        end
    }

    /// Whether something has to come after this token.
    fn js_goes_on(&self, at: usize) -> bool {
        let Some(token) = self.all.get(at) else { return false };
        match token.what {
            What::Sign => {
                !matches!(token.text, ")" | "]" | "}" | ";")
                    && !(token.text == ">" && !(at > 0 && self.are(at - 1, "=>")))
                    && token.text != "!"
                    || token.text == "!" && at > 0 && !self.is_value(at - 1)
            }
            What::Name => {
                matches!(
                    token.text,
                    "extends"
                        | "keyof"
                        | "typeof"
                        | "is"
                        | "readonly"
                        | "infer"
                        | "in"
                        | "of"
                        | "new"
                        | "instanceof"
                        | "await"
                )
            }
            _ => false,
        }
    }

    fn js_params(&self, at: usize, end: usize) -> (Vec<(String, Option<Type>)>, usize) {
        let close = if self.is(at, "<") { self.angle(at, end) } else { None };
        let Some(close) = close else { return (vec![], at) };
        let mut out: Vec<(String, Option<Type>)> = Vec::new();
        for (a, b) in self.split(at + 1, close, ",") {
            let a = a + usize::from(self.is_name(a, "const"));
            if let Some(name) = self.name(a) {
                let is = self.js_find(a, b, |n| self.is(n, "=") && !self.are(n, "=>"));
                let must = self
                    .is_name(a + 1, "extends")
                    .then(|| self.with_params(out.clone(), || self.typ(a + 2, is.unwrap_or(b))));
                out.push((name.into(), must));
            }
        }
        (out, close + 1)
    }

    fn js_interface(&self, at: usize, end: usize) {
        let name = self.all[at + 1].text;
        let (params, next) = self.js_params(at + 2, end);
        let Some(open) =
            self.js_find(next, end.min(next + 400), |n| self.is(n, "{") || self.is(n, ";"))
        else {
            return;
        };
        if !self.is(open, "{") {
            return;
        }
        let close = self.close(open, end);
        let names = params.iter().map(|p| p.0.clone()).collect();
        let def = self.with_params(params, || {
            let mut def = self.js_parts(open, close, false, named(name));
            if self.is_name(next, "extends") {
                def.above = self.types(next + 1, open);
            }
            def
        });
        let lines = (self.line(at), self.line(close));
        self.define(name, Def { lines, params: names, ..def });
    }

    fn js_alias(&self, at: usize, end: usize) {
        let name = self.all[at + 1].text;
        let (params, next) = self.js_params(at + 2, end);
        if !self.is(next, "=") || self.are(next, "==") || self.are(next, "=>") {
            return;
        }
        let over = self.js_type_end(next + 1, end);
        let names = params.iter().map(|p| p.0.clone()).collect();
        let of = self.with_params(params, || self.typ(next + 1, over));
        let lines = (self.line(at), self.line(over.saturating_sub(1)));
        self.define(name, Def { lines, alias: Some(of), params: names, ..Def::default() });
    }

    fn js_enum(&self, at: usize, end: usize) {
        let name = self.all[at + 1].text;
        let close = self.close(at + 2, end);
        let mut def = Def { lines: (self.line(at), self.line(close)), ..Def::default() };
        for (a, b) in self.split(at + 3, close, ",") {
            if matches!(self.what(a), Some(What::Name | What::Text)) {
                let (name, lines) = (self.all[a].text.into(), (self.line(a), self.line(b - 1)));
                let value = Expr::Is(named(self.all[at + 1].text));
                def.parts.push(Part { name, lines, value, set: false });
            }
        }
        self.define(name, def);
    }

    // ---- classes and objects ----

    /// `class Cart<T> extends Shop<T> { … }`
    fn js_class(&self, at: usize, end: usize, block: Lines) -> Type {
        let own = self.name(at + 1).filter(|n| !matches!(*n, "extends" | "implements"));
        let next = at + 1 + usize::from(own.is_some());
        let (params, next) = self.js_params(next, end);
        // Not the one in `extends Shop<{ a: 1 }>` or `extends mix({})`.
        let is_open = |n: usize| self.is(n, "{") || self.is(n, ";");
        let Some(open) = self.js_find(next, end.min(next + 400), is_open) else {
            return Type::Unknown;
        };
        if !self.is(open, "{") {
            return Type::Unknown;
        }
        let close = self.close(open, end);
        let name = match own {
            Some(name) => name.to_string(),
            // `const Cart = class {`
            None if at > 2 && self.is(at - 1, "=") && self.name(at - 2).is_some() => {
                self.all[at - 2].text.into()
            }
            None => format!("{{{at}}}"),
        };
        let names: Vec<String> = params.iter().map(|p| p.0.clone()).collect();
        let this = Type::Named(
            vec![name.clone()],
            names.iter().map(|p| Type::Param(p.clone(), None)).collect(),
        );
        let def = self.with_params(params, || {
            let mut def = self.js_parts(open, close, true, this.clone());
            if self.is_name(next, "extends") {
                let to = self.js_find(next, open, |n| self.is_name(n, "implements"));
                let to = to.unwrap_or(open);
                let args = self
                    .js_find(next + 1, to, |_| true)
                    .map(|_| (next + 1..to).find(|&n| self.is(n, "<")).unwrap_or(to));
                let args = args.unwrap_or(to);
                def.above = vec![match self.is(to - 1, ")") {
                    // `extends mix(Shop)`
                    true => Type::Unknown,
                    false if args < to => match (self.typ(next + 1, args), self.angle(args, to)) {
                        (Type::Named(path, _), Some(over)) => {
                            Type::Named(path, self.types(args + 1, over))
                        }
                        _ => Type::Unknown,
                    },
                    false => self.typ(next + 1, to),
                }];
            }
            def
        });
        let lines = (self.js_first_line(at), self.line(close));
        self.define(&name, Def { lines, params: names, ..def });
        if own.is_some() && !self.js_top(block) {
            self.bind(&name, block, block, block.0, Expr::Itself(this.clone()), true);
        }
        this
    }

    /// The line of the first decorator or `export` before something.
    fn js_first_line(&self, at: usize) -> usize {
        let mut at = at;
        while at > 0
            && (matches!(
                self.name(at - 1),
                Some("export" | "default" | "abstract" | "declare" | "async")
            ) || self.js_decorator(at - 1).is_some())
        {
            at = self.js_decorator(at - 1).unwrap_or(at - 1);
        }
        self.line(at)
    }

    /// Where a decorator begins that ends here: `@total`, `@shop.total(1)`.
    fn js_decorator(&self, end: usize) -> Option<usize> {
        let mut at = end;
        if self.is(at, ")") {
            at = Some(self.pair[at]).filter(|o| *o != NONE && *o > 0)? - 1;
        }
        while self.name(at).is_some() && at > 1 && self.is(at - 1, ".") {
            at -= 2;
        }
        (self.name(at).is_some() && at > 0 && self.is(at - 1, "@")).then(|| at - 1)
    }

    /// What is in the brackets of a class, an interface, an object or the type of one.
    fn js_parts(&self, open: usize, close: usize, is_class: bool, this: Type) -> Def {
        let own = self.own.replace(this.clone());
        let def = self.deeper(|| Some(self.js_parts_here(open, close, is_class, &this)));
        self.own.replace(own);
        def.unwrap_or(Def { open: true, ..Def::default() })
    }

    fn js_parts_here(&self, open: usize, close: usize, is_class: bool, this: &Type) -> Def {
        let mut def = Def::default();
        let this_value = || Expr::Is(this.clone());
        let mut at = open + 1;
        if is_class {
            let scope = (open, close);
            self.bind("this", scope, scope, open, this_value(), true);
        }
        while at < close {
            let start = at;
            while self.is(at, "@") {
                // A decorator.
                at += 2;
                while self.is(at, ".") {
                    at += 2;
                }
                at = if self.is(at, "(") { self.close(at, close) + 1 } else { at };
            }
            let (mut is_async, mut gets, mut many) = (false, false, false);
            while let Some(word) = self.name(at).filter(|w| BEFORE.contains(w)) {
                // Not a method that is called `get`.
                let ends = ["(", ":", "=", ";", ",", "?", "<", "}", "!"];
                if ends.iter().any(|s| self.is(at + 1, s)) || at + 1 >= close {
                    break;
                }
                match word {
                    "async" => is_async = true,
                    "get" | "set" => gets = true,
                    _ => {}
                }
                at += 1;
            }
            while self.is(at, "*") || self.is(at, "#") || self.is(at, "-") || self.is(at, "+") {
                many |= self.is(at, "*");
                at += 1;
            }
            if self.is(at, "{") {
                // `static { … }`
                at = self.close(at, close) + 1;
                continue;
            }
            if self.are(at, "..") {
                // `...other`
                let over = self.js_value_end(at + 3, close);
                def.above.push(Type::Of(Box::new(self.expr(at + 3, over))));
                at = over.max(at + 1);
                at += usize::from(self.is(at, ","));
                continue;
            }
            if self.is(at, "[") {
                // `[key: string]: Cart`, `[name]: 1`
                def.open = true;
                let over = self.js_part_end(at, close, is_class);
                at = over.max(at + 1);
                continue;
            }
            let Some(token) = self
                .all
                .get(at)
                .filter(|t| matches!(t.what, What::Name | What::Text | What::Number))
            else {
                at = self.next(at, close).max(at + 1);
                continue;
            };
            let name = token.text.to_string();
            let mut next = at + 1;
            let maybe = self.is(next, "?") || self.is(next, "!");
            next += usize::from(maybe);
            let lines =
                |over: usize| (self.line(start), self.line(over.saturating_sub(1).max(start)));
            let (params, after) = self.js_params(next, close);
            if self.is(after, "(") {
                let (value, over) =
                    self.with_params(params, || self.js_head(after, close, is_async, many, None));
                let value = match value {
                    Expr::Fun(value) if gets => *value,
                    value => value,
                };
                if name == "constructor" {
                    def.parts.extend(self.js_given(after));
                }
                def.parts.push(Part { name, lines: lines(over), value, set: false });
                at = over;
            } else if self.is(next, ":") {
                // A type in a class or an interface, a value in an object. The caller says which.
                let over = self.js_part_end(next + 1, close, is_class);
                let to = self.js_type_end(next + 1, over);
                let of = self.typ(next + 1, to);
                let value = match of {
                    Type::Unknown if self.is(to, "=") => self.expr(to + 1, over),
                    of => Expr::Is(of),
                };
                def.parts.push(Part { name, lines: lines(over), value, set: false });
                at = over;
            } else if self.is(next, "=") && is_class {
                let over = self.js_value_end(next + 1, close);
                let value = self.expr(next + 1, over);
                def.parts.push(Part { name, lines: lines(over), value, set: false });
                at = over;
            } else {
                let value = Expr::Unknown;
                def.parts.push(Part { name, lines: lines(next), value, set: false });
                at = next;
            }
            at = at.max(start + 1);
            at += usize::from(self.is(at, ",") || self.is(at, ";"));
        }
        if is_class {
            self.js_this(open, close, &mut def);
        }
        def
    }

    /// `this.total = 1` in the methods of a class.
    fn js_this(&self, open: usize, close: usize, def: &mut Def) {
        for at in open..close {
            if !self.is_name(at, "this") || !self.is(at + 1, ".") {
                continue;
            }
            let name = at + 2 + usize::from(self.is(at + 2, "#"));
            if let Some(text) = self.name(name)
                && self.is(name + 1, "=")
                && !self.are(name + 1, "==")
                && !self.are(name + 1, "=>")
            {
                let known = def.parts.iter_mut().find(|p| p.name == text);
                let declared =
                    |p: &Part| !p.set && p.value != Expr::Unknown && p.value != Expr::Nothing;
                if known.as_ref().is_some_and(|p| declared(p)) {
                    continue;
                }
                let over = self.js_value_end(name + 2, close);
                let value = self.expr(name + 2, over);
                let lines = (self.line(at), self.line(over.saturating_sub(1)));
                match known {
                    Some(known) if known.value == Expr::Unknown || known.value == Expr::Nothing => {
                        known.value = value;
                        known.set = true;
                    }
                    Some(known) if value != Expr::Nothing && known.value != value => {
                        known.value = match std::mem::take(&mut known.value) {
                            Expr::Either(all) if all.len() > 7 => Expr::Unknown,
                            Expr::Either(mut all) => {
                                all.push(value);
                                Expr::Either(all)
                            }
                            one => Expr::Either(vec![one, value]),
                        };
                    }
                    Some(_) => {}
                    None => def.parts.push(Part { name: text.into(), lines, value, set: true }),
                }
            }
        }
    }

    /// `constructor(private cart: Cart)`
    fn js_given(&self, open: usize) -> Vec<Part> {
        let mut out = Vec::new();
        for (a, b) in self.split(open + 1, self.close(open, self.all.len()), ",") {
            let words = ["private", "public", "protected", "readonly", "override"];
            let Some(at) =
                (a..b).take(4).take_while(|&n| words.iter().any(|w| self.is_name(n, w))).last()
            else {
                continue;
            };
            let Some(name) = self.name(at + 1) else { continue };
            let colon = at + 2 + usize::from(self.is(at + 2, "?"));
            let to = self.js_type_end(colon + 1, b);
            let value =
                if self.is(colon, ":") { Expr::Is(self.typ(colon + 1, to)) } else { Expr::Unknown };
            let lines = (self.line(a), self.line(b - 1));
            out.push(Part { name: name.into(), lines, value, set: false });
        }
        out
    }

    /// Where a part of a class or an interface ends.
    fn js_part_end(&self, start: usize, close: usize, is_class: bool) -> usize {
        let mut at = start;
        while at < close {
            let new_line = at > start
                && self.line(at) > self.line(at - 1)
                && !self.js_goes_on(at - 1)
                && !["|", "&", "?", ":", ".", "=", "+", "*", "/"].iter().any(|s| self.is(at, s));
            if self.is(at, ";") || !is_class && self.is(at, ",") || new_line {
                return at;
            }
            let angle = self.is(at, "<").then(|| self.angle(at, close)).flatten();
            at = angle.map_or_else(|| self.next(at, close), |n| n + 1);
        }
        close
    }

    /// Where a value ends: with a sign, or a line after which it doesn't go on.
    pub(super) fn js_value_end(&self, start: usize, end: usize) -> usize {
        let mut at = start;
        while at < end {
            if self.is(at, ";")
                || self.is(at, ",")
                || self.is(at, ")")
                || self.is(at, "}")
                || self.is(at, "]")
            {
                return at;
            }
            let more = [".", "?", ":", "+", "-", "*", "/", "|", "&", "=", "<", ">", "%"];
            if at > start
                && self.line(at) > self.line(at - 1)
                && !self.js_goes_on(at - 1)
                && !more.iter().any(|s| self.is(at, s))
                && !matches!(self.name(at), Some("in" | "instanceof" | "as" | "satisfies"))
            {
                return at;
            }
            // `new Map<string, Cart>()`
            let angle = self.is(at, "<").then(|| self.angle(at, end)).flatten();
            let angle = angle.filter(|n| self.is(n + 1, "(") || self.js_is_text(n + 1));
            at = angle.map_or_else(|| self.next(at, end), |n| n + 1);
        }
        end
    }

    fn js_is_text(&self, at: usize) -> bool {
        matches!(self.what(at), Some(What::Text | What::Start))
    }

    /// `{ total: 1, sum() {} }` as a value. Its type is called after its place.
    pub(super) fn js_object(&self, open: usize, close: usize) -> Expr {
        let name = format!("{{{open}}}");
        if self.out.borrow().types.contains_key(&name) {
            return is(&name);
        }
        let this = named(&name);
        let own = self.own.replace(this.clone());
        let mut def = Def { lines: (self.line(open), self.line(close)), ..Def::default() };
        // What is empty is to be filled.
        def.open = self.is_loose || close == open + 1;
        // It may have itself in it.
        self.out.borrow_mut().types.insert(name.clone(), Def { open: true, ..Def::default() });
        for (a, b) in self.split(open + 1, close, ",") {
            let mut at = a;
            if self.are(at, "..") {
                def.above.push(Type::Of(Box::new(self.expr(at + 3, b))));
                continue;
            }
            let (mut is_async, mut gets) = (false, false);
            while matches!(self.name(at), Some("async" | "get" | "set"))
                && at + 1 < b
                && !self.is(at + 1, ":")
                && !self.is(at + 1, "(")
            {
                is_async |= self.is_name(at, "async");
                gets |= !self.is_name(at, "async");
                at += 1;
            }
            let many = self.is(at, "*");
            at += usize::from(many);
            let lines = (self.line(a), self.line(b - 1));
            let named = matches!(self.what(at), Some(What::Name | What::Text | What::Number));
            if !named || at >= b {
                def.open = true;
                continue;
            }
            let part = self.all[at].text.to_string();
            let value = if at + 1 >= b {
                self.plain(self.all[at].text, at)
            } else if self.is(at + 1, ":") {
                self.expr(at + 2, b)
            } else if self.is(at + 1, "(") || self.is(at + 1, "<") {
                let (params, after) = self.js_params(at + 1, b);
                let this = Some(Expr::Is(this.clone()));
                let (value, _) =
                    self.with_params(params, || self.js_head(after, b, is_async, many, this));
                match value {
                    Expr::Fun(value) if gets => *value,
                    value => value,
                }
            } else {
                Expr::Unknown
            };
            def.parts.push(Part { name: part, lines, value, set: false });
        }
        self.own.replace(own);
        self.out.borrow_mut().types.insert(name.clone(), def);
        is(&name)
    }

    // ---- functions ----

    /// `function name(…) { … }`
    fn js_function(&self, at: usize, block: Lines) {
        let many = self.is(at + 1, "*");
        let next = at + 1 + usize::from(many);
        let name = self.name(next);
        let (params, open) = self.js_params(next + usize::from(name.is_some()), block.1.max(at));
        if !self.is(open, "(") {
            return;
        }
        let is_async = at > 0 && self.is_name(at - 1, "async");
        let close = self.close(open, self.all.len());
        // `Cart.prototype.total = function () {`
        let of = (at > 5
            && self.is(at - 1, "=")
            && self.is(at - 3, ".")
            && self.is_name(at - 4, "prototype")
            && self.is(at - 5, "."))
        .then(|| self.name(at - 6))
        .flatten();
        let this = match (of, name) {
            (Some(of), _) => Expr::Is(named(of)),
            (None, Some(name)) if name.starts_with(char::is_uppercase) => Expr::Is(named(name)),
            _ => Expr::Unknown,
        };
        let (value, over) = self
            .with_params(params, || self.js_head(open, self.all.len(), is_async, many, Some(this)));
        let Some(name) = name else { return };
        let lines = (self.js_first_line(at), self.line(over.saturating_sub(1)));
        // What a constructor of the old kind gives its objects.
        if name.starts_with(char::is_uppercase) {
            let body = self.find(close + 1, over, |n| self.is(n, "{")).unwrap_or(over);
            let mut def = Def { lines, ..Def::default() };
            self.js_this(body, over, &mut def);
            if !def.parts.is_empty() {
                let mut out = self.out.borrow_mut();
                out.types.entry(name.into()).or_default().parts.extend(def.parts);
            }
        }
        if self.js_top(block) {
            let known = self.out.borrow().values.get(name).map(|v| v.1.0);
            // With several signatures the first line is the first one's, and the first one counts.
            if known.is_none() || !self.is(over.saturating_sub(1), "}") {
                self.value(name, value.clone(), lines);
            } else if let Some(first) = known {
                let before = self.out.borrow().values[name].0.clone();
                self.value(name, before, (first, lines.1));
            }
        }
        // One at the top is in `values`, where it can be a type as well.
        if !self.js_top(block) {
            self.bind(name, block, block, block.0, value, true);
        }
    }

    /// A function from the bracket with what it gets, and where it is over.
    fn js_head(
        &self,
        open: usize,
        end: usize,
        is_async: bool,
        many: bool,
        this: Option<Expr>,
    ) -> (Expr, usize) {
        let close = self.close(open, end);
        let mut at = close + 1;
        let mut returns = None;
        if self.is(at, ":") {
            let to = self.js_type_end(at + 1, end);
            returns = Some(Expr::Is(self.typ(at + 1, to)));
            at = to;
        }
        if !self.is(at, "{") {
            // Only the signature.
            let value = returns.unwrap_or_default();
            return (Expr::Fun(Box::new(value)), at.min(end));
        }
        let over = self.close(at, end);
        let scope = (at, over);
        self.js_given_names(open, close, scope);
        if let Some(this) = this {
            self.bind("this", scope, scope, at, this, true);
        }
        let value = match returns {
            Some(returns) => Expr::Fun(Box::new(returns)),
            None if many => Expr::Fun(Box::default()),
            None => {
                let value = self.deeper(|| self.js_returned(at + 1, over));
                if is_async { Expr::Later(Box::new(value)) } else { Expr::Fun(Box::new(value)) }
            }
        };
        (value, over + 1)
    }

    /// The names that a function gets, between its brackets.
    fn js_given_names(&self, open: usize, close: usize, scope: Lines) {
        for (n, (a, b)) in self.split(open + 1, close, ",").into_iter().enumerate() {
            let words = ["private", "public", "protected", "readonly", "override"];
            let mut a = a;
            while words.iter().any(|w| self.is_name(a, w)) && self.name(a + 1).is_some() {
                a += 1;
            }
            let many = self.are(a, "..");
            if many {
                a += 3;
            }
            self.js_declared(a, b, self.js_handed(open, n), scope, scope, scope.0, true);
        }
    }

    /// What the method gives that takes this function: `carts.map((x) => …)`.
    fn js_handed(&self, open: usize, n: usize) -> Expr {
        let mut first = open;
        if first > 0 && self.is_name(first - 1, "function") {
            first -= 1;
        }
        if first > 0 && self.is_name(first - 1, "async") {
            first -= 1;
        }
        let Some(before) = first.checked_sub(1) else { return Expr::Unknown };
        if n == 0 && self.js_is_heard(before) {
            return is("Event");
        }
        // Only as the first thing that it gets.
        if !self.is(before, "(") || before < 3 || !self.is(before - 2, ".") {
            return Expr::Unknown;
        }
        let Some(method) = self.name(before - 1) else { return Expr::Unknown };
        let mut end = before - 3;
        if self.is(end, "?") && end > 0 {
            end -= 1;
        }
        let (of, from) = self.chain(end, 0);
        if from == NONE { Expr::Unknown } else { Expr::Handed(Box::new(of), method.into(), n) }
    }

    /// Whether a function after this token gets an event: `<input onChange={(event) => …}`,
    /// `addEventListener("click", (event) => …)`. Only elements of the page are sure to give one.
    fn js_is_heard(&self, before: usize) -> bool {
        if before >= 3 && self.is(before, ",") && self.is(before - 2, "(") {
            return self.is_name(before - 3, "addEventListener");
        }
        let is_on = |name: &str| {
            name.strip_prefix("on").is_some_and(|rest| rest.starts_with(char::is_uppercase))
        };
        if before < 3 || !self.is(before, "{") || !self.is(before - 1, "=") {
            return false;
        }
        let mut at = before - 2;
        if !self.name(at).is_some_and(is_on) {
            return false;
        }
        // Back over the other attributes to the name of the element.
        for _ in 0..200 {
            if at == 0 || self.is(at, ">") && !self.in_arrow(at) || self.is(at, ";") {
                return false;
            }
            if self.is(at, "<") {
                return self.name(at + 1).is_some_and(|n| n.starts_with(char::is_lowercase));
            }
            at = match self.pair[at] {
                open if open != NONE && open < at => open.max(1) - 1,
                _ => at - 1,
            };
        }
        false
    }

    /// Binds what is declared between two places: `a`, `a: A = 1`, `{ a, b: c }: A`.
    #[allow(clippy::too_many_arguments)]
    fn js_declared(
        &self,
        a: usize,
        b: usize,
        otherwise: Expr,
        scope: Lines,
        block: Lines,
        at: usize,
        fixed: bool,
    ) {
        if a >= b {
            return;
        }
        let mut next =
            if self.is(a, "{") || self.is(a, "[") { self.close(a, b) + 1 } else { a + 1 };
        next += usize::from(self.is(next, "?") || self.is(next, "!"));
        let mut typed = false;
        let mut value = otherwise;
        if self.is(next, ":") && next < b {
            let to = self.js_type_end(next + 1, b);
            let of = self.typ(next + 1, to);
            typed = of != Type::Unknown;
            value = Expr::Is(of);
            next = to;
        }
        if !typed && self.is(next, "=") && next < b {
            value = self.expr(next + 1, b);
        }
        self.js_pattern(a, value, scope, block, at, typed || fixed);
    }

    fn js_pattern(&self, a: usize, of: Expr, scope: Lines, block: Lines, at: usize, fixed: bool) {
        if let Some(name) = self.name(a) {
            return self.bind(name, scope, block, at, of, fixed);
        }
        if !self.is(a, "{") && !self.is(a, "[") {
            return;
        }
        let end = self.close(a, scope.1.max(a));
        self.deeper(|| {
            for (n, (a, b)) in self.split(a + 1, end, ",").into_iter().enumerate() {
                if self.are(a, "..") {
                    if let Some(name) = self.name(a + 3) {
                        self.bind(name, scope, block, at, Expr::Unknown, fixed);
                    }
                    continue;
                }
                if self.is(end, "]") {
                    let part = Expr::Part(Box::new(of.clone()), n);
                    self.js_pattern(a, part, scope, block, at, fixed);
                    continue;
                }
                let Some(name) =
                    self.all.get(a).filter(|t| matches!(t.what, What::Name | What::Text))
                else {
                    continue;
                };
                let part = Expr::Member(Box::new(of.clone()), name.text.into());
                let to = if self.is(a + 1, ":") && a + 2 < b { a + 2 } else { a };
                self.js_pattern(to, part, scope, block, at, fixed);
            }
        });
    }

    /// What a function returns, by every `return` that is its own.
    fn js_returned(&self, start: usize, end: usize) -> Expr {
        let mut all: Vec<Expr> = Vec::new();
        let mut at = start;
        let mut skip: Vec<usize> = Vec::new();
        while at < end {
            while skip.last().is_some_and(|s| *s <= at) {
                skip.pop();
            }
            // A function in it has its own.
            let arrow = self.are(at, "=>") && self.is(at + 2, "{");
            let method = self.is(at, ")") && self.is(at + 1, "{") && {
                let open = self.pair[at];
                open != NONE
                    && open > 0
                    && self.name(open - 1).is_some_and(|n| {
                        !matches!(n, "if" | "for" | "while" | "switch" | "catch" | "with")
                    })
            };
            if arrow || method {
                at = self.close(at + if arrow { 2 } else { 1 }, end) + 1;
                continue;
            }
            if self.is_name(at, "return")
                && !(at > 0 && self.is(at - 1, "."))
                && !self.is(at + 1, ":")
            {
                let same = self.line(at + 1) == self.line(at) && at + 1 < end;
                let over = if same { self.js_value_end(at + 1, end) } else { at + 1 };
                if over > at + 1 {
                    let value = self.expr(at + 1, over);
                    if !all.contains(&value) && value != Expr::Nothing {
                        all.push(value);
                    }
                }
                if all.len() > 8 {
                    return Expr::Unknown;
                }
                // What is in there may have functions of its own.
                at = over.max(at + 1);
                continue;
            }
            at += 1;
        }
        match all.len() {
            0 => Expr::Nothing,
            1 => all.remove(0),
            _ => Expr::Either(all),
        }
    }

    /// The `=>` of a function that begins here, if it is one.
    pub(super) fn js_arrow(&self, start: usize, end: usize) -> Option<usize> {
        let mut at =
            start + usize::from(self.is_name(start, "async") && !self.are(start + 1, "=>"));
        if self.is(at, "<") {
            at = self.angle(at, end)? + 1;
        }
        if self.is(at, "(") {
            at = self.close(at, end) + 1;
            if self.is(at, ":") {
                at = self.js_type_end(at + 1, end);
            }
        } else {
            self.name(at)?;
            at += 1;
        }
        (self.are(at, "=>") && at < end).then_some(at)
    }

    /// The names that an arrow function gets, by its `=>`.
    fn js_arrow_names(&self, arrow: usize, block: Lines) {
        let end = block.1.max(arrow + 2).min(self.all.len());
        let body = arrow + 2;
        let over =
            if self.is(body, "{") { self.close(body, end) } else { self.js_value_end(body, end) };
        let scope = (arrow, over);
        let before = arrow.wrapping_sub(1);
        if self.name(before).is_some() && arrow > 0 {
            if arrow > 1
                && (self.is(before - 1, ":")
                    || self.is(before - 1, "|")
                    || self.is(before - 1, "&")
                    || self.is(before - 1, "."))
            {
                // `(a): Cart =>`
                return self.js_arrow_typed(arrow, scope);
            }
            let of = self.js_handed(before, 0);
            return self.bind(self.all[before].text, scope, scope, arrow, of, true);
        }
        if self.is(before, ")") && self.pair[before] != NONE {
            let open = self.pair[before];
            // `(a): Promise<(b)> =>` is rare, `(a) =>` is not.
            return self.js_given_names(open, before, scope);
        }
        self.js_arrow_typed(arrow, scope);
    }

    /// `(a): Cart<B> => …`: back to the bracket before the `:`.
    fn js_arrow_typed(&self, arrow: usize, scope: Lines) {
        let colon = (arrow.saturating_sub(60)..arrow).rev().find(|&n| {
            self.is(n, ":")
                && n > 0
                && self.is(n - 1, ")")
                && self.js_type_end(n + 1, arrow + 1) == arrow
        });
        if let Some(close) = colon.map(|n| n - 1).filter(|c| self.pair[*c] != NONE) {
            self.js_given_names(self.pair[close], close, scope);
        }
    }

    // ---- names ----

    /// `const a = 1, { b } = c;` and `for (const a of b)`
    fn js_let(&self, at: usize, block: Lines) {
        let is_const = self.is_name(at, "const");
        let in_for = at > 1
            && self.is(at - 1, "(")
            && (self.is_name(at - 2, "for") || self.is_name(at - 2, "await"));
        if in_for {
            let close = self.close(at - 1, self.all.len());
            let word = self.find(at + 1, close, |n| {
                self.is_name(n, "of") || self.is_name(n, "in") || self.is(n, ";")
            });
            if let Some(word) = word.filter(|w| !self.is(*w, ";")) {
                let over = match self.is(close + 1, "{") {
                    true => self.close(close + 1, self.all.len()),
                    false => self.js_value_end(close + 1, self.all.len()),
                };
                let of = match self.is_name(word, "of") {
                    true => Expr::Item(Box::new(self.expr(word + 1, close))),
                    false => is("str"),
                };
                let scope = (close, over);
                return self.js_pattern(at + 1, of, scope, scope, close, is_const);
            }
        }
        let mut from = at + 1;
        // `var` is there in all of the function. Close enough, as what it is set to counts too.
        while from < block.1 {
            if self.name(from).is_none() && !self.is(from, "{") && !self.is(from, "[") {
                break;
            }
            // A comma in a type is none between two names.
            let colon = if self.is(from, "{") || self.is(from, "[") {
                self.close(from, block.1) + 1
            } else {
                from + 1
            };
            let colon = colon + usize::from(self.is(colon, "!"));
            let eq = if self.is(colon, ":") { self.js_type_end(colon + 1, block.1) } else { colon };
            let over = if self.is(eq, "=") { self.js_value_end(eq + 1, block.1) } else { eq };
            let bare = !self.is(eq, "=") && !self.is(colon, ":");
            let otherwise = if bare { Expr::Nothing } else { Expr::Unknown };
            self.js_declared(from, over, otherwise, block, block, at, is_const);
            if self.js_top(block)
                && let Some(name) = self.name(from)
            {
                let typed =
                    if self.is(colon, ":") { self.typ(colon + 1, eq) } else { Type::Unknown };
                let value = if typed != Type::Unknown {
                    Expr::Is(typed)
                } else if is_const && self.is(eq, "=") {
                    self.expr(eq + 1, over)
                } else {
                    // It may be set to something else. `named` knows all of it.
                    Expr::Name(vec![name.into()], self.all.len() - 1)
                };
                let lines = (self.js_first_line(at), self.line(over.saturating_sub(1)));
                self.value(name, value, lines);
            }
            if !self.is(over, ",") {
                break;
            }
            from = over + 1;
        }
    }

    /// `if (x instanceof Cart) {`
    fn js_instance(&self, at: usize, block: Lines) {
        let Some(name) = at.checked_sub(1).and_then(|n| self.name(n)) else { return };
        if at > 1 && self.is(at - 2, ".") || name == "this" {
            return;
        }
        let Some(of) = self.name(at + 1) else { return };
        let open = (at.saturating_sub(100)..at).rev().find(|&n| {
            self.is(n, "(")
                && n > 0
                && self.is_name(n - 1, "if")
                && self.pair[n] != NONE
                && self.pair[n] > at
        });
        // Not with a `!` or an `||`, after which it may be something else.
        let Some(open) = open else { return };
        let close = self.pair[open];
        if (open..close).any(|n| self.are(n, "||") || self.is(n, "!") && !self.are(n, "!=")) {
            return;
        }
        let over = match self.is(close + 1, "{") {
            true => self.close(close + 1, block.1.max(close + 1)),
            false => self.js_value_end(close + 1, block.1.max(close + 1)),
        };
        let value = Expr::Is(self.type_named(vec![of.into()], vec![]));
        self.bind(name, (close, over), (close, over), close, value, true);
    }

    /// `a = 1`, `Cart.prototype.total = …`, `Cart.total = …`, `exports.total = …`
    fn js_set(&self, at: usize, block: Lines) {
        let mut path = vec![self.all[at].text];
        let mut next = at + 1;
        while self.is(next, ".") && self.name(next + 1).is_some() && path.len() < 5 {
            path.push(self.all[next + 1].text);
            next += 2;
        }
        // `Object.assign(Cart.prototype, { … })`, `Object.assign(exports, { … })`
        if path == ["Object", "assign"] && self.is(next, "(") {
            return self.js_assigned(next);
        }
        if !self.is(next, "=") || self.are(next, "==") || self.are(next, "=>") {
            return;
        }
        // `type A = …`, `a: B = …` and `<a b="c">` are no such thing.
        if at > 0
            && (self.name(at - 1).is_some_and(|n| !matches!(n, "else" | "do"))
                && self.line(at - 1) == self.line(at)
                || self.is(at - 1, ":") && path.len() == 1
                || self.is(at - 1, "<"))
        {
            return;
        }
        let over = self.js_value_end(next + 1, block.1.max(next + 1));
        let lines = (self.line(at), self.line(over.saturating_sub(1)));
        let part = |name: &str, value: Expr| Part { name: name.into(), lines, value, set: true };
        match path[..] {
            [name] => {
                let value = self.expr(next + 1, over);
                self.set(name, block, over, value);
            }
            [of, "prototype", name] if of.starts_with(char::is_uppercase) => {
                let value = self.expr(next + 1, over);
                self.add_part(of, Part { set: false, ..part(name, value) });
            }
            [of, "prototype"] if self.is(next + 1, "{") => {
                if let Expr::Is(Type::Named(path, _)) = self.expr(next + 1, over) {
                    let def = self.out.borrow().types.get(&path[0]).cloned().unwrap_or_default();
                    def.parts.into_iter().for_each(|p| self.add_part(of, p));
                }
            }
            ["exports", name] | ["module", "exports", name] => {
                let value = self.expr(next + 1, over);
                self.value(name, value, lines);
            }
            ["module", "exports"] => {
                let value = self.expr(next + 1, over);
                self.value("module.exports", value, lines);
            }
            [of, name] if of.starts_with(char::is_uppercase) && self.js_top(block) => {
                // Only of what is defined here, or `Intl.total` would make an `Intl`.
                let known = self.out.borrow().types.contains_key(of);
                if known {
                    let value = self.expr(next + 1, over);
                    self.add_part(of, part(name, value));
                }
            }
            _ => {}
        }
    }

    fn js_assigned(&self, open: usize) {
        let close = self.close(open, self.all.len());
        let parts = self.split(open + 1, close, ",");
        let Some((&(a, b), rest)) = parts.split_first() else { return };
        let to: Vec<&str> = (a..b).step_by(2).filter_map(|n| self.name(n)).collect();
        for &(from, over) in rest.iter().filter(|(from, _)| self.is(*from, "{")) {
            let Expr::Is(Type::Named(path, _)) = self.expr(from, over) else { continue };
            let def = self.out.borrow().types.get(&path[0]).cloned().unwrap_or_default();
            for part in def.parts {
                match to[..] {
                    ["exports"] | ["module", "exports"] => {
                        self.value(&part.name, part.value, part.lines)
                    }
                    [of, "prototype"] => self.add_part(of, part),
                    _ => {}
                }
            }
        }
    }

    // ---- expressions ----

    pub(super) fn js_expr(&self, start: usize, end: usize) -> Option<Expr> {
        match self.name(start) {
            Some("function") => return Some(self.js_function_value(start, end, false)),
            Some("async") if self.is_name(start + 1, "function") => {
                return Some(self.js_function_value(start + 1, end, true));
            }
            Some("class") => {
                let name = match self
                    .name(start + 1)
                    .filter(|n| !matches!(*n, "extends" | "implements"))
                {
                    Some(name) => name.to_string(),
                    None if start > 2
                        && self.is(start - 1, "=")
                        && self.name(start - 2).is_some() =>
                    {
                        self.all[start - 2].text.into()
                    }
                    None => format!("{{{start}}}"),
                };
                return Some(Expr::Itself(named(&name)));
            }
            Some("new") if !self.is(end - 1, ")") && self.name(start + 1).is_some() => {
                // `new Cart` without brackets.
                let (value, from) = self.chain(end - 1, start + 1);
                return (from == start + 1).then(|| Expr::New(Box::new(value)));
            }
            _ => {}
        }
        let arrow = self.js_arrow(start, end);
        if self.is(start, "<") && arrow.is_none() {
            return Some(Expr::Unknown);
        }
        if let Some(arrow) = arrow {
            let is_async = self.is_name(start, "async");
            let (params, open) = self.js_params(start + usize::from(is_async), end);
            let close = if self.is(open, "(") { self.close(open, end) } else { open };
            let value = self.with_params(params, || {
                if self.is(close + 1, ":") && close + 1 < arrow {
                    return Expr::Is(self.typ(close + 2, arrow));
                }
                match self.is(arrow + 2, "{") {
                    true => {
                        let over = self.close(arrow + 2, end);
                        self.js_returned(arrow + 3, over)
                    }
                    false => self.expr(arrow + 2, end),
                }
            });
            let typed = self.is(close + 1, ":");
            return Some(match is_async && !typed {
                true => Expr::Later(Box::new(value)),
                false => Expr::Fun(Box::new(value)),
            });
        }
        let mut at = start;
        let (mut question, mut either, mut sum, mut both, mut bool) =
            (None, None, None, None, false);
        while at < end {
            let before = at > start && self.is_value(at - 1);
            if matches!(self.name(at), Some("as" | "satisfies")) && before && at + 1 < end {
                return Some(match self.is_name(at + 1, "const") {
                    true => self.expr(start, at),
                    false => Expr::Is(self.typ(at + 1, end)),
                });
            }
            if matches!(self.name(at), Some("in" | "instanceof")) && before {
                bool = true;
            }
            if self.is(at, "<") && before {
                // `new Map<A, B>()`, `f<A>(…)`
                let close = self.angle(at, end);
                let ends = |c: &usize| {
                    self.is(c + 1, "(")
                        || self.is(c + 1, ")")
                        || self.js_is_text(c + 1)
                        || c + 1 >= end
                };
                if let Some(close) = close.filter(ends) {
                    at = close + 1;
                    continue;
                }
            }
            if self.is(at, "?") && before && at + 1 < end {
                if self.are(at, "??") {
                    either.get_or_insert(at);
                    at += 2;
                    continue;
                }
                if !self.is(at + 1, ".") || !self.all[at + 1].close {
                    question.get_or_insert(at);
                }
            }
            if before && self.are(at, "||") {
                either.get_or_insert(at);
                at += 2;
                continue;
            }
            if before && self.are(at, "&&") {
                both = Some(at);
                at += 2;
                continue;
            }
            if before
                && self.is(at, "=")
                && !self.are(at, "==")
                && !self.are(at, "=>")
                && !(at > start
                    && self.all[at].close
                    && ["=", "!", "<", ">"].iter().any(|s| self.is(at - 1, s)))
            {
                // `a = b = c`
                let compound = self.all[at].close
                    && ["+", "-", "*", "/", "|", "&", "?"].iter().any(|s| self.is(at - 1, s));
                return Some(if compound { Expr::Unknown } else { self.expr(at + 1, end) });
            }
            if before
                && (self.are(at, "==")
                    || self.are(at, "!=")
                    || self.is(at, "<")
                    || self.is(at, ">"))
            {
                bool = true;
            }
            if before && ["+", "-", "*", "/", "%", "&", "|", "^"].iter().any(|s| self.is(at, s)) {
                sum.get_or_insert(at);
            }
            if self.is(at, ",") {
                return Some(Expr::Unknown);
            }
            at = self.next(at, end);
        }
        if let Some(at) = question {
            let colon = self.js_colon(at + 1, end)?;
            return Some(Expr::Either(vec![self.expr(at + 1, colon), self.expr(colon + 1, end)]));
        }
        if let Some(at) = either {
            return Some(Expr::Either(vec![self.expr(start, at), self.expr(at + 2, end)]));
        }
        if let Some(at) = both {
            return Some(self.expr(at + 2, end));
        }
        if bool {
            return Some(is("bool"));
        }
        // A sum is a number or a text.
        let is_word = matches!(self.name(start), Some("typeof" | "void" | "delete"));
        (sum.is_some() || is_word).then(|| is("str"))
    }

    /// The `:` that belongs to a `?`.
    fn js_colon(&self, start: usize, end: usize) -> Option<usize> {
        let (mut at, mut depth) = (start, 0);
        while at < end {
            if self.is(at, "?")
                && !self.are(at, "??")
                && !(self.is(at + 1, ".") && self.all[at + 1].close)
            {
                depth += 1;
            } else if self.are(at, "??") {
                at += 1;
            } else if self.is(at, ":") {
                if depth == 0 {
                    return Some(at);
                }
                depth -= 1;
            }
            at = self.next(at, end);
        }
        None
    }

    fn js_function_value(&self, at: usize, end: usize, is_async: bool) -> Expr {
        let many = self.is(at + 1, "*");
        let next = at + 1 + usize::from(many);
        let next = next + usize::from(self.name(next).is_some());
        let (params, open) = self.js_params(next, end);
        self.with_params(params, || {
            let close = self.close(open, end);
            if self.is(close + 1, ":") {
                let to = self.js_type_end(close + 2, end);
                return Expr::Fun(Box::new(Expr::Is(self.typ(close + 2, to))));
            }
            let body = close + 1;
            if !self.is(body, "{") || many {
                return Expr::Fun(Box::default());
            }
            let value = self.js_returned(body + 1, self.close(body, end));
            if is_async { Expr::Later(Box::new(value)) } else { Expr::Fun(Box::new(value)) }
        })
    }

    // ---- uses ----

    /// `const { total } = cart`
    pub(super) fn js_taken(&self, lines: &BTreeSet<usize>, out: &mut Vec<Access>) {
        for at in 1..self.all.len() {
            if !self.is(at, "{")
                || !matches!(self.name(at - 1), Some("const" | "let" | "var"))
                || lines.range(self.line(at)..).next().is_none()
            {
                continue;
            }
            let close = self.close(at, self.all.len());
            if !self.is(close + 1, "=") {
                continue;
            }
            let of = self.expr(close + 2, self.js_value_end(close + 2, self.all.len()));
            for (a, _) in self.split(at + 1, close, ",") {
                if let Some(name) = self.name(a).filter(|_| lines.contains(&self.line(a))) {
                    let (line, name, of) = (self.line(a), name.to_string(), of.clone());
                    out.push(Access { line, at: a, name, of, is_field: true, is_called: false });
                }
            }
        }
    }
}
