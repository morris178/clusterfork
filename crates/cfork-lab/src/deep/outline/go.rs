//! What Go says about types.

use super::*;

impl Reader<'_, '_> {
    pub(super) fn go(&self) {
        let end = self.all.len();
        let mut at = 0;
        while at < end {
            at = match self.name(at) {
                Some("type") => self.go_group(at, end, |a, b| self.go_def(a, b)),
                Some("var" | "const") => self.go_values(at, end, None),
                Some("func") => self.go_func(at, end),
                _ => self.next(at, end),
            }
            .max(at + 1);
        }
    }

    /// What comes after `type`, `var` or `const`, once or for each line in brackets.
    fn go_group(&self, at: usize, end: usize, one: impl Fn(usize, usize)) -> usize {
        if !self.is(at + 1, "(") {
            let over = self.go_end(at + 1, end);
            one(at + 1, over);
            return over;
        }
        let close = self.close(at + 1, end);
        let mut from = at + 2;
        while from < close {
            let over = self.go_end(from, close).max(from + 1);
            one(from, over);
            from = over + usize::from(self.is(over, ";"));
        }
        close + 1
    }

    /// Where a statement ends: with the line, unless something has to follow.
    fn go_end(&self, start: usize, end: usize) -> usize {
        let mut at = start;
        while at < end {
            if self.is(at, ";") {
                return at;
            }
            if at > start && self.line(at) > self.line(at - 1) && self.go_ends(at - 1) {
                return at;
            }
            at = self.next(at, end);
        }
        end
    }

    fn go_ends(&self, at: usize) -> bool {
        let Some(token) = self.all.get(at) else { return true };
        match token.what {
            What::Sign => {
                matches!(token.text, ")" | "]" | "}")
                    || matches!(token.text, "+" | "-")
                        && at > 0
                        && self.are(at - 1, &token.text.repeat(2))
            }
            What::Name => {
                !matches!(token.text, "var" | "type" | "const" | "func" | "case" | "range")
            }
            _ => true,
        }
    }

    // ---- types ----

    /// A type from here on, and what comes after it.
    pub(super) fn go_type(&self, start: usize, end: usize) -> (Type, usize) {
        let out = self.deeper(|| Some(self.go_type_here(start, end)));
        out.unwrap_or((Type::Unknown, end))
    }

    fn go_type_here(&self, start: usize, end: usize) -> (Type, usize) {
        let mut at = start;
        while self.is(at, "*") || self.is(at, ".") || self.is(at, "~") {
            at += 1;
        }
        if at >= end {
            return (Type::Unknown, end);
        }
        let list = |of: Type| Type::Named(vec!["[]".into()], vec![of]);
        if self.is(at, "[") {
            let (of, next) = self.go_type(self.close(at, end) + 1, end);
            return (list(of), next);
        }
        if self.is(at, "(") {
            let close = self.close(at, end);
            return (self.typ(at + 1, close), close + 1);
        }
        if self.are(at, "<-") {
            at += 2;
        }
        match self.name(at) {
            Some("map") if self.is(at + 1, "[") => {
                let close = self.close(at + 1, end);
                let key = self.typ(at + 2, close);
                let (of, next) = self.go_type(close + 1, end);
                (Type::Named(vec!["map".into()], vec![key, of]), next)
            }
            Some("chan") => {
                let from = at + 1 + if self.are(at + 1, "<-") { 2 } else { 0 };
                let (of, next) = self.go_type(from, end);
                (Type::Named(vec!["chan".into()], vec![of]), next)
            }
            Some("func") if self.is(at + 1, "(") => {
                let close = self.close(at + 1, end);
                let (returns, next) = self.go_returns(close + 1, end);
                (Type::Of(Box::new(Expr::Fun(Box::new(returns)))), next)
            }
            Some(word @ ("struct" | "interface")) if self.is(at + 1, "{") => {
                let close = self.close(at + 1, end);
                let def = match word {
                    "struct" => self.go_struct(at + 2, close),
                    _ => self.go_interface(at + 2, close),
                };
                if def.parts.is_empty() && def.above.is_empty() {
                    // `interface{}` and `struct{}`
                    return (Type::Unknown, close + 1);
                }
                (self.nameless(at, def), close + 1)
            }
            Some(first) => {
                let (mut path, mut next) = (vec![first.to_string()], at + 1);
                if self.is(next, ".")
                    && next + 1 < end
                    && let Some(name) = self.name(next + 1)
                {
                    path.push(name.into());
                    next += 2;
                }
                let mut args = Vec::new();
                if self.is(next, "[")
                    && self.all[next].close
                    && next < end
                    && !self.is(next + 1, "]")
                {
                    let close = self.close(next, end);
                    args = self.types(next + 1, close);
                    next = close + 1;
                }
                if first == "any" {
                    return (Type::Unknown, next);
                }
                (self.type_named(path, args), next)
            }
            None => (Type::Unknown, at + 1),
        }
    }

