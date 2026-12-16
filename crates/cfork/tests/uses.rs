//! What a check of one's own work takes along of others', in the languages whose imports are
//! followed: what the code refers to, and nothing that only has the same name.

mod harness;

use harness::{Agent, Project};
use serde_json::json;

type Files<'a> = &'a [(&'a str, &'a str)];

fn end(agent: &Agent) {
    agent.hook("SubagentStop", json!({ "stop_hook_active": false }));
}

/// One writes `theirs` and ends its turn, another one writes `mine` and checks it. What is said to
/// come along, or nothing.
fn along(base: Files, theirs: Files, mine: Files) -> String {
    let p = Project::new(base);
    let main = p.agent("build the shop page");
    let (mut one, mut two) = (main.subagent("general-purpose"), main.subagent("general-purpose"));
    for (path, text) in theirs {
        one.write(path, text);
    }
    end(&one);
    for (path, text) in mine {
        two.write(path, text);
    }
    let said = two.bash("cfork check --mine -- true");
    assert!(said.contains("cfork: running on"), "{said}");
    let line = said.lines().find_map(|l| l.trim().strip_prefix("with what it uses: "));
    line.unwrap_or_default().replace(" of build-shop-page/helper", "")
}

fn has(said: &str, all: &[&str]) {
    assert!(all.iter().all(|one| said.contains(one)), "{all:?} in: {said}");
}

// ---- JavaScript and TypeScript ----

#[test]
fn js_passed_on_under_other_names() {
    let said = along(
        &[("src/page.ts", "export {};\n"), ("src/ui/index.ts", "export {};\n")],
        &[
            ("src/parts/add.ts", "export function add() {\n  return 1;\n}\n"),
            ("src/parts/star.ts", "export const star = 1;\n"),
            ("src/parts/other.ts", "export const other = 1;\n"),
            (
                "src/ui/index.ts",
                "export { add as sum } from \"../parts/add\";\nexport * from \"../parts/star\";\n",
            ),
        ],
        &[(
            "src/page.ts",
            "import {\n  sum as total,\n  star,\n} from \"./ui\";\n\nconsole.log(total(), star);\n",
        )],
    );
    has(&said, &["src/ui/index.ts", "src/parts/add.ts (`add`)", "src/parts/star.ts (`star`)"]);
    assert!(!said.contains("other.ts"), "{said}");
}

/// `cn` has two letters, and no line says `const alpha`.
#[test]
fn js_names_in_a_file_that_was_there() {
    let base = "export const old = 1;\n";
    let more = format!(
        "{base}\nexport function cn() {{\n  return 1;\n}}\nexport const {{ a: alpha }} = {{ a: 1 }};\n"
    );
    let files = [("src/page.ts", "export {};\n"), ("src/lib/utils.ts", base)];
    let theirs = [("src/lib/utils.ts", &more[..])];
    for mine in [
        "import { cn } from \"./lib/utils\";\nconsole.log(cn());\n",
        "import { alpha } from \"./lib/utils.js\";\nconsole.log(alpha);\n",
        "import * as lib from \"./lib/utils\";\nconsole.log(lib.alpha);\n",
        "const { cn: join } = require(\"./lib/utils\");\nconsole.log(join());\n",
    ] {
        has(&along(&files, &theirs, &[("src/page.ts", mine)]), &["src/lib/utils.ts"]);
    }
    let mine = "import { old } from \"./lib/utils\";\nconsole.log(old);\n";
    assert_eq!(along(&files, &theirs, &[("src/page.ts", mine)]), "");
}

#[test]
fn js_aliases_and_packages_of_the_project() {
    let base = [
        (
            "tsconfig.json",
            "{\n  // ours\n  \"compilerOptions\": { \"paths\": { \"~ui/*\": [\"./web/parts/*\"] }, },\n}\n",
        ),
        (
            "libs/money/package.json",
            "{ \"name\": \"@shop/money\", \"main\": \"./src/index.ts\" }\n",
        ),
        ("libs/money/src/index.ts", "export {};\n"),
        ("web/page.ts", "export {};\n"),
        ("package.json", "{ \"dependencies\": { \"react\": \"19\" } }\n"),
    ];
    let theirs = [
        ("web/parts/cart.ts", "export const total = 1;\n"),
        ("web/other/cart.ts", "export const total = 2;\n"),
        ("libs/money/src/index.ts", "export const euro = 1;\n"),
        ("web/react.ts", "export const useState = 1;\n"),
    ];
    let mine = "import { total } from \"~ui/cart\";\nimport { euro } from \"@shop/money\";\nimport { useState } from \"react\";\nconsole.log(total, euro, useState);\n";
    let said = along(&base, &theirs, &[("web/page.ts", mine)]);
    has(&said, &["web/parts/cart.ts (`total`)", "libs/money/src/index.ts (`euro`)"]);
    assert!(!said.contains("other/cart.ts") && !said.contains("react.ts"), "{said}");
}

