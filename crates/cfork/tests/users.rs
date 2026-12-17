//! Who is told to check their use of a name: those whose own lines have it from the file that
//! changed, and nobody who only has the same word.

mod harness;

use harness::{Agent, Project};

type Files<'a> = &'a [(&'a str, &'a str)];

/// What changes in which file.
type Change<'a> = (&'a str, &'a str, &'a str);

/// Every file is written by an agent of its own, then one more makes the change.
fn check(base: Files, change: Change, name: &str, uses: Files, not: Files) {
    let p = Project::new(base);
    let write = |(n, &(path, text)): (usize, &(&str, &str))| {
        let mut agent = p.agent(&format!("Build part{n}"));
        agent.write(path, text);
        agent
    };
    let all: Vec<Agent> = uses.iter().chain(not).enumerate().map(write).collect();
    let mut other = p.agent("Change the library");
    let (path, old, new) = change;
    other.read(path);
    other.edit(path, old, new);
    for (n, (agent, (own, text))) in all.iter().zip(uses.iter().chain(not)).enumerate() {
        let seen = agent.bash("true");
        let told = seen.contains(&format!("check your use of `{name}`"));
        assert_eq!(told, n < uses.len(), "`{name}` of {path} in {own}:\n{text}\n{seen}");
        assert!(told || !seen.contains("check your use"), "{own}:\n{text}\n{seen}");
    }
}

// ---- JavaScript and TypeScript ----

const SHOP: Files = &[
    ("tsconfig.json", "{ \"compilerOptions\": { \"paths\": { \"@/*\": [\"./src/*\"] } } }\n"),
    (
        "src/lib/games.ts",
        "export interface GameRecord {\n  id: string;\n}\n\n\nexport const each = (rows: string[]) => rows;\n",
    ),
    ("src/lib/index.ts", "export * from \"./games\";\nexport { default } from \"./cart\";\n"),
    ("src/lib/cart.ts", "export default function Cart(a: number) {\n  return a;\n}\n"),
    ("src/app/rows.ts", "export const each = 1;\n"),
];

#[test]
fn ts_names_come_with_imports() {
    let uses = &[
        ("src/app/a.ts", "import { each } from \"../lib/games\";\n\neach([]);\n"),
        ("src/app/b.ts", "import { each as every } from \"@/lib/games\";\n\nevery([]);\n"),
        ("src/app/c.ts", "import * as games from \"../lib/games\";\n\ngames.each([]);\n"),
        ("src/app/d.ts", "import { each } from \"../lib\";\n\neach([]);\n"),
        ("src/app/e.ts", "const { each } = await import(\"../lib/games\");\n\neach([]);\n"),
        // Nobody knows where that is, but it is called the same.
        ("src/app/f.ts", "import { each } from \"shop-core/games\";\n\neach([]);\n"),
    ];
    let not = &[
        ("src/app/g.ts", "import { each } from \"./rows\";\n\nconsole.log(each);\n"),
        ("src/app/h.ts", "export const ids = (rows) => rows.map((each) => each.id);\n"),
        ("src/app/i.ts", "const each = 1;\nconsole.log(each);\n"),
        ("src/app/j.ts", "import { each } from \"lodash\";\n\neach([]);\n"),
        ("src/app/k.ts", "import { GameRecord } from \"../lib/games\";\n// each of them\n"),
        ("src/app/l.py", "for each in rows:\n    print(each)\n"),
        ("notes.md", "Call `each` of src/lib/games.ts.\n"),
    ];
    check(SHOP, ("src/lib/games.ts", "(rows: string[])", "(rows: number[])"), "each", uses, not);
    let uses = &[(
        "src/app/a.ts",
        "import { GameRecord } from \"@/lib/games\";\n\nexport const all: GameRecord[] = [];\n",
    )];
    let change = ("src/lib/games.ts", "interface GameRecord {", "interface GameRecord<T> {");
    check(SHOP, change, "GameRecord", uses, &[]);
}