    /// What a function returns, from after its arguments.
    fn go_returns(&self, at: usize, end: usize) -> (Expr, usize) {
        if at >= end || self.is(at, "{") || self.line(at) > self.line(at - 1) {
            return (Expr::Nothing, at);
        }
        if !self.is(at, "(") {
            let begins = self.name(at).is_some()
                || self.is(at, "*")
                || self.is(at, "[")
                || self.are(at, "<-");
            if !begins {
                return (Expr::Nothing, at);
            }
            let (of, next) = self.go_type(at, end);
            return (Expr::Is(of), next);
        }
        let close = self.close(at, end);
        let all: Vec<Type> = self.go_given(at, close).into_iter().map(|(_, of)| of).collect();
        let value = match &all[..] {
            [one] => Expr::Is(one.clone()),
            _ => Expr::Is(Type::Tuple(all)),
        };
        (value, close + 1)
    }

    /// `a, b A, c B`, or only types.
    fn go_given(&self, open: usize, close: usize) -> Vec<(Option<usize>, Type)> {
        let parts = self.split(open + 1, close, ",");
        // With names, the last of them has a type behind it.
        let has_names = parts.iter().any(|&(a, b)| {
            self.name(a).is_some()
                && a + 1 < b
                && !self.is(a + 1, ".")
                && !(self.is(a + 1, "[") && self.close(a + 1, b) + 1 >= b && self.all[a + 1].close)
                && !matches!(self.name(a), Some("func" | "map" | "chan" | "struct" | "interface"))
                || self.name(a).is_some() && self.are(a + 1, "..")
        });
        let mut out: Vec<(Option<usize>, Type)> = Vec::new();
        for &(a, b) in parts.iter().rev() {
            let one = if !has_names {
                (None, self.typ(a, b))
            } else if a + 1 < b {
                let many = self.are(a + 1, "..");
                let of = self.typ(if many { a + 4 } else { a + 1 }, b);
                (Some(a), if many { Type::Named(vec!["[]".into()], vec![of]) } else { of })
            } else {
                (Some(a), out.last().map(|l| l.1.clone()).unwrap_or_default())
            };
            out.push(one);
        }
        out.reverse();
        out
    }

    /// `[T any, K comparable]`
    fn go_params(&self, at: usize, end: usize) -> (Vec<(String, Option<Type>)>, usize) {
        if !self.is(at, "[") || self.is(at + 1, "]") || self.name(at + 1).is_none() {
            return (vec![], at);
        }
        let close = self.close(at, end);
        if close == at + 2 && self.kind == Kind::Go {
            // `[T]` of a receiver
            return (vec![(self.all[at + 1].text.into(), None)], close + 1);
        }
        let mut out = Vec::new();
        for (a, b) in self.split(at + 1, close, ",") {
            if let Some(name) = self.name(a) {
                let must = (a + 1 < b).then(|| self.typ(a + 1, b));
                out.push((name.to_string(), must.filter(|m| *m != Type::Unknown)));
            }
        }
        (out, close + 1)
    }

    fn go_def(&self, at: usize, end: usize) {
        let Some(name) = self.name(at) else { return };
        // `type Cart [3]int` has no names in there, `type Cart[T any] struct` has.
        let named_params = self.is(at + 1, "[") && self.all[at + 1].close && !self.is(at + 2, "]");
        let (params, next) =
            if named_params { self.go_params(at + 1, end) } else { (vec![], at + 1) };
        let next = next + usize::from(self.is(next, "="));
        let names = params.iter().map(|p| p.0.clone()).collect();
        let mut def = self.with_params(params, || {
            if self.is_name(next, "struct") && self.is(next + 1, "{") {
                self.go_struct(next + 2, self.close(next + 1, end))
            } else if self.is_name(next, "interface") && self.is(next + 1, "{") {
                self.go_interface(next + 2, self.close(next + 1, end))
            } else {
                let of = self.typ(next, end);
                // `type Cart Shop` has the fields but not the methods. A list is one still.
                Def { alias: Some(of), ..Def::default() }
            }
        });
        def.lines = (self.line(at), self.line(end - 1));
        def.params = names;
        self.define(name, def);
    }

