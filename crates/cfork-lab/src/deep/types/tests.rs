use super::*;
use cfork_core::FileId;
use std::collections::{BTreeMap, BTreeSet};

fn show(of: &Ty) -> String {
    let all = |all: &[Tys]| {
        let all: Vec<String> = all.iter().map(|t| named(t)).collect();
        if all.is_empty() { String::new() } else { format!("<{}>", all.join(", ")) }
    };
    match of {
        Ty::Of(file, name, args) if name.starts_with('{') => format!("{{}}@{file}{}", all(args)),
        Ty::Of(file, name, args) => format!("{name}@{file}{}", all(args)),
        Ty::Else(name, args) => format!("{name}{}", all(args)),
        Ty::Itself(of) => format!("type {}", show(of)),
        Ty::Fun(_) => "function".into(),
        Ty::Module(Place::File(file) | Place::Dir(file)) => file.clone(),
        Ty::Outside(name, _) => format!("outside {name}"),
        Ty::Tuple(args) => format!("tuple{}", all(args)),
        Ty::Both(args) => args.iter().map(|t| named(t)).collect::<Vec<_>>().join(" & "),
        Ty::Nothing => "nothing".into(),
        Ty::Unknown => "?".into(),
    }
}

fn named(all: &[Ty]) -> String {
    all.iter().map(show).collect::<Vec<_>>().join(" | ")
}

/// Of each `.it` in the first file: what type that is before the dot.
fn its(files: &[(&str, &str)]) -> Vec<String> {
    let all: BTreeMap<String, String> =
        files.iter().map(|(p, t)| (p.to_string(), t.to_string())).collect();
    let names = all.keys().enumerate().map(|(n, p)| (p.clone(), FileId(n as u32))).collect();
    let project = Project::new(names, Box::new(|p| all.get(p).cloned()));
    let (path, text) = files[0];
    let lines: BTreeSet<usize> = (0..text.lines().count()).collect();
    let (outline, used) = project.outline_of(path, text, &lines);
    let types =
        Types::new(&project, path, outline, crate::deep::imports::scan(path, text)).unwrap();
    used.iter().filter(|u| u.name == "it").map(|u| named(&types.of(&u.of))).collect()
}

