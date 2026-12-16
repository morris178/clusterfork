//! What Python says about types.

use super::*;

/// A line of code, which may go over several lines.
#[derive(Clone, Copy)]
struct Statement {
    start: usize,
    end: usize,
    indent: usize,
}

/// Where statements are: in a class or a function, and in which tokens.
#[derive(Clone)]
struct Around {
    /// All of the function or the module.
    scope: Lines,
    class: Option<String>,
    /// What a method calls the thing it belongs to.
    own: Option<String>,
    top: bool,
}

/// What a method becomes by the decorators it has.
#[derive(Default)]
struct Decorated {
    gets: bool,
    is_static: bool,
    of_class: bool,
    /// `with total():`
    holds: bool,
    other: bool,
    several: bool,
}

impl Reader<'_, '_> {
    fn statements(&self) -> Vec<Statement> {
        let indents: Vec<usize> =
            self.text.lines().map(|l| l.len() - l.trim_start().len()).collect();
        let mut out: Vec<Statement> = Vec::new();
        let mut at = 0;
        while at < self.all.len() {
            let start = at;
            let indent = indents.get(self.line(start)).copied().unwrap_or(0);
            let mut last = at;
            while at < self.all.len() {
                let line = self.line(last);
                let joined = last > 0 && self.is(last - 1, "\\");
                if at > start && self.line(at) > line && !joined && !self.is(at - 1, "\\") {
                    break;
                }
                // A string may go over several lines.
                last = at;
                at = self.next(at, self.all.len());
                last = last.max(at - 1);
            }
            out.push(Statement { start, end: at, indent });
        }
        out
    }

    pub(super) fn python(&self) {
        let all = self.statements();
        let around =
            Around { scope: (0, self.all.len().max(1)), class: None, own: None, top: true };
        self.python_block(&all, &around, false);
    }

    /// How many statements belong to the first one.
    fn python_inner(&self, all: &[Statement]) -> usize {
        let indent = all[0].indent;
        all[1..].iter().take_while(|s| s.indent > indent).count()
    }

    fn tokens_of(&self, all: &[Statement], otherwise: usize) -> Lines {
        match (all.first(), all.last()) {
            (Some(a), Some(b)) => (a.start, b.end),
            _ => (otherwise, otherwise),
        }
    }

    fn python_block(&self, all: &[Statement], around: &Around, is_class: bool) {
        self.deeper(|| self.python_block_here(all, around, is_class));
    }

    fn python_block_here(&self, all: &[Statement], around: &Around, is_class: bool) {
        let block = self.tokens_of(all, 0);
        let block = if around.top { (0, self.all.len()) } else { block };
        let mut at = 0;
        // Where the decorators of the next function begin.
        let mut decorated: Option<usize> = None;
        while at < all.len() {
            let one = all[at];
            let inner = self.python_inner(&all[at..]);
            let body = &all[at + 1..at + 1 + inner];
            let word = one.start + usize::from(self.is_name(one.start, "async"));
            if self.is(one.start, "@") {
                decorated.get_or_insert(one.start);
                at += 1;
                continue;
            }
            match self.name(word) {
                Some("class") if self.name(word + 1).is_some() => {
                    self.python_class(one, body, around, decorated, is_class);
                    at += inner;
                }
                Some("def") if self.name(word + 1).is_some() => {
                    self.python_def(one, word, body, around, decorated, is_class, block);
                    at += inner;
                }
                _ => {
                    self.python_statement(one, body, around, is_class, block);
                    if inner > 0 {
                        // `if`, `for`, `with`, `try`: what is in there is of the same function.
                        self.python_block_in(body, around, is_class);
                        at += inner;
                    }
                }
            }
            decorated = None;
            at += 1;
        }
    }

    fn python_block_in(&self, body: &[Statement], around: &Around, is_class: bool) {
        let inner = Around { top: false, ..around.clone() };
        if around.top {
            // `if TYPE_CHECKING:` and `try:` at the top define names for others.
            return self.deeper(|| self.python_block_here(body, around, is_class));
        }
        self.python_block(body, &inner, is_class);
    }