#[test]
fn ts_default_imports_have_any_name() {
    let uses = &[
        ("src/app/a.ts", "import Basket from \"../lib/cart\";\n\nBasket(1);\n"),
        ("src/app/b.ts", "import Basket from \"../lib\";\n\nBasket(1);\n"),
    ];
    let not = &[
        ("src/app/c.ts", "import Basket from \"./rows\";\n\nBasket(1);\n"),
        ("src/app/d.ts", "class Cart {}\nconsole.log(new Cart());\n"),
    ];
    let change = ("src/lib/cart.ts", "Cart(a: number)", "Cart(a: number, b: number)");
    check(SHOP, change, "Cart", uses, not);
}

#[test]
fn ts_names_that_are_gone() {
    let uses = &[
        ("src/app/a.ts", "import { each } from \"../lib/games\";\n\neach([]);\n"),
        ("src/app/b.ts", "import { each } from \"../lib\";\n\neach([]);\n"),
    ];
    let not = &[("src/app/c.ts", "import { each } from \"./rows\";\n\nconsole.log(each);\n")];
    check(SHOP, ("src/lib/games.ts", "const each", "const every"), "each", uses, not);
}

/// An import that was there before does not make it the work of whoever edits that file.
#[test]
fn only_own_lines_count() {
    let page = "import { each as every } from \"../lib/games\";\n\nexport const one = 1;\n\n\n\nevery([]);\n";
    let p = Project::new(&[SHOP, &[("src/app/page.ts", page), ("src/app/row.ts", page)]].concat());
    let (mut a, mut b) = (p.agent("Build pages"), p.agent("Build rows"));
    a.edit("src/app/page.ts", "const one = 1", "const one = every([\"a\"])");
    b.edit("src/app/row.ts", "const one = 1", "const one = 2");
    let mut other = p.agent("Change the library");
    other.read("src/lib/games.ts");
    other.edit("src/lib/games.ts", "(rows: string[])", "(rows: number[])");
    let seen = a.bash("true");
    assert!(seen.contains("check your use of `each`"), "{seen}");
    let seen = b.bash("true");
    assert!(!seen.contains("check your use"), "{seen}");
}

/// Notes that agents really got, of names that are words as well.
#[test]
fn words_that_were_taken_for_names() {
    let base = &[
        ("src/run.ts", "const step = (n: number) => n;\nexport const run = () => step(1);\n"),
        ("src/auth.ts", "export const pass = (n: number) => n;\n"),
        ("src/random.ts", "export const choice = (n: number) => n;\n"),
        ("src/store.ts", "export function changed(n: number) {\n  return n;\n}\n"),
    ];
    let own = &[
        ("GUIDE.md", "Each step is a choice, see `step`.\n\nstep(1) has changed, pass it on.\n"),
        (
            "src/wizard.tsx",
            "export const Wizard = ({ step, choice }) => (\n  <p onClick={() => step(choice)}>{step}</p>\n);\n",
        ),
        ("src/watch.ts", "let changed = false;\nconst pass = 1;\nconsole.log(changed, pass);\n"),
        ("tools/check.py", "def check(step, choice, changed):\n    pass\n"),
        (
            "page.html",
            "<p>The next step</p>\n<script>\n  step(choice, changed, pass);\n</script>\n",
        ),
    ];
    for (path, name) in [
        ("src/run.ts", "step"),
        ("src/auth.ts", "pass"),
        ("src/random.ts", "choice"),
        ("src/store.ts", "changed"),
    ] {
        check(base, (path, "(n: number)", "(n: string)"), name, &[], own);
    }
}

// ---- Python ----

const PRICES: Files = &[
    ("shop/__init__.py", "from .price import total\n"),
    ("shop/price.py", "def total(items):\n    return len(items)\n"),
    ("shop/tax.py", "def total(items):\n    return 0\n"),
];