    fn go_struct(&self, start: usize, close: usize) -> Def {
        let mut def = Def::default();
        let mut at = start;
        while at < close {
            let over = self.go_end(at, close).max(at + 1);
            let lines = (self.line(at), self.line(over - 1));
            // Without the text behind it.
            let mut end = over;
            while end > at + 1 && self.what(end - 1) == Some(What::Text) {
                end -= 1;
            }
            let embedded = self.is(at, "*")
                || end == at + 1
                || self.is(at + 1, ".")
                || self.is(at + 1, "[")
                    && self.all[at + 1].close
                    && self.close(at + 1, end) + 1 == end;
            if embedded {
                let of = self.typ(at, end);
                if let Type::Named(path, _) = &of {
                    let name = path[path.len() - 1].clone();
                    def.parts.push(Part { name, lines, value: Expr::Is(of.clone()), set: false });
                }
                def.above.push(of);
            } else {
                let mut names = vec![at];
                while self.is(names[names.len() - 1] + 1, ",") {
                    names.push(names[names.len() - 1] + 2);
                }
                let of = self.typ(names[names.len() - 1] + 1, end);
                for name in names.into_iter().filter_map(|n| self.name(n)) {
                    let value = Expr::Is(of.clone());
                    def.parts.push(Part { name: name.into(), lines, value, set: false });
                }
            }
            at = over + usize::from(self.is(over, ";"));
        }
        def
    }

    fn go_interface(&self, start: usize, close: usize) -> Def {
        let mut def = Def::default();
        let mut at = start;
        while at < close {
            let over = self.go_end(at, close).max(at + 1);
            let lines = (self.line(at), self.line(over - 1));
            if let Some(name) = self.name(at).filter(|_| self.is(at + 1, "(")) {
                let (returns, _) = self.go_returns(self.close(at + 1, over) + 1, over);
                let value = Expr::Fun(Box::new(returns));
                def.parts.push(Part { name: name.into(), lines, value, set: false });
            } else if self.find(at, over, |n| self.is(n, "|") || self.is(n, "~")).is_none() {
                def.above.push(self.typ(at, over));
            }
            at = over + usize::from(self.is(over, ";"));
        }
        def
    }

    // ---- functions and values ----

    fn go_func(&self, at: usize, end: usize) -> usize {
        let first = at;
        let mut at = at + 1;
        let mut own = None;
        let mut params = Vec::new();
        if self.is(at, "(") {
            // `(c *Cart[T])`
            let close = self.close(at, end);
            let open = (at + 1..close).find(|&n| self.is(n, "["));
            if let Some(open) = open {
                let names = (open + 1..self.close(open, close)).filter_map(|n| self.name(n));
                params.extend(names.map(|n| (n.to_string(), None)));
            }
            own = self.with_params(params.clone(), || self.go_given(at, close).into_iter().next());
            at = close + 1;
        }
        let Some(name) = self.name(at) else { return at };
        let (more, open) = self.go_params(at + 1, end);
        params.extend(more);
        if !self.is(open, "(") {
            return open.max(at + 1);
        }
        let close = self.close(open, end);
        let names: Vec<String> = params.iter().map(|p| p.0.clone()).collect();
        self.with_params(params, || {
            let (returns, body) = self.go_returns(close + 1, end);
            let over = if self.is(body, "{") { self.close(body, end) } else { body };
            let scope = (body, over);
            if let Some((Some(this), of)) = &own
                && let Some(this) = self.name(*this)
            {
                self.bind(this, scope, scope, body, Expr::Is(of.clone()), true);
            }
            self.go_names(open, close, scope);
            if self.is(close + 1, "(") {
                self.go_names(close + 1, self.close(close + 1, end), scope);
            }
            let lines = (
                self.line(first),
                self.line(over.min(end).saturating_sub(usize::from(!self.is(body, "{")))),
            );
            let value = Expr::Fun(Box::new(returns));
            match own {
                Some((_, of)) => {
                    let parts = vec![Part { name: name.into(), lines, value, set: false }];
                    let one = Impl { of, by: None, lines, parts, params: names };
                    self.out.borrow_mut().impls.push(one);
                }
                None => self.value(name, value, lines),
            }
            if self.is(body, "{") {
                self.deeper(|| self.go_body(body + 1, over));
                over + 1
            } else {
                body
            }
        })
    }