    fn python_class(
        &self,
        one: Statement,
        body: &[Statement],
        around: &Around,
        decorated: Option<usize>,
        _in_class: bool,
    ) {
        let name = self.all[one.start + 1].text.to_string();
        let first = decorated.unwrap_or(one.start);
        let last = body.last().map_or(one.end, |s| s.end);
        let mut def = Def { lines: (self.line(first), self.line(last - 1)), ..Def::default() };
        let mut open = one.start + 2;
        if self.is(open, "[") {
            // `class Cart[T]:`
            let close = self.close(open, one.end);
            def.params = (open + 1..close).filter_map(|n| self.name(n)).map(String::from).collect();
            open = close + 1;
        }
        if self.is(open, "(") {
            for (a, b) in self.split(open + 1, self.close(open, one.end), ",") {
                if self.is(a + 1, "=") && a + 1 < b {
                    def.open |= self.is_name(a, "metaclass")
                        && !self.is_name(a + 2, "ABCMeta")
                        && !self.is_name(b - 1, "ABCMeta");
                    continue;
                }
                match self.python_type(a, b) {
                    Type::Named(path, args)
                        if matches!(&path[path.len() - 1][..], "Generic" | "Protocol") =>
                    {
                        for arg in args {
                            if let Type::Named(path, _) = arg {
                                def.params.extend(path.into_iter().next_back());
                            }
                        }
                    }
                    // `class Cart(namedtuple("Cart", "a b")):`
                    Type::Unknown if self.python_tuple(a, b).is_some() => {
                        let parts = self.python_tuple(a, b).unwrap_or_default();
                        def.parts.extend(parts);
                        def.above.push(named("tuple"));
                    }
                    one => def.above.push(one),
                }
            }
        }
        let params: Vec<(String, Option<Type>)> =
            def.params.iter().map(|p| (p.clone(), None)).collect();
        // Whatever it has, `__getattr__` may give more.
        def.open |= body
            .iter()
            .any(|s| self.is_name(s.start, "def") && self.is_name(s.start + 1, "__getattr__"));
        if around.top || !self.out.borrow().types.contains_key(&name) {
            self.out.borrow_mut().types.insert(name.clone(), def);
        }
        if !around.top && around.class.is_none() {
            let this = Expr::Itself(named(&name));
            self.bind(&name, around.scope, around.scope, around.scope.0, this, true);
        }
        let inner = Around { scope: (one.start, last), class: Some(name), own: None, top: false };
        self.with_params(params, || self.python_block(body, &inner, true));
    }