/// The same for one file, each line of which has one.
fn check(path: &str, before: &str, lines: &[(&str, &str)], others: &[(&str, &str)]) {
    let mut wrong = String::new();
    for (line, expected) in lines {
        let text = before.replace("HERE", line);
        let package = ("package.json", "{\"dependencies\": {\"react\": \"1\"}}");
        let files = [&[(path, &text[..]), package], others].concat();
        let found = its(&files).pop().unwrap_or_default();
        if found != *expected {
            wrong += &format!("{line}\n    {found}, not {expected}\n");
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

#[test]
fn what_rust_says() {
    let shop = "use std::collections::{BTreeMap, HashMap};\npub struct Cart { pub items: Vec<Item>, pub by: HashMap<String, Item>, pub total: u32 }\n\
        pub struct Item { pub price: Price, pub next: Option<Box<Item>> }\npub struct Price(pub u32, Tax);\n\
        pub struct Tax;\npub enum Kind { Full(Cart), Part { of: Item }, Empty }\npub type Carts = Vec<Cart>;\n\
        pub type Stock = BTreeMap<String, Cart>;\n\
        impl Cart {\n    pub fn new() -> Self { todo!() }\n    pub fn open(p: &str) -> Result<Cart, Tax> { todo!() }\n    \
        pub fn first(&self) -> Option<&Item> { None }\n    pub fn each(&self) -> impl Iterator<Item = &Item> { x }\n    \
        pub fn total(&self) -> Price { todo!() }\n}\n\
        pub trait Sum { type Out; fn sum(&self) -> Tax; fn both(&self) -> Self; }\n\
        impl Sum for Cart { type Out = Item; fn sum(&self) -> Tax { Tax } fn both(&self) -> Self { todo!() } }\n\
        impl Deref for Price { type Target = Tax; fn deref(&self) -> &Tax { &self.1 } }\n\
        impl Tax { pub fn cart(&self) -> Cart { todo!() } }\n\
        impl Iterator for Cart { type Item = Item; fn next(&mut self) -> Option<Item> { None } }\n\
        pub fn make() -> Cart { todo!() }\npub static ONE: Cart = Cart::new();\n";
    let before = "mod shop;\nuse shop::{Cart, Item, Kind, Sum, make, Carts, Stock};\nuse std::collections::HashMap;\nuse std::sync::{Arc, Mutex};\n\
        fn run<T: Sum>(cart: &Cart, all: &mut Vec<Cart>, held: Arc<Mutex<Cart>>, any: T, text: &str, kind: Kind) {\n    HERE\n}\n";
    let cart = "Cart@src/shop.rs";
    let item = "Item@src/shop.rs";
    let tax = "Tax@src/shop.rs";
    let lines = [
        ("cart.it();", cart),
        ("cart.items[0].it();", item),
        ("cart.items.iter().map(|i| i.it());", item),
        ("cart.items.iter().filter(|i| true).next().unwrap().it();", item),
        ("for i in &cart.items { i.it() }", item),
        ("for (n, i) in cart.items.iter().enumerate() { i.it() }", item),
        ("cart.by[\"a\"].it()", item),
        ("cart.by.get(\"a\")?.it()", item),
        ("if let Some(i) = cart.first() { i.it() }", item),
        ("let Some(i) = cart.first() else { return };\ni.it()", item),
        ("cart.each().last().unwrap().it()", item),
        // The field and the method have one name.
        ("cart.total().it()", "Price@src/shop.rs"),
        ("cart.total.it()", "int"),
        ("cart.sum().it()", tax),
        ("cart.both().it()", cart),
        ("cart.total().cart().it()", cart),
        ("let a = Cart::new();\na.it()", cart),
        ("let a = Cart::open(text)?;\na.it()", cart),
        ("match Cart::open(text) { Ok(a) => {}, Err(e) => e.it() }", tax),
        ("let a = Cart { items: vec![] };\na.it()", cart),
        ("make().it()", cart),
        ("shop::make().it()", cart),
        ("shop::ONE.it()", cart),
        ("held.lock().unwrap().it()", cart),
        ("all.iter_mut().for_each(|c| c.it())", cart),
        ("any.it()", "Sum@src/shop.rs"),
        ("any.sum().it()", tax),
        ("match kind { Kind::Full(c) => c.it(), _ => {} }", cart),
        ("if let Kind::Part { of } = kind { of.it() }", item),
        ("let mut a = Vec::new();\na.push(make());\na[0].it()", cart),
        ("let mut a = HashMap::new();\na.insert(1, make());\na[&1].it()", cart),
        ("let a: Carts = x();\na[0].it()", cart),
        ("let mut a = Stock::new();\na.values().next()?.it()", cart),
        ("text.split_whitespace().it()", "Iter<str>"),
        ("std::process::Command::new(text).output().unwrap().it()", "-"),
        ("serde_json::from_str::<Cart>(text)?.it()", cart),
        ("cart.items[0].next.as_ref().unwrap().it()", item),
        ("let (a, b) = (cart, 1);\na.it()", cart),
        ("let a = || make();\na().it()", cart),
        ("let a = if true { make() } else { Cart::new() };\na.it()", cart),
        ("unknown.it()", "?"),
        ("unknown().it()", "?"),
    ];
    check("src/lib.rs", before, &lines, &[("src/shop.rs", shop)]);
}

#[test]
fn what_javascript_says() {
    let shop = "import { Tax } from './tax';\nexport interface Item { price: Price; next?: Item; tags: string[] }\n\
        export type Price = { amount: number; tax: Tax };\n\
        export class Base { base(): Item { return x } }\n\
        export class Cart extends Base {\n  items: Item[] = [];\n  by = new Map<string, Item>();\n  static one: Cart;\n  \
        constructor(readonly owner: Tax) { super(); this.tax = new Tax(); }\n  first() { return this.items[0] }\n  \
        async load(): Promise<Item> { return x }\n  get last() { return this.items.at(-1) }\n  later = async () => new Cart();\n}\n\
        export function make() { return new Cart() }\nexport const open = (a: string): Cart => x;\n\
        export default make;\nexport const shop = { cart: new Cart(), make };\n\
        export type Kind = { kind: 'a'; item: Item } | { kind: 'b' };\n";
    let before = "import run, { Cart, Item, Kind, make, open, shop } from './shop';\nimport * as all from './shop';\nimport { useState, useRef } from 'react';\n\
        async function go(cart: Cart, items: Item[], kind: Kind, part: Pick<Item, 'price'>, maybe: Cart | null) {\n  HERE\n}\n";
    let (cart, item, tax) = ("Cart@src/shop.ts", "Item@src/shop.ts", "Tax@src/tax.ts");
    let lines = [
        ("cart.it();", cart),
        ("maybe?.it();", cart),
        ("cart.items[0].it();", item),
        ("cart.items.map((i) => i.it());", item),
        ("cart.items.filter(Boolean).forEach(i => { i.it() });", item),
        ("for (const i of cart.items) i.it();", item),
        ("const [a, b] = items;\n b.it();", item),
        ("const { items: [a] } = cart;\n a.it();", item),
        ("const { price } = items[0];\n price.it();", "{}@src/shop.ts"),
        ("cart.by.get('a')!.it();", item),
        ("cart.base().it();", item),
        ("cart.first().price.tax.it();", tax),
        ("(await cart.load()).it();", item),
        ("cart.load().then((i) => i.it());", item),
        ("cart.last.it();", item),
        ("cart.owner.it();", tax),
        ("cart.tax.it();", tax),
        ("(await cart.later()).it();", cart),
        ("new Cart(x).it();", cart),
        ("const a = new Cart(x);\n a.it();", cart),
        ("make().it();", cart),
        ("run().it();", cart),
        ("open('a').it();", cart),
        ("all.make().it();", cart),
        ("shop.cart.it();", cart),
        ("shop.make().it();", cart),
        ("Cart.one.it();", cart),
        ("const a = x as Cart;\n a.it();", cart),
        ("const a = x ?? make();\n a.it();", "? | Cart@src/shop.ts"),
        ("const [a, set] = useState<Cart>();\n a.it();", cart),
        ("const a = useRef<Cart>(null);\n a.current?.it();", cart),
        ("const a = [];\n a.push(make());\n a[0].it();", cart),
        ("const a = new Map();\n a.set('a', make());\n a.get('a').it();", cart),
        ("document.querySelector('a').it();", "-"),
        ("'a'.it;", "str"),
        ("kind.it;", "{}@src/shop.ts | {}@src/shop.ts"),
        // What a compiler says about a real project, where the answer was another one.
        ("const a = typeof x === 'string' ? make() : null;\n a.it();", cart),
        ("const load = async () => cart.load();\n (await load()).it();", item),
        ("let a: Awaited<ReturnType<typeof cart.load>>;\n a.it();", item),
        ("const [a] = await x<{ b: number }[]>`c ${d}`;\n a.it();", "?"),
        ("const a = document.all<Item>('a');\n a.it();", "?"),
        (
            "const first = <T extends Item>(a: T[]): T => a[0];\n first(items).it();",
            "Item@src/shop.ts & ?",
        ),
        ("const a: null | Cart = x;\n a.it();", cart),
        ("x.it();", "?"),
    ];
    let others = [("src/shop.ts", shop), ("src/tax.ts", "export class Tax { rate = 1 }\n")];
    check("src/page.ts", before, &lines, &others);
    let page = "import { Cart } from './shop';\nexport function Page({ cart }: { cart: Cart }) {\n  return <input onChange={(e) => e.target.it} value={cart.it()} />;\n}\n";
    let files = [("src/page.tsx", page), others[0], others[1]];
    assert_eq!(its(&files), ["-", cart]);
    // Plain JavaScript, with what it exports at the end.
    let shop = "class Cart { total() { return new Tax() } }\nfunction Tax() { this.rate = 1 }\nTax.prototype.cart = function () { return new Cart() }\nmodule.exports = { Cart, open: () => new Cart() }\n";
    let before = "const { Cart } = require('./shop');\nconst shop = require('./shop');\nHERE\n";
    let lines = [
        ("new Cart().it()", "Cart@shop.js"),
        ("shop.open().it()", "Cart@shop.js"),
        ("shop.open().total().it()", "Tax@shop.js"),
        ("shop.open().total().cart().it()", "Cart@shop.js"),
        ("const a = {}; a.it", "{}@a.js"),
    ];
    check("a.js", before, &lines, &[("shop.js", shop)]);
}

#[test]
fn what_python_says() {
    let shop = "from dataclasses import dataclass, field\nfrom collections import namedtuple\nfrom typing import NamedTuple, Optional\n\
        from .tax import Tax\n\nPoint = namedtuple('Point', 'x y')\n\n@dataclass\nclass Item:\n    price: 'Price'\n    tags: list[str] = field(default_factory=list)\n\n\
        class Price(NamedTuple):\n    amount: int\n    tax: Tax\n\nclass Base:\n    def base(self) -> Item: ...\n\n\
        class Cart(Base):\n    one: 'Cart'\n    def __init__(self, owner: Tax):\n        self.items: list[Item] = []\n        self.owner = owner\n        self.tax = Tax()\n        self.by: dict[str, Item] = {}\n\n    \
        def first(self):\n        return self.items[0]\n\n    @property\n    def last(self) -> Item:\n        return self.items[-1]\n\n    \
        @classmethod\n    def open(cls, path):\n        return cls(Tax())\n\n    async def load(self) -> Item: ...\n\n    \
        def __enter__(self):\n        return self\n\n    def __eq__(self, other):\n        return self.tax == other.tax\n\n\
        def make():\n    return Cart(Tax())\n\ndef find(a) -> Optional[Cart]: ...\n\nONE = Cart(Tax())\n";
    let before = "import shop\nimport subprocess\nfrom shop.tax import Tax\nfrom shop.cart import Cart, Item, Point, make, find, ONE\nimport shop.cart as c\n\n\
        async def go(cart: Cart, items: list[Item], maybe: Cart | None, old: 'Optional[Cart]' = None):\n    HERE\n";
    let (cart, item, tax) = ("Cart@shop/cart.py", "Item@shop/cart.py", "Tax@shop/tax.py");
    let lines = [
        ("cart.it()", cart),
        ("maybe.it()", cart),
        ("old.it()", cart),
        ("cart.items[0].it()", item),
        ("for i in cart.items: i.it()", item),
        ("[i.it() for i in cart.items]", item),
        ("for n, i in enumerate(items):\n        i.it()", item),
        ("for k, v in cart.by.items():\n        v.it()", item),
        ("cart.first().price.tax.it()", tax),
        ("cart.first().price[1].it()", tax),
        ("cart.last.it()", item),
        ("cart.base().it()", item),
        ("cart.owner.it()", tax),
        ("cart.tax.it()", tax),
        ("(await cart.load()).it()", item),
        ("Cart(x).it()", cart),
        ("Cart.open('a').it()", cart),
        ("a = Cart(x)\n    a.it()", cart),
        ("make().it()", cart),
        ("find(1).it()", cart),
        ("ONE.it()", cart),
        ("c.make().it()", cart),
        ("shop.cart.make().it()", cart),
        ("with Cart(x) as a:\n        a.it()", cart),
        ("if isinstance(x, Cart):\n        x.it()", cart),
        ("a = []\n    a.append(make())\n    a[0].it()", cart),
        ("a = {}\n    a['b'] = make()\n    a['b'].it()", cart),
        ("a, b = make(), 1\n    a.it()", cart),
        ("Point(1, 2).it()", "Point@shop/cart.py"),
        ("subprocess.run(['a']).it()", "-"),
        ("'a'.split()[0].it()", "str"),
        ("f'{cart.it()}'", cart),
        ("x.it()", "?"),
    ];
    let others = [
        ("shop/__init__.py", ""),
        ("shop/cart.py", shop),
        ("shop/tax.py", "class Tax:\n    rate = 1\n"),
    ];
    check("run.py", before, &lines, &others);
    let own = "class A:\n    def __lt__(self, other):\n        return other.it\n    def b(self):\n        return self.__class__.it\n";
    assert_eq!(its(&[("a.py", own)]), ["A@a.py", "type A@a.py"]);
}

#[test]
fn what_go_says() {
    let shop = "package shop\n\ntype Item struct {\n\tPrice Price\n}\n\ntype Price struct{ Tax }\n\ntype Tax struct{ Rate int }\n\n\
        type Cart struct {\n\tItems []Item\n\tBy map[string]*Item\n\tmu sync.Mutex\n}\n\ntype Carts []Cart\n\ntype Summer interface {\n\tSum() Tax\n}\n\n\
        func New() *Cart { return &Cart{} }\n\nfunc Open(p string) (*Cart, error) { return nil, nil }\n\nfunc (c *Cart) First() Item { return c.Items[0] }\n\n\
        func (t Tax) Cart() Cart { return Cart{} }\n\nvar One = New()\n";
    let before = "package main\n\nimport (\n\t\"os\"\n\t\"x.org/y/shop\"\n)\n\nfunc run(cart *shop.Cart, all shop.Carts, s shop.Summer, ch chan shop.Item, in any) {\n\tHERE\n}\n";
    let (cart, item, tax) = ("Cart@shop/shop.go", "Item@shop/shop.go", "Tax@shop/shop.go");
    let lines = [
        ("cart.it()", cart),
        ("cart.Items[0].it()", item),
        ("for _, i := range cart.Items { i.it() }", item),
        ("for _, i := range cart.By { i.it() }", item),
        ("cart.By[\"a\"].it()", item),
        ("if i, ok := cart.By[\"a\"]; ok { i.it() }", item),
        ("cart.First().Price.it()", "Price@shop/shop.go"),
        ("cart.First().Price.Tax.it()", tax),
        // By way of what is embedded.
        ("cart.First().Price.Cart().it()", cart),
        ("a := shop.New()\n\ta.it()", cart),
        ("a, err := shop.Open(\"a\")\n\ta.it()", cart),
        ("a := shop.Cart{}\n\ta.it()", cart),
        ("a := &shop.Cart{}\n\ta.it()", cart),
        ("var a shop.Cart\n\ta.it()", cart),
        ("shop.One.it()", cart),
        ("for _, c := range all { c.it() }", cart),
        ("s.Sum().it()", tax),
        ("i := <-ch\n\ti.it()", item),
        ("a := in.(shop.Cart)\n\ta.it()", cart),
        ("switch a := in.(type) { case *shop.Cart: a.it() }", cart),
        ("a := make([]shop.Cart, 1)\n\ta[0].it()", cart),
        ("a := append(all, x)\n\ta[0].it()", cart),
        ("for _, i := range cart.Items[min(1, len(all)):] { i.it() }", item),
        ("for _, i := range cart.By[\"a\"].Price.Cart().Items { i.it() }", item),
        ("m := map[string][]shop.Item{}\n\tfor _, copy := range m[\"a\"] { copy.it() }", item),
        ("for _, i := range []shop.Item{{}, {}} { i.it() }", item),
        ("for _, i := range []struct{ a shop.Item }{{}} { i.a.it() }", item),
        ("a := map[string]*shop.Cart{\"a\": nil}\n\ta[\"a\"].it()", cart),
        ("[]shop.Item{{}}[0].it()", "?"),
        ("append([]shop.Item{}, x)[0].it()", item),
        ("cart.First().Price.Rate = 1.\n\tcart.it()", cart),
        ("x.it()", "?"),
    ];
    check("main.go", before, &lines, &[("go.mod", "module x.org/y\n"), ("shop/shop.go", shop)]);
}

/// Every place that may be meant counts, and none is said to be missing that may be there.
#[test]
fn what_has_it() {
    let places = |path: &str, text: &str| {
        let files = BTreeMap::from([(path.to_string(), FileId(0))]);
        let project = Project::new(files, Box::new(|_| Some(text.to_string())));
        let lines: BTreeSet<usize> = (0..text.lines().count()).collect();
        let (outline, used) = project.outline_of(path, text, &lines);
        let own = project.outline(path);
        let types =
            Types::new(&project, path, outline, crate::deep::imports::scan(path, text)).unwrap();
        let mut out = Vec::new();
        for one in used.iter().filter(|u| u.name == "it") {
            for of in types.of(&one.of) {
                out.push(match types.look_for(&of, &one.name, one.is_called) {
                    Looked::Here(homes, _) => {
                        let lines = homes.iter().flat_map(|h| own.places(&h.of, &h.name));
                        lines.map(|l| l.0.to_string()).collect::<Vec<_>>().join(" ")
                    }
                    Looked::Absent(_) => "absent".into(),
                    Looked::Unclear => "unclear".into(),
                });
            }
        }
        out.join(", ")
    };
    let both = "type A = { a: 1 } & (\n  | { it: 1 }\n  | { it: 2 }\n  | { b: 3 }\n);\nfunction f(a: A) { a.it }\n";
    assert_eq!(places("a.ts", both), "1 2");
    let bound = "type A = { a: 1 };\nfunction f<T extends A>(a: T): T { return a }\nf(b).it;\nfunction g(a: A) { a.it }\n";
    assert_eq!(places("a.ts", bound), "unclear, absent");
    // Two functions, each with a type of its own.
    let twice = "package a\n\nfunc b() {\n\ttype c struct {\n\t\td int\n\t}\n\tvar e c\n\te.it = 1\n}\n\n\
        func f() {\n\ttype c struct {\n\t\tit int\n\t}\n\tvar e c\n\te.it = 1\n}\n";
    assert_eq!(places("a.go", twice), "12, 12");
    let once = "package a\n\ntype c struct{ d int }\n\nfunc b(e c) {\n\te.it = 1\n}\n";
    assert_eq!(places("a.go", once), "absent");
}

#[test]
fn what_would_never_end() {
    // Those that need each other.
    let text = "class A { b = this.c || new A(); c = this.b; d() { return this.e() } e() { return this.d() } }\n\
        function f(a: A) { a.b.it(); a.c.it(); a.d().it() }\n";
    assert_eq!(its(&[("a.ts", text)])[..2], ["A@a.ts", "A@a.ts"]);
    // Each is twice the one before.
    let mut text = "const a0 = new A();\n".to_string();
    for n in 1..200 {
        text += &format!(
            "const a{n} = x ? [a{}, a{}] : {{ a: a{}, b: a{} }};\n",
            n - 1,
            n - 1,
            n - 1,
            n - 1
        );
    }
    text += "a199.it();\n";
    let start = std::time::Instant::now();
    assert_eq!(its(&[("a.js", &text)]).len(), 1);
    assert!(start.elapsed().as_secs() < 5, "{:?}", start.elapsed());
    // Half-written ends of a block.
    its(&[("a.go", "func a() {\n\tif b := c\n} else {\n}\n")]);
    its(&[("a.ts", "class A { @ }\n@x(1) class B {}\n")]);
    let text = "macro_rules! make { ($a:ident) => { fn $a() {} }; }\nimpl A { #[x }\nmake!(b);\n";
    its(&[("a.rs", text)]);
}