#[test]
fn python_names_come_with_imports() {
    let uses = &[
        ("shop/a.py", "from .price import total\n\nprint(total([]))\n"),
        ("shop/b.py", "from shop.price import total as whole\n\nprint(whole([]))\n"),
        ("bin/c.py", "import shop.price\n\nprint(shop.price.total([]))\n"),
        ("bin/d.py", "from shop.price import *\n\nprint(total([]))\n"),
        ("bin/e.py", "from shop import total\n\nprint(total([]))\n"),
        ("bin/f.py", "import shop.price as prices\n\nprint(prices.total([]))\n"),
    ];
    let not = &[
        ("shop/g.py", "from .tax import total\n\nprint(total([]))\n"),
        ("shop/h.py", "def show(total):\n    print(total)\n"),
        ("shop/i.py", "print(cart.total([]))\n"),
        ("shop/j.py", "from far.away import total\n\nprint(total([]))\n"),
        ("shop/k.ts", "import { total } from \"./price\";\n\ntotal([]);\n"),
    ];
    check(PRICES, ("shop/price.py", "total(items)", "total(items, tax)"), "total", uses, not);
    // With its old name gone, the star brings nothing any more.
    check(PRICES, ("shop/price.py", "def total", "def whole_sum"), "total", uses, not);
}

#[test]
fn names_in_the_same_file_need_no_import() {
    let gap = "\n".repeat(12);
    let text = format!(
        "def total(items):\n    return len(items)\n{gap}def label(item):\n    return item\n{gap}def name(item):\n    return item\n"
    );
    let p = Project::new(&[("shop/price.py", &text)]);
    let (mut a, mut b) = (p.agent("Build labels"), p.agent("Build names"));
    let (label, name) = ("def label(item):\n    return ", "def name(item):\n    return ");
    a.edit("shop/price.py", &format!("{label}item"), &format!("{label}total(item)"));
    b.edit("shop/price.py", &format!("{name}item"), &format!("{name}str(item)"));
    let mut other = p.agent("Change totals");
    other.read("shop/price.py");
    other.edit("shop/price.py", "def total(items):", "def total(items, tax):");
    let seen = a.bash("true");
    assert!(seen.contains("check your use of `total`"), "{seen}");
    let seen = b.bash("true");
    assert!(!seen.contains("check your use"), "{seen}");
}

// ---- Go ----

#[test]
fn go_packages_see_each_other() {
    let base = &[
        ("go.mod", "module x.org/shop\n"),
        (
            "cart/total.go",
            "package cart\n\nfunc Total(n int) int {\n\treturn whole(n)\n}\n\nfunc whole(m int) int {\n\treturn m\n}\n",
        ),
        ("tax/tax.go", "package tax\n\nfunc Total(n int) int {\n\treturn n\n}\n"),
    ];
    let uses = &[("cart/a.go", "package cart\n\nfunc A() int {\n\treturn whole(1)\n}\n")];
    let not = &[
        ("cart/b.go", "package cart\n\nfunc B(whole, n int) int {\n\treturn whole + n\n}\n"),
        (
            "cart/c.go",
            "package cart\n\nfunc C() int {\n\twhole, n := 1, 2\n\treturn whole + n\n}\n",
        ),
        ("app/d.go", "package app\n\nfunc D() int {\n\treturn whole(1)\n}\n"),
    ];
    let change = ("cart/total.go", "whole(m int)", "whole(m int64)");
    check(base, change, "whole", uses, not);
    let change = ("cart/total.go", "func whole(m int)", "func entire(m int)");
    check(base, change, "whole", uses, not);
    let page = |of: &str| {
        format!(
            "package app\n\nimport \"x.org/shop/{of}\"\n\nfunc Show{of}() int {{\n\treturn {of}.Total(1)\n}}\n"
        )
    };
    let (cart, tax) = (page("cart"), page("tax"));
    let change = ("cart/total.go", "Total(n int)", "Total(n int64)");
    check(base, change, "Total", &[("app/a.go", &cart)], &[("app/b.go", &tax)]);
}

// ---- Rust ----