    fn python_decorators(&self, from: usize, to: usize) -> Decorated {
        let mut out = Decorated::default();
        for at in (from..to).filter(|n| self.is(*n, "@")) {
            let mut last = at + 1;
            while self.is(last + 1, ".") && last + 2 < to {
                last += 2;
            }
            match self.name(last) {
                Some(
                    "property"
                    | "cached_property"
                    | "getter"
                    | "setter"
                    | "deleter"
                    | "abstractproperty"
                    | "hybrid_property"
                    | "lazy_property"
                    | "reify"
                    | "lazyproperty"
                    | "DynamicClassAttribute",
                ) => out.gets = true,
                Some("staticmethod") => out.is_static = true,
                Some("classmethod") => out.of_class = true,
                Some("contextmanager" | "asynccontextmanager") => out.holds = true,
                Some("overload") => out.several = true,
                Some(
                    "wraps" | "lru_cache" | "cache" | "abstractmethod" | "override" | "final"
                    | "fixture" | "deprecated" | "recursive_repr",
                ) => {}
                _ => out.other = true,
            }
        }
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn python_def(
        &self,
        one: Statement,
        word: usize,
        body: &[Statement],
        around: &Around,
        decorated: Option<usize>,
        is_class: bool,
        block: Lines,
    ) {
        let name = self.all[word + 1].text.to_string();
        let first = decorated.unwrap_or(one.start);
        let last = body.last().map_or(one.end, |s| s.end);
        let lines = (self.line(first), self.line(last - 1));
        let by = self.python_decorators(first, one.start);
        let open = (word + 2..one.end.min(word + 60)).find(|&n| self.is(n, "(")).unwrap_or(one.end);
        let close = self.close(open, one.end);
        // `def first[T](…)`
        let params: Vec<(String, Option<Type>)> =
            (word + 3..open).filter_map(|n| self.name(n)).map(|n| (n.into(), None)).collect();
        self.with_params(params, || {
            let scope = (open, last);
            let mut own = None;
            for (n, (mut a, b)) in self.split(open + 1, close, ",").into_iter().enumerate() {
                let many = self.is(a, "*");
                while self.is(a, "*") && a < b {
                    a += 1;
                }
                let Some(param) = self.name(a) else { continue };
                let eq = self.find(a, b, |n| self.is(n, "=")).unwrap_or(b);
                let value = if n == 0 && is_class && !by.is_static && !many {
                    let this = named(around.class.as_deref().unwrap_or_default());
                    own = Some(param.to_string());
                    let of_class = by.of_class
                        || matches!(
                            &name[..],
                            "__new__" | "__init_subclass__" | "__class_getitem__"
                        );
                    if of_class { Expr::Itself(this) } else { Expr::Is(this) }
                } else if many {
                    let keys = a > 1 && self.is(a - 1, "*") && self.is(a - 2, "*");
                    if keys { is("dict") } else { is("tuple") }
                } else if self.is(a + 1, ":") && a + 2 < eq {
                    Expr::Is(self.typ(a + 2, eq))
                } else if n == 1 && is_class && compares(&name) {
                    Expr::Is(named(around.class.as_deref().unwrap_or_default()))
                } else {
                    // What it is if nothing is given says little: `total=0`, `cart=None`.
                    Expr::Unknown
                };
                let fixed = matches!(value, Expr::Is(ref t) if *t != Type::Unknown);
                self.bind(param, scope, scope, open, value, fixed && n > 0);
            }
            let colon = self.find(close + 1, one.end, |n| self.is(n, ":")).unwrap_or(one.end);
            let inner = Around { scope, class: around.class.clone(), own, top: false };
            self.python_block(body, &inner, false);
            if colon + 1 < one.end {
                // `def one(): return 1`
                let rest = Statement { start: colon + 1, end: one.end, indent: one.indent + 1 };
                self.python_statement(rest, &[], &inner, false, scope);
            }
            let returns = if self.are(close + 1, "->") {
                Expr::Is(self.typ(close + 3, colon))
            } else {
                self.python_returned(colon + 1, last)
            };
            // What it gives to a `with` is what it yields.
            let returns =
                if by.holds && !matches!(returns, Expr::Is(_)) { Expr::Unknown } else { returns };
            let is_async = word > one.start && !by.holds;
            let value = if by.gets {
                returns
            } else if by.other {
                Expr::Unknown
            } else if is_async {
                Expr::Later(Box::new(returns))
            } else {
                Expr::Fun(Box::new(returns))
            };
            if is_class {
                let class = around.class.clone().unwrap_or_default();
                let mut out = self.out.borrow_mut();
                let def = out.types.entry(class).or_default();
                match def.parts.iter_mut().find(|p| p.name == name && !p.set) {
                    // The setter of a property says nothing new, and neither do more signatures.
                    Some(known) => {
                        known.lines.1 = known.lines.1.max(lines.1);
                        if known.value == Expr::Unknown || by.several {
                            known.value = value;
                        }
                    }
                    None => def.parts.push(Part { name: name.clone(), lines, value, set: false }),
                }
            } else if around.top {
                self.value(&name, value, lines);
            } else {
                self.bind(&name, around.scope, block, one.start, value, false);
            }
        });
    }

    /// What a function returns, if nothing says it.
    fn python_returned(&self, start: usize, end: usize) -> Expr {
        let mut all: Vec<Expr> = Vec::new();
        let indent = |at: usize| {
            let line = self.text.lines().nth(self.line(at)).unwrap_or_default();
            line.len() - line.trim_start().len()
        };
        let mut skip: Option<usize> = None;
        let mut line = usize::MAX;
        let mut at = start;
        let mut inner = None;
        while at < end {
            if self.line(at) != line {
                line = self.line(at);
                let is_def = self.is_name(at, "def")
                    || self.is_name(at, "class")
                    || self.is_name(at, "async") && self.is_name(at + 1, "def");
                if is_def && inner.is_none() && at > start {
                    inner = Some(indent(at));
                } else if let Some(depth) = inner
                    && indent(at) <= depth
                {
                    inner = is_def.then_some(depth);
                }
            }
            if skip.is_some_and(|s| at < s) || inner.is_some() {
                at = self.next(at, end);
                continue;
            }
            if self.is_name(at, "yield") {
                return Expr::Unknown;
            }
            if self.is_name(at, "return") {
                let mut over = at + 1;
                while over < end
                    && (self.line(over) == self.line(over - 1) || self.is(over - 1, "\\"))
                {
                    over = self.next(over, end);
                }
                if over > at + 1 {
                    let value = self.expr(at + 1, over);
                    if !all.contains(&value) && value != Expr::Nothing {
                        all.push(value);
                    }
                }
                if all.len() > 8 {
                    return Expr::Unknown;
                }
                skip = Some(over);
            }
            at = self.next(at, end);
        }
        match all.len() {
            0 => Expr::Nothing,
            1 => all.remove(0),
            _ => Expr::Either(all),
        }
    }

    /// A name or `self.name` that gets a value.
    #[allow(clippy::too_many_arguments)]
    fn python_target(
        &self,
        a: usize,
        b: usize,
        value: Expr,
        typed: bool,
        around: &Around,
        is_class: bool,
        block: Lines,
        lines: Lines,
    ) {
        if self.is(a, "(") || self.is(a, "[") {
            let close = self.close(a, b);
            return self.python_targets(a + 1, close, value, around, is_class, block, lines);
        }
        let Some(name) = self.name(a) else { return };
        if a + 1 >= b {
            if is_class {
                let class = around.class.as_deref().unwrap_or_default();
                let set = value == Expr::Nothing;
                return self.add_part(class, Part { name: name.into(), lines, value, set });
            }
            if around.top {
                let known = self.out.borrow().values.get(name).map(|v| v.1.0);
                let lines = (known.unwrap_or(lines.0), lines.1);
                let mine = match typed {
                    true => value.clone(),
                    // `named` knows all that it is set to.
                    false => Expr::Name(vec![name.into()], self.all.len() - 1),
                };
                self.value(name, mine, lines);
            }
            return self.bind(name, around.scope, block, self.after.get().max(b), value, typed);
        }
        let is_own = around.own.as_deref() == Some(name) && around.class.is_some();
        if is_own && self.is(a + 1, ".") && a + 3 == b {
            let Some(part) = self.name(a + 2) else { return };
            let class = around.class.as_deref().unwrap_or_default();
            self.add_part(class, Part { name: part.into(), lines, value, set: !typed });
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn python_targets(
        &self,
        a: usize,
        b: usize,
        value: Expr,
        around: &Around,
        is_class: bool,
        block: Lines,
        lines: Lines,
    ) {
        let all = self.split(a, b, ",");
        if all.len() == 1 && !self.is(all[0].1, ",") {
            let (a, b) = all[0];
            return self.python_target(a, b, value, false, around, is_class, block, lines);
        }
        self.deeper(|| {
            for (n, (a, b)) in all.into_iter().enumerate() {
                let part = if self.is(a, "*") {
                    Expr::Unknown
                } else {
                    Expr::Part(Box::new(value.clone()), n)
                };
                let a = a + usize::from(self.is(a, "*"));
                self.python_target(a, b, part, false, around, is_class, block, lines);
            }
        });
    }

    fn python_statement(
        &self,
        one: Statement,
        body: &[Statement],
        around: &Around,
        is_class: bool,
        block: Lines,
    ) {
        let Statement { start, end, .. } = one;
        let lines = (self.line(start), self.line(end - 1));
        let word = start + usize::from(self.is_name(start, "async"));
        self.after.set(end);
        self.python_inside(start, end, around);
        self.after.set(end);
        let over = self.tokens_of(body, end);
        match self.name(word) {
            Some("for") => {
                let Some(to) = self.find(word, end, |n| self.is_name(n, "in")) else { return };
                let colon = self.find(to, end, |n| self.is(n, ":")).unwrap_or(end);
                let of = Expr::Item(Box::new(self.expr(to + 1, colon)));
                // The name stays after the loop.
                self.python_targets(word + 1, to, of, around, is_class, block, lines);
                return;
            }
            Some("with") => {
                let colon = (word..end).rev().find(|&n| self.is(n, ":")).unwrap_or(end);
                let (mut a, mut b) = (word + 1, colon);
                if self.is(a, "(") && self.close(a, end) + 1 == colon {
                    (a, b) = (a + 1, colon - 1);
                }
                for (a, b) in self.split(a, b, ",") {
                    if let Some(to) = self.find(a, b, |n| self.is_name(n, "as")) {
                        let of = Expr::Call(
                            Box::new(Expr::Member(Box::new(self.expr(a, to)), "__enter__".into())),
                            None,
                        );
                        self.python_targets(to + 1, b, of, around, is_class, block, lines);
                    }
                }
                return;
            }
            Some("except") => {
                if let Some(to) = self.find(word, end, |n| self.is_name(n, "as"))
                    && let Some(name) = self.name(to + 1)
                {
                    let first = word + 1 + usize::from(self.is(word + 1, "*"));
                    let of = match self.python_type(first, to) {
                        Type::Tuple(all) => Type::Either(all),
                        one => one,
                    };
                    self.bind(name, over, over, over.0, Expr::Is(of), true);
                }
                return;
            }
            Some("if" | "while" | "assert" | "elif") => {
                self.python_narrowed(word, end, over, around, block);
                return;
            }
            Some(
                "return" | "import" | "from" | "del" | "raise" | "global" | "else" | "try" | "pass"
                | "yield" | "finally" | "nonlocal",
            ) => return,
            Some("type") if self.name(word + 1).is_some() => {
                if let Some(eq) = self.find(word, end, |n| self.is(n, "=")) {
                    let of = self.typ(eq + 1, end);
                    self.define(
                        self.all[word + 1].text,
                        Def { lines, alias: Some(of), ..Def::default() },
                    );
                }
                return;
            }
            _ => {}
        }
        // `a = b = c`, `a: A = b`
        let first = self.find(start, end, |n| {
            self.is(n, ":") && !self.is(n + 1, "=") || self.is(n, "=") && !self.are(n, "==")
        });
        let Some(first) = first else { return };
        if self.is(first, ":") {
            let eq = self.find(first, end, |n| self.is(n, "=")).unwrap_or(end);
            let of = self.typ(first + 1, eq);
            let plain = matches!(&of, Type::Named(p, _) if matches!(&p[p.len() - 1][..], "Final" | "TypeAlias"));
            let typed = of != Type::Unknown && !plain;
            let value = if typed { Expr::Is(of) } else { self.expr(eq + 1, end) };
            return self.python_target(start, first, value, typed, around, is_class, block, lines);
        }
        // `a += b` and `a <= b`
        let before = first.checked_sub(1).filter(|_| self.all[first].close);
        if before.is_some_and(|n| {
            "+-*/%&|^<>!=@".contains(self.all[n].text) && self.what(n) == Some(What::Sign)
        }) {
            return;
        }
        let mut from = start;
        let mut targets = Vec::new();
        while let Some(eq) = self.find(from, end, |n| {
            self.is(n, "=")
                && !self.are(n, "==")
                && !(n > 0
                    && self.all[n].close
                    && ["=", "!", "<", ">"].iter().any(|s| self.is(n - 1, s)))
        }) {
            targets.push((from, eq));
            from = eq + 1;
        }
        if around.top
            && let [(a, _)] = targets[..]
            && let Some(name) = self.name(a).filter(|_| self.is(a + 1, "="))
            && let Some(parts) = self.python_tuple(from, end)
        {
            // `Cart = namedtuple("Cart", "total items")`
            return self
                .define(name, Def { lines, parts, above: vec![named("tuple")], ..Def::default() });
        }
        let value = self.expr(from, end);
        for (a, b) in targets {
            self.python_targets(a, b, value.clone(), around, is_class, block, lines);
        }
        if is_class && self.is_name(start, "__slots__") {
            let class = around.class.as_deref().unwrap_or_default();
            for at in (from..end).filter(|n| self.what(*n) == Some(What::Text)) {
                let (name, lines) = (self.all[at].text.into(), (self.line(at), self.line(at)));
                self.add_part(class, Part { name, lines, value: Expr::Nothing, set: true });
            }
        }
    }

    /// What `namedtuple("Cart", "total items")` and `NamedTuple("Cart", [("total", int)])` have.
    fn python_tuple(&self, start: usize, end: usize) -> Option<Vec<Part>> {
        let open = self.find(start, end, |n| self.is(n, "("))?;
        let name = self.name(open.checked_sub(1)?)?;
        if !matches!(name, "namedtuple" | "NamedTuple" | "TypedDict") {
            return None;
        }
        let parts = self.split(open + 1, self.close(open, end), ",");
        let &(a, b) = parts.get(1)?;
        let mut out = Vec::new();
        let mut add = |name: &str, line: usize, value: Expr| {
            let name = name.to_string();
            out.push(Part { name, lines: (line, line), value, set: false });
        };
        if let (Some(What::Text), 1) = (self.what(a), b - a) {
            let names =
                self.all[a].text.split([' ', ',', '\n', '\t', '\\']).filter(|n| !n.is_empty());
            names.for_each(|n| add(n, self.line(a), Expr::Unknown));
            return Some(out);
        }
        if !self.is(a, "[") && !self.is(a, "(") && !self.is(a, "{") {
            return None;
        }
        for (a, b) in self.split(a + 1, self.close(a, b), ",") {
            let pair = self.is(a, "(");
            let at = a + usize::from(pair);
            let name = self.all.get(at).filter(|t| t.what == What::Text)?;
            let value = match pair && self.is(at + 1, ",") {
                true => Expr::Is(self.typ(at + 2, self.close(a, b))),
                false => Expr::Unknown,
            };
            add(name.text, name.line, value);
        }
        Some(out)
    }

    /// `if isinstance(cart, Cart):` and `if (cart := find()):`
    fn python_narrowed(&self, word: usize, end: usize, body: Lines, around: &Around, block: Lines) {
        if !self.is_name(word + 1, "isinstance") || !self.is(word + 2, "(") {
            return;
        }
        let close = self.close(word + 2, end);
        let parts = self.split(word + 3, close, ",");
        let [(a, b), (c, d)] = parts[..] else { return };
        let Some(name) = self.name(a).filter(|_| a + 1 == b) else { return };
        // Of `or` nobody knows which one it was.
        if (close..end).any(|n| self.is_name(n, "or")) {
            return;
        }
        let of = match self.typ(c, d) {
            Type::Tuple(all) => Type::Either(all),
            one => one,
        };
        let scope =
            if self.is_name(word, "assert") { (end, block.1.min(around.scope.1)) } else { body };
        self.bind(name, scope, scope, scope.0, Expr::Is(of), true);
    }

    /// The names that are made within a line: `[x for x in carts]`, `lambda x: x`, `(x := y)`.
    fn python_inside(&self, start: usize, end: usize, around: &Around) {
        // The bracket that is open at a place.
        let mut open: Vec<usize> = Vec::new();
        for at in start..end {
            if ["(", "[", "{"].iter().any(|s| self.is(at, s)) {
                open.push(at);
            } else if [")", "]", "}"].iter().any(|s| self.is(at, s)) {
                open.pop();
            }
            let Some(&bracket) = open.last() else { continue };
            let close = self.close(bracket, end);
            if self.is_name(at, "for") {
                let Some(to) = self.find(at, close, |n| self.is_name(n, "in")) else { continue };
                let is_end = |n: usize| matches!(self.name(n), Some("for" | "if" | "async"));
                let over = self.find(to + 1, close, is_end).unwrap_or(close);
                // `a if b else c` is a value as well.
                let of = Expr::Item(Box::new(self.expr(to + 1, over)));
                let scope = (bracket, close);
                let inner = Around { scope, class: None, own: None, top: false };
                self.after.set(bracket);
                self.python_targets(at + 1, to, of, &inner, false, scope, (0, 0));
            } else if self.is(at, ":")
                && self.are(at, ":=")
                && self.name(at.wrapping_sub(1)).is_some()
            {
                let is_end = |n: usize| self.is(n, ",");
                let over = self.find(at + 2, close, is_end).unwrap_or(close);
                let value = self.expr(at + 2, over);
                self.bind(self.all[at - 1].text, around.scope, around.scope, at, value, false);
            }
        }
        for at in (start..end).filter(|n| self.is_name(*n, "lambda")) {
            let Some(colon) = self.find(at, end, |n| self.is(n, ":")) else { continue };
            let is_end = |n: usize| [",", ")", "]", "}"].iter().any(|s| self.is(n, s));
            let scope = (at, self.find(colon, end, is_end).unwrap_or(end));
            for (a, _) in self.split(at + 1, colon, ",") {
                if let Some(name) = self.name(a) {
                    self.bind(name, scope, scope, at, Expr::Unknown, true);
                }
            }
        }
    }

    // ---- types ----

    pub(super) fn python_type(&self, start: usize, end: usize) -> Type {
        if start >= end {
            return Type::Unknown;
        }
        let alternatives = self.split(start, end, "|");
        if alternatives.len() > 1 {
            let mut all: Vec<Type> = alternatives
                .iter()
                .filter(|(a, _)| !self.is_name(*a, "None"))
                .map(|(a, b)| self.typ(*a, *b))
                .collect();
            return if all.len() == 1 { all.remove(0) } else { Type::Either(all) };
        }
        if end == start + 1
            && let Some(What::Text) = self.what(start)
        {
            // "Cart", which is defined further down.
            let text = self.all[start].text;
            let inner = tokens("a.py", text);
            if inner.is_empty() || inner.len() > 60 || self.made > 4 {
                return Type::Unknown;
            }
            let mut reader = Reader::new(self.kind, &inner, text, self.macros);
            reader.made = self.made + 1;
            reader.params.replace(self.params.borrow().clone());
            return reader.typ(0, inner.len());
        }
        if self.is(start, "(") || self.is(start, "[") {
            let close = self.close(start, end);
            let all = self.types(start + 1, close);
            return if close + 1 == end { Type::Tuple(all) } else { Type::Unknown };
        }
        let Some(first) = self.name(start) else { return Type::Unknown };
        let (mut path, mut at) = (vec![first.to_string()], start + 1);
        while self.is(at, ".") && at + 1 < end {
            let Some(next) = self.name(at + 1) else { return Type::Unknown };
            path.push(next.into());
            at += 2;
        }
        let last = path[path.len() - 1].clone();
        let mut args = Vec::new();
        if self.is(at, "[") && at < end {
            let close = self.close(at, end);
            args = self.types(at + 1, close);
            at = close + 1;
        }
        if at < end {
            return Type::Unknown;
        }
        let only =
            |mut args: Vec<Type>| if args.is_empty() { Type::Unknown } else { args.remove(0) };
        match &last[..] {
            "Any" | "object" | "Incomplete" => Type::Unknown,
            "None" => named("None"),
            "Optional" | "Annotated" | "Final" | "ClassVar" | "Required" | "NotRequired"
            | "ReadOnly"
                if !args.is_empty() =>
            {
                only(args)
            }
            "Union" => Type::Either(args),
            "Literal" => named("str"),
            "Type" | "type" if !args.is_empty() => Type::Itself(Box::new(only(args))),
            "Callable" => {
                let returns = args.into_iter().nth(1).unwrap_or_default();
                Type::Of(Box::new(Expr::Fun(Box::new(Expr::Is(returns)))))
            }
            "Self" => Type::Param("Self".into(), None),
            _ => self.type_named(path, args),
        }
    }

    /// The types in `dict[str, Cart]()` and `cast(Cart, …)`, if it is a type before them.
    pub(super) fn python_args(&self, value: &Expr, open: usize, end: usize) -> Option<Vec<Type>> {
        let Expr::Name(path, _) = value else { return None };
        let name = path.last()?;
        let generic = matches!(
            &name[..],
            "list"
                | "dict"
                | "set"
                | "tuple"
                | "frozenset"
                | "type"
                | "List"
                | "Dict"
                | "Set"
                | "Tuple"
                | "defaultdict"
                | "deque"
        );
        generic.then(|| self.types(open + 1, end))
    }

    // ---- expressions ----

    pub(super) fn python_expr(&self, start: usize, end: usize) -> Option<Expr> {
        match self.name(start) {
            Some("lambda") => {
                let colon = self.find(start, end, |n| self.is(n, ":"))?;
                return Some(Expr::Fun(Box::new(self.expr(colon + 1, end))));
            }
            Some("not") => return Some(is("bool")),
            Some("yield") => return Some(Expr::Unknown),
            _ => {}
        }
        let any = |words: &[&str]| {
            self.find(start, end, |n| self.name(n).is_some_and(|w| words.contains(&w)))
        };
        if let Some(at) = any(&["if"]) {
            let other = self.find(at, end, |n| self.is_name(n, "else"))?;
            return Some(Expr::Either(vec![self.expr(start, at), self.expr(other + 1, end)]));
        }
        // A generator without brackets of its own, the only argument of a call.
        if let Some(at) = any(&["for"]) {
            return Some(Expr::List(Box::new(self.expr(start, at))));
        }
        for word in ["or", "and"] {
            if let Some(at) = any(&[word]) {
                return Some(Expr::Either(vec![self.expr(start, at), self.expr(at + 1, end)]));
            }
        }
        if any(&["in", "is", "not"]).is_some() {
            return Some(is("bool"));
        }
        if self.find(start, end, |n| self.is(n, ",")).is_some() {
            let all = self.split(start, end, ",");
            return Some(Expr::Tuple(
                all.iter().take(20).map(|(a, b)| self.expr(*a, *b)).collect(),
            ));
        }
        // `a := b`
        if self.are(start + 1, ":=") && start + 3 < end {
            return Some(self.expr(start + 3, end));
        }
        let mut sum = None;
        let mut at = start;
        let mut last_text = false;
        while at < end {
            let before = at > start && self.is_value(at - 1);
            let compares =
                self.is(at, "<") || self.is(at, ">") || self.are(at, "==") || self.are(at, "!=");
            if before && compares && !self.are(at, "<<") && !self.are(at, ">>") {
                return Some(is("bool"));
            }
            if before
                && ["+", "-", "*", "/", "%", "&", "|", "^", "@"].iter().any(|s| self.is(at, s))
            {
                sum.get_or_insert(at);
            }
            // "a" "b"
            let is_text = matches!(self.what(at), Some(What::Text | What::Start));
            if is_text && last_text && self.next(at, end) >= end {
                return Some(is("str"));
            }
            last_text = is_text;
            at = self.next(at, end);
        }
        sum.map(|at| Expr::Sum(Box::new(self.expr(start, at))))
    }

    // ---- uses ----

    /// `total` in `Cart(total=1)`. What gets it is the caller's to find out.
    pub(super) fn python_named(&self, lines: &BTreeSet<usize>, out: &mut Vec<Access>) {
        for at in 2..self.all.len() {
            if !lines.contains(&self.line(at)) || !self.is(at + 1, "=") || self.are(at + 1, "==") {
                continue;
            }
            let Some(name) = self.name(at).filter(|_| self.is(at - 1, "(") || self.is(at - 1, ","))
            else {
                continue;
            };
            let open = (at.saturating_sub(400)..at)
                .rev()
                .find(|&n| self.is(n, "(") && self.pair[n] != NONE && self.pair[n] > at);
            let Some(open) = open.filter(|o| *o > 0 && self.is_value(o - 1)) else { continue };
            let is_class = |n: &str| n.trim_start_matches('_').starts_with(char::is_uppercase);
            if !self.name(open - 1).is_some_and(is_class)
                || open > 1 && self.is_name(open - 2, "class")
            {
                continue;
            }
            let of = Expr::Call(Box::new(self.chain(open - 1, 0).0), None);
            out.push(Access {
                line: self.line(at),
                at,
                name: name.into(),
                of,
                is_field: true,
                is_called: false,
            });
        }
    }
}

/// Whether a method compares something with another one of its kind.
fn compares(name: &str) -> bool {
    matches!(name, "__eq__" | "__ne__" | "__lt__" | "__le__" | "__gt__" | "__ge__")
}