#[test]
fn js_the_same_name_elsewhere_is_no_need() {
    let base = [("src/price.ts", "export const total = 1;\n"), ("src/page.ts", "export {};\n")];
    let theirs = [
        ("src/cart/price.ts", "export const total = 2;\n"),
        ("src/cart.ts", "export function sum() {\n  return 1;\n}\n"),
    ];
    let mine = "import { total } from \"./price\";\n\n// The sum of a cart.\nconst label = \"sum of the cart\";\nconst it = /cart's/;\nconsole.log(total, label, it);\n";
    assert_eq!(along(&base, &theirs, &[("src/page.ts", mine)]), "");
}

#[test]
fn js_methods_of_what_is_imported() {
    let cart = "export class Cart {\n  items = [];\n}\n";
    let more = "export class Cart {\n  items = [];\n  totalPrice() {\n    return 1;\n  }\n}\n";
    let base = [
        ("src/cart.ts", cart),
        (
            "src/page.ts",
            "import { Cart } from \"./cart\";\n\nconst cart = new Cart();\nconsole.log(cart);\n",
        ),
    ];
    let mine = "import { Cart } from \"./cart\";\n\nconst cart = new Cart();\nconsole.log(cart.totalPrice());\n";
    let said = along(&base, &[("src/cart.ts", more)], &[("src/page.ts", mine)]);
    has(&said, &["src/cart.ts (`totalPrice`)"]);
}

// ---- Rust ----

const MANIFEST: (&str, &str) =
    ("Cargo.toml", "[package]\nname = \"the-shop\"\nversion = \"0.1.0\"\n");

#[test]
fn rust_paths_and_what_passes_them_on() {
    let said = along(
        &[
            MANIFEST,
            ("src/lib.rs", "mod api;\nmod page;\n"),
            ("src/api.rs", "\n"),
            ("src/page.rs", "\n"),
        ],
        &[
            ("src/shop/mod.rs", "pub mod money;\n"),
            ("src/shop/money.rs", "pub fn add() -> u32 {\n    1\n}\n"),
            ("src/shop/extra.rs", "pub fn extra() {}\n"),
            ("src/api.rs", "pub use crate::shop::money::add as sum;\n"),
            ("src/lib.rs", "mod api;\nmod page;\nmod shop;\n"),
        ],
        &[(
            "src/page.rs",
            "use crate::api::{self, sum as total};\n\npub fn page() -> u32 {\n    total() + api::sum()\n}\n",
        )],
    );
    has(&said, &["src/api.rs", "src/shop/money.rs (`add`)", "src/shop/mod.rs", "src/lib.rs"]);
    assert!(!said.contains("extra.rs"), "{said}");
}

/// The module is declared by somebody else than who wrote it, and `impl Shop` is in several files.
#[test]
fn rust_methods_and_declarations() {
    let base = [
        MANIFEST,
        ("src/lib.rs", "mod page;\nmod stock;\npub struct Shop;\n"),
        ("src/stock.rs", "use crate::Shop;\n\nimpl Shop {}\n"),
        ("src/page.rs", "use crate::Shop;\n\nimpl Shop {}\n"),
    ];
    let stock = "use crate::Shop;\n\nimpl Shop {\n    pub fn left_over(&self) -> u32 {\n        1\n    }\n}\n";
    let mine = "use crate::Shop;\n\nimpl Shop {\n    pub fn page(&self) -> u32 {\n        self.left_over()\n    }\n}\n";
    let said = along(&base, &[("src/stock.rs", stock)], &[("src/page.rs", mine)]);
    has(&said, &["src/stock.rs (`left_over`)"]);

    let p = Project::new(&base);
    let main = p.agent("build the shop page");
    let (mut one, mut two) = (main.subagent("general-purpose"), main.subagent("general-purpose"));
    let mut three = main.subagent("general-purpose");
    one.write("src/tax.rs", "pub fn tax() -> u32 {\n    1\n}\n");
    three.edit("src/lib.rs", "mod stock;\n", "mod stock;\nmod tax;\n");
    end(&one);
    end(&three);
    two.write("src/page.rs", "pub fn page() -> u32 {\n    crate::tax::tax()\n}\n");
    let said = two.bash("cfork check --mine -- 'cat src/lib.rs'");
    has(&said, &["src/tax.rs of", "src/lib.rs of", "mod tax;"]);
    // Whoever declares a module needs its file.
    let said = along(
        &base,
        &[("src/tax.rs", "pub fn tax() {}\n")],
        &[("src/lib.rs", "mod page;\nmod stock;\nmod tax;\npub struct Shop;\n")],
    );
    has(&said, &["src/tax.rs"]);
}