    fn go_names(&self, open: usize, close: usize, scope: Lines) {
        for (name, of) in self.go_given(open, close) {
            if let Some(name) = name.and_then(|n| self.name(n)) {
                self.bind(name, scope, scope, scope.0, Expr::Is(of), true);
            }
        }
    }

    /// `var a, b A = …` and `const ( a A = iota; b )`
    fn go_values(&self, at: usize, end: usize, block: Option<Lines>) -> usize {
        let before: RefCell<Option<Type>> = RefCell::default();
        let is_const = self.is_name(at, "const");
        self.go_group(at, end, |a, b| {
            let mut names = vec![a];
            while self.is(names[names.len() - 1] + 1, ",") {
                names.push(names[names.len() - 1] + 2);
            }
            let next = names[names.len() - 1] + 1;
            let eq = self.find(next, b, |n| self.is(n, "=")).unwrap_or(b);
            let of = if next < eq {
                Some(self.typ(next, eq))
            } else if is_const && eq == b {
                before.borrow().clone()
            } else {
                None
            };
            if is_const {
                before.replace(of.clone());
            }
            let values = self.split(eq + 1, b, ",");
            for (n, name) in names.iter().enumerate() {
                let Some(name) = self.name(*name) else { continue };
                let value = match (&of, values.len()) {
                    (Some(of), _) => Expr::Is(of.clone()),
                    (None, 0) => Expr::Unknown,
                    (None, 1) if names.len() > 1 => {
                        Expr::Part(Box::new(self.expr(values[0].0, values[0].1)), n)
                    }
                    _ => values.get(n).map_or(Expr::Unknown, |(a, b)| self.expr(*a, *b)),
                };
                match block {
                    Some(block) => self.bind(name, (b, block.1), block, b, value, true),
                    None => self.value(name, value, (self.line(a), self.line(b - 1))),
                }
            }
        })
    }

    /// The names that get a value between two places.
    fn go_body(&self, start: usize, end: usize) {
        let mut blocks: Vec<Lines> = vec![(start, end)];
        let mut at = start;
        while at < end {
            while blocks.len() > 1 && blocks[blocks.len() - 1].1 <= at {
                blocks.pop();
            }
            let block = *blocks.last().expect("one stays");
            if self.is(at, "{") {
                blocks.push((at + 1, self.close(at, end)));
            }
            match self.name(at) {
                Some("var" | "const") => _ = self.go_values(at, block.1, Some(block)),
                Some("type") if self.name(at + 1).is_some() && self.go_starts(at) => {
                    at = self.go_group(at, block.1, |a, b| self.go_def(a, b)).max(at + 1);
                    continue;
                }
                Some("func") if self.is(at + 1, "(") => {
                    let close = self.close(at + 1, end);
                    let (_, body) = self.go_returns(close + 1, end);
                    if self.is(body, "{") {
                        let scope = (body, self.close(body, end));
                        self.go_names(at + 1, close, scope);
                        if self.is(close + 1, "(") {
                            self.go_names(close + 1, self.close(close + 1, end), scope);
                        }
                    }
                }
                _ if self.are(at, ":=") => self.go_new(at, block, end),
                _ => {}
            }
            at += 1;
        }
    }

    fn go_starts(&self, at: usize) -> bool {
        at == 0 || self.line(at) > self.line(at - 1) || self.is(at - 1, "{") || self.is(at - 1, ";")
    }