#[test]
fn rust_paths_and_globs_lead_to_names() {
    let base = &[
        ("Cargo.toml", "[package]\nname = \"shop\"\n"),
        (
            "src/lib.rs",
            "pub mod cart;\npub mod tax;\nmod a;\nmod b;\nmod c;\nmod d;\nmod e;\nmod f;\nmod g;\npub use cart::total;\n",
        ),
        (
            "src/cart.rs",
            "pub fn total(n: u8) -> u8 {\n    n\n}\n\npub fn format(n: u8) -> u8 {\n    n\n}\n\n#[macro_export]\nmacro_rules! price {\n    () => {};\n}\n",
        ),
        ("src/tax.rs", "pub fn total(n: u8) -> u8 {\n    n\n}\n"),
    ];
    let uses = &[
        ("src/a.rs", "use crate::cart::total;\n\npub fn a() {\n    total(1);\n}\n"),
        ("src/b.rs", "pub fn b() {\n    crate::cart::total(1);\n}\n"),
        ("src/c.rs", "use super::cart::*;\n\npub fn c() {\n    total(1);\n}\n"),
        ("src/d.rs", "use crate::total as whole;\n\npub fn d() {\n    whole(1);\n}\n"),
    ];
    let not = &[
        ("src/e.rs", "use crate::tax::total;\n\npub fn e() {\n    total(1);\n}\n"),
        ("src/f.rs", "pub fn f() {\n    let total = 1;\n    drop(total);\n}\n"),
        ("src/g.rs", "use crate::cart::Cart;\n\npub fn g(cart: Cart) {\n    cart.total();\n}\n"),
    ];
    let change = ("src/cart.rs", "total(n: u8)", "total(n: u16)");
    check(base, change, "total", uses, not);
    let not = &[(
        "src/a.rs",
        "use super::cart::*;\n\npub fn a() -> String {\n    format!(\"{}\", 1)\n}\n",
    )];
    check(base, ("src/cart.rs", "format(n: u8)", "format(n: u16)"), "format", &[], not);
    let uses = &[("src/a.rs", "pub fn a() {\n    price!();\n}\n")];
    let not = &[("src/b.rs", "pub fn b(price: u8) {\n    drop(price);\n}\n")];
    check(base, ("src/cart.rs", "macro_rules! price", "macro_rules! cost"), "price", uses, not);
}

// ---- where nobody follows imports ----

#[test]
fn other_languages_go_by_names_that_say_enough() {
    let base = &[
        ("prices.js", "function formatPrice(a) {\n  return a;\n}\n\nfunction show(b) {}\n"),
        ("GameRecord.java", "class GameRecord {\n}\n"),
    ];
    let uses = &[
        ("a.html", "<script src=\"prices.js\"></script>\n<b onclick=\"show(1)\">Any</b>\n"),
        ("b.js", "// For prices.js\nshow(2);\n"),
    ];
    let not = &[
        ("c.html", "<b onclick=\"show(1)\">Any</b>\n"),
        ("d.js", "show(2);\n"),
        ("e.js", "import { x } from \"./x.js\";\nshow(x); // prices\n"),
    ];
    check(base, ("prices.js", "show(b)", "show(b, c)"), "show", uses, not);
    let uses =
        &[("a.html", "<b onclick=\"formatPrice(1)\">Any</b>\n"), ("b.js", "formatPrice(2);\n")];
    let not = &[("c.css", ".formatPrice {}\n"), ("d.py", "formatPrice(2)\n")];
    check(base, ("prices.js", "formatPrice(a)", "formatPrice(a, b)"), "formatPrice", uses, not);
    let uses = &[("Page.java", "class Page {\n  GameRecord first;\n}\n")];
    let change = ("GameRecord.java", "class GameRecord {", "class GameRecord<T> {");
    check(base, change, "GameRecord", uses, &[("Page.md", "A GameRecord\n")]);
}

/// Their imports are what is broken, whatever they take from it.
#[test]
fn a_deleted_file_concerns_who_imports_it() {
    let p = Project::new(SHOP);
    let (mut a, mut b) = (p.agent("Build pages"), p.agent("Build rows"));
    a.write("src/app/page.ts", "import * as games from \"@/lib/games\";\n\nshow(games);\n");
    b.write("src/app/row.ts", "import * as cart from \"@/lib/cart\";\n\nshow(cart);\n");
    p.agent("Clean up").bash("rm src/lib/games.ts");
    let seen = a.bash("true");
    assert!(seen.contains("src/lib/games.ts was deleted"), "{seen}");
    let seen = b.bash("true");
    assert!(!seen.contains("games.ts was"), "{seen}");
}