#[test]
fn rust_the_same_name_elsewhere_is_no_need() {
    let base = [
        MANIFEST,
        ("src/lib.rs", "mod cart;\nmod page;\nmod price;\n"),
        ("src/cart.rs", "\n"),
        ("src/price.rs", "pub fn total() -> u32 {\n    1\n}\n"),
        ("src/page.rs", "\n"),
    ];
    let theirs = [
        ("src/cart/price.rs", "pub fn total() -> u32 {\n    2\n}\n"),
        ("src/cart.rs", "pub mod price;\npub fn sum() {}\n"),
        ("src/fs.rs", "pub fn read(_: &str) {}\n"),
    ];
    let mine = "use std::fs;\n\n/// The sum of a cart.\npub fn page<'a>() -> &'a str {\n    crate::price::total();\n    let _ = fs::read(\"x\");\n    \"sum of cart\"\n}\n";
    assert_eq!(along(&base, &theirs, &[("src/page.rs", mine)]), "");
}

// ---- Python ----

#[test]
fn python_constants_and_what_passes_them_on() {
    let base = [
        ("shop/__init__.py", ""),
        ("shop/rates.py", "OLD = 1\n"),
        ("shop/web/__init__.py", ""),
        ("shop/web/page.py", "import sys\n"),
    ];
    let theirs = [
        ("shop/rates.py", "OLD = 1\nRATE = 3\n"),
        ("shop/money/sums.py", "def add():\n    return 1\n"),
        ("shop/__init__.py", "from .money.sums import add as total\n"),
        ("shop/other.py", "def other():\n    return 1\n"),
    ];
    let mine = "import sys\nfrom ..rates import RATE\nfrom .. import total as sum_up\n\nprint(RATE, sum_up())\n";
    let said = along(&base, &theirs, &[("shop/web/page.py", mine)]);
    has(&said, &["shop/rates.py (`RATE`)", "shop/__init__.py", "shop/money/sums.py (`add`)"]);
    assert!(!said.contains("other.py"), "{said}");
    let mine = "import sys\nimport shop.money.sums as sums\n\nprint(f\"{sums.add()}\")\n";
    let said = along(&base, &theirs, &[("shop/web/page.py", mine)]);
    assert_eq!(said, "shop/money/sums.py (`add`)");
}

#[test]
fn python_the_same_name_elsewhere_is_no_need() {
    let base = [("app/price.py", "def total():\n    return 1\n"), ("app/page.py", "import sys\n")];
    let theirs = [
        ("shop/price.py", "def total():\n    return 2\n"),
        ("shop/json.py", "def loads():\n    return 2\n"),
        ("shop/cart.py", "def sum_up():\n    return 2\n"),
    ];
    let mine = "import json\nfrom app.price import total\n\n\ndef page():\n    \"\"\"As sum_up\n    of the cart.\"\"\"\n    return json.loads(\"1\") + total()  # sum_up of cart\n";
    assert_eq!(along(&base, &theirs, &[("app/page.py", mine)]), "");
}

// ---- Go ----

const GO: (&str, &str) = ("go.mod", "module example.com/shop\n\ngo 1.22\n");

#[test]
fn go_constants_in_a_group_and_packages() {
    let base = [GO, ("main.go", "package main\n\nfunc main() {}\n")];
    let theirs = [
        ("rates.go", "package main\n\nconst (\n\tOld  = 1\n\tRate = 3\n)\n"),
        ("internal/cash/calc.go", "package cash\n\nfunc Of() int { return 1 }\n"),
        ("internal/other/calc.go", "package other\n\nfunc Of() int { return 1 }\n"),
    ];
    let mine = "package main\n\nimport (\n\t\"fmt\"\n\n\tmoney \"example.com/shop/internal/cash\"\n)\n\nfunc main() {\n\tfmt.Println(Rate, money.Of())\n}\n";
    let said = along(&base, &theirs, &[("main.go", mine)]);
    has(&said, &["rates.go (`Rate`)", "internal/cash/calc.go (`Of`)"]);
    assert!(!said.contains("other/calc.go"), "{said}");
}