    /// `a, b := …`, also in an `if`, a `for` and a `switch`.
    fn go_new(&self, at: usize, block: Lines, end: usize) {
        let mut names = vec![at - 1];
        while names[0] > 1 && self.is(names[0] - 1, ",") {
            names.insert(0, names[0] - 2);
        }
        let before = names[0].checked_sub(1);
        let word =
            before.and_then(|n| self.name(n)).filter(|_| self.line(names[0]) == self.line(at));
        let header = matches!(word, Some("if" | "for" | "switch"));
        let case = matches!(word, Some("case"));
        let is_open = |n: usize| self.is(n, "{") && !self.go_is_literal(n);
        let over = if header {
            self.find(at + 2, end, |n| self.is(n, ";") || is_open(n)).unwrap_or(end)
        } else if case {
            self.find(at + 2, block.1, |n| self.is(n, ":")).unwrap_or(block.1)
        } else {
            self.go_end(at + 2, block.1)
        };
        // What is made in the head is there in all of the branches.
        let scope = if header {
            let mut open = self.find(over, end, is_open).unwrap_or(end);
            let mut close = self.close(open, end);
            while close < end && self.is_name(close + 1, "else") {
                open = self.find(close + 2, end, is_open).unwrap_or(end);
                close = self.close(open, end);
            }
            (over, close)
        } else {
            (over, block.1)
        };
        // `switch a := b.(type) {`
        if over > at + 4 && self.is_name(over - 2, "type") && self.is(over - 1, ")") {
            return self.go_switch(names[0], at + 2, over, scope);
        }
        if self.is_name(at + 2, "range") {
            let of = self.expr(at + 3, over);
            for (n, name) in names.iter().enumerate() {
                let Some(name) = self.name(*name) else { continue };
                // One alone is the index, or what comes out of a channel.
                let value = Expr::Handed(Box::new(of.clone()), "range".into(), n);
                self.bind(name, scope, scope, over, value, true);
            }
            return;
        }
        let values = self.split(at + 2, over, ",");
        for (n, one) in names.iter().enumerate() {
            let Some(name) = self.name(*one) else { continue };
            let value = match values.len() {
                1 if names.len() > 1 => {
                    let (a, b) = values[0];
                    let value = self.expr(a, b);
                    // `a, ok := b[c]`, `a, ok := b.(A)`, `a, ok := <-b`
                    let single = self.is(b - 1, "]")
                        || self.is(b - 1, ")") && self.is(self.pair[b - 1].wrapping_sub(1), ".")
                        || self.are(a, "<-");
                    if single {
                        if n == 0 { value } else { is("bool") }
                    } else {
                        Expr::Part(Box::new(value), n)
                    }
                }
                _ => values.get(n).map_or(Expr::Unknown, |(a, b)| self.expr(*a, *b)),
            };
            // `a, err := …` gives an `err` that was there before a new value of the same type.
            self.bind(name, scope, scope, over, value, true);
        }
    }

    fn go_switch(&self, name: usize, from: usize, open: usize, scope: Lines) {
        let Some(name) = self.name(name) else { return };
        let close = self.close(open, self.all.len());
        let of = self.expr(from, open.saturating_sub(4).max(from));
        self.bind(name, scope, scope, open, of, true);
        let mut at = open + 1;
        while let Some(word) = self.find(at, close, |n| self.is_name(n, "case")) {
            let Some(colon) = self.find(word, close, |n| self.is(n, ":")) else { return };
            let next =
                self.find(colon, close, |n| matches!(self.name(n), Some("case" | "default")));
            let inner = (colon, next.unwrap_or(close));
            let parts = self.split(word + 1, colon, ",");
            if let [(a, b)] = parts[..] {
                self.bind(name, inner, inner, colon, Expr::Is(self.typ(a, b)), true);
            }
            at = colon + 1;
        }
    }

    // ---- expressions ----