#[test]
fn go_the_same_name_elsewhere_is_no_need() {
    let base = [
        GO,
        ("main.go", "package main\n\nfunc main() {}\n"),
        ("cart/cart.go", "package cart\n\nfunc Total() int { return 1 }\n"),
    ];
    let theirs = [
        (
            "search.go",
            "package main\n\nfunc Index() int { return 1 }\n\nfunc sum() int { return 1 }\n",
        ),
        ("old/cart/cart.go", "package cart\n\nfunc Total() int { return 2 }\n"),
    ];
    let mine = "package main\n\nimport (\n\t\"strings\"\n\n\t\"example.com/shop/cart\"\n)\n\n// The sum of it.\nfunc main() {\n\tsum := strings.Index(\"sum\", \"m\")\n\tprintln(sum, cart.Total())\n}\n";
    assert_eq!(along(&base, &theirs, &[("main.go", mine)]), "");
}

// ---- in all of them ----

/// The one who adds a package is not always the one who uses it.
#[test]
fn packages_that_another_one_added() {
    let package = "{\n  \"dependencies\": {\n    \"react\": \"19\"\n  }\n}\n";
    let base = [
        ("package.json", package),
        ("package-lock.json", "{\n  \"a\": 1\n}\n"),
        ("src/page.ts", "export {};\n"),
        MANIFEST,
        ("src/lib.rs", "\n"),
    ];
    let theirs = [
        ("package.json", &package.replace("\"19\"", "\"19\",\n    \"@x/zod\": \"4\"")[..]),
        ("package-lock.json", "{\n  \"a\": 1,\n  \"zod\": 1\n}\n"),
        ("Cargo.toml", &format!("{}\n[dependencies]\nserde-json = \"1\"\n", MANIFEST.1)),
    ];
    let mine = "import { z } from \"@x/zod/mini\";\nconsole.log(z);\n";
    let said = along(&base, &theirs, &[("src/page.ts", mine)]);
    has(&said, &["package.json (`@x/zod/mini`)", "package-lock.json"]);
    assert!(!said.contains("Cargo.toml"), "{said}");
    let mine = "pub fn page() {\n    serde_json::to_string(1);\n}\n";
    assert_eq!(along(&base, &theirs, &[("src/lib.rs", mine)]), "Cargo.toml (`serde_json`)");
    // A feature that work needs which is needed itself.
    let toml = format!("{}\n[dependencies]\nrustix = {{ version = \"1\" }}\n", MANIFEST.1);
    let base = [("Cargo.toml", &toml[..]), ("src/lib.rs", "mod page;\n"), ("src/page.rs", "\n")];
    let theirs = [
        ("Cargo.toml", &toml.replace("\"1\" }", "\"1\", features = [\"pty\"] }")[..]),
        ("src/lib.rs", "mod output;\nmod page;\n"),
        ("src/output.rs", "use rustix::pty;\n\npub fn run() {\n    pty::open();\n}\n"),
    ];
    let mine = [("src/page.rs", "pub fn page() {\n    crate::output::run();\n}\n")];
    let said = along(&base, &theirs, &mine);
    has(&said, &["Cargo.toml (`rustix`)", "src/output.rs (`run`)", "src/lib.rs"]);
}

#[test]
fn a_package_that_was_there() {
    let package = "{\n  \"dependencies\": {\n    \"react\": \"19\"\n  }\n}\n";
    let base = [("package.json", package), ("src/page.ts", "export {};\n")];
    let more = package.replace("\"19\"", "\"19\",\n    \"zod\": \"4\"");
    let theirs = [("package.json", &more[..])];
    let mine = "import React from \"react\";\nconsole.log(React);\n";
    assert_eq!(along(&base, &theirs, &[("src/page.ts", mine)]), "");
}

/// What one needs is in the same file: an import that somebody else wrote there.
#[test]
fn an_import_that_another_one_wrote() {
    let base = [
        ("src/a.py", "import sys\n\n\ndef one():\n    return 1\n\n\ndef two():\n    return 2\n"),
        ("src/tax.py", "def tax():\n    return 1\n"),
    ];
    let p = Project::new(&base);
    let main = p.agent("build the shop page");
    let (mut one, mut two) = (main.subagent("general-purpose"), main.subagent("general-purpose"));
    one.edit("src/a.py", "import sys\n", "import sys\nfrom tax import tax\n");
    end(&one);
    two.edit("src/a.py", "    return 2\n", "    return tax()\n");
    let said = two.bash("cfork check --mine -- 'cat src/a.py'");
    has(&said, &["with what it uses: src/a.py of", "from tax import tax"]);
}