    pub(super) fn go_expr(&self, start: usize, end: usize) -> Option<Expr> {
        if self.is_name(start, "func") && self.is(start + 1, "(") {
            let close = self.close(start + 1, end);
            let (returns, body) = self.go_returns(close + 1, end);
            // One that is called at once is what it returns.
            let over = self.close(body, end) + 1;
            let value = Expr::Fun(Box::new(returns));
            return Some(if self.is(over, "(") && over < end {
                Expr::Call(Box::new(value), None)
            } else {
                value
            });
        }
        if self.are(start, "<-") {
            return Some(Expr::Item(Box::new(self.expr(start + 2, end))));
        }
        // `[]A{…}`, `map[string]*A{…}`, `[]A(b)`
        let is_type =
            self.is(start, "[") || matches!(self.name(start), Some("map" | "chan" | "struct"));
        if is_type {
            let (of, next) = self.go_type(start, end);
            if (self.is(next, "{") || self.is(next, "(")) && self.close(next, end) + 1 == end {
                return Some(Expr::Is(of));
            }
        }
        let mut sum = None;
        let mut at = start;
        while at < end {
            let before = at > start && self.is_value(at - 1);
            let compares = self.are(at, "&&")
                || self.are(at, "||")
                || self.are(at, "==")
                || self.are(at, "!=");
            if before
                && (compares
                    || (self.is(at, "<") || self.is(at, ">"))
                        && !self.are(at, "<<")
                        && !self.are(at, ">>"))
            {
                return Some(is("bool"));
            }
            if before
                && ["+", "-", "*", "/", "%", "&", "|", "^", "<", ">"].iter().any(|s| self.is(at, s))
            {
                sum.get_or_insert(at);
            }
            at = self.next(at, end);
        }
        if let Some(at) = sum {
            return Some(Expr::Sum(Box::new(self.expr(start, at))));
        }
        // `a.(A)`
        let close = end - 1;
        if self.is(close, ")")
            && self.pair[close] != NONE
            && self.pair[close] > start
            && self.is(self.pair[close] - 1, ".")
        {
            return Some(Expr::Is(self.typ(self.pair[close] + 1, close)));
        }
        // `new(A)` and `make([]A, 1)`
        if matches!(self.name(start), Some("new" | "make"))
            && self.is(start + 1, "(")
            && self.close(start + 1, end) + 1 == end
        {
            let first = self.split(start + 2, end - 1, ",");
            return first.first().map(|(a, b)| Expr::Is(self.typ(*a, *b)));
        }
        if self.is_name(start, "append")
            && self.is(start + 1, "(")
            && self.close(start + 1, end) + 1 == end
        {
            let first = self.split(start + 2, end - 1, ",");
            return first.first().map(|(a, b)| self.expr(*a, *b));
        }
        None
    }

    /// In the head of an `if` a literal has to be in brackets, unless it is of a list or a map:
    /// `[]Cart{`, `map[string]shop.Cart{`, and what is in a `struct {…}{`.
    fn go_is_literal(&self, open: usize) -> bool {
        let Some(mut at) = open.checked_sub(1) else { return false };
        if matches!(self.name(at), Some("struct" | "interface")) {
            return true;
        }
        if self.is(at, "}") {
            let word = Some(self.pair[at]).filter(|p| *p != NONE && *p > 0).map(|p| p - 1);
            return word.is_some_and(|w| self.is_name(w, "struct") || self.is_name(w, "interface"));
        }
        if self.name(at).is_none() || at == 0 {
            return false;
        }
        at -= 1;
        if self.is(at, ".") && at > 1 && self.name(at - 1).is_some() {
            at -= 2;
        }
        while self.is(at, "*") && at > 0 {
            at -= 1;
        }
        self.is(at, "]")
    }

    pub(super) fn go_literal(&self, open: usize, start: usize) -> (Expr, usize) {
        let unknown = (Expr::Unknown, NONE);
        let Some(mut last) = open.checked_sub(1).filter(|l| *l >= start) else { return unknown };
        if !self.all[open].close {
            // `Cart {` is how a block begins.
            return unknown;
        }
        if self.is(last, "]") && self.pair[last] != NONE && self.pair[last] > start {
            last = self.pair[last] - 1;
        }
        let Some(name) = self.name(last) else { return unknown };
        if self.is_keyword(name) || matches!(name, "struct" | "interface") {
            return unknown;
        }
        let from = if last >= start + 2 && self.is(last - 1, ".") && self.name(last - 2).is_some() {
            last - 2
        } else {
            last
        };
        let path =
            (from..=last).step_by(2).filter_map(|n| self.name(n)).map(String::from).collect();
        // `[]Cart{`, `map[string]Cart{`
        if from > start && self.is(from - 1, "]")
            || from > start + 1 && self.is(from - 1, "*") && self.is(from - 2, "]")
        {
            return unknown;
        }
        (Expr::New(Box::new(Expr::Itself(self.type_named(path, vec![])))), from)
    }
}
