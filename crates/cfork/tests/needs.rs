//! Checks of one's own work: what they take along of others', and whose a failure is.

mod harness;

use harness::{Agent, Project};
use serde_json::json;

const CART: &str = "import sys\n\n\ndef count(items):\n    return len(items)\n";

fn end(agent: &Agent) {
    agent.hook("SubagentStop", json!({ "stop_hook_active": false }));
}

/// A command that fails as a compiler does.
fn fails_at(places: &str) -> String {
    format!("cfork check --mine -- 'echo {places} && exit 3'; echo \"code $?\"")
}

#[test]
fn a_check_has_what_others_finished_and_it_uses() {
    let p = Project::new(&[("src/cart.py", CART)]);
    let main = p.agent("build the shop page");
    let (mut one, mut two) = (main.subagent("general-purpose"), main.subagent("general-purpose"));
    one.write("src/rates.py", "def rate():\n    return 3\n");
    one.write("src/price.py", "def total(items):\n    return 0\n");
    one.edit("src/price.py", "    return 0", "    from rates import rate\n    return rate()");
    one.write("src/broken.py", "def broken(:\n");
    two.edit("src/cart.py", "import sys\n", "import sys\nfrom price import total\n");
    two.edit("src/cart.py", "len(items)", "total(items)");
    let check = "cfork check --mine -- 'ls src && cd src && python3 -c \"import cart; print(cart.count([]) + 40, 0)\"'";
    // It is not finished, so it may be anything.
    let said = two.bash(check);
    assert!(said.contains("without what it uses and others are still working on: src/price.py of build-shop-page/helper (`total`)"), "{said}");
    assert!(!said.contains("43 0"), "{said}");
    end(&one);
    let said = two.bash(check);
    assert!(
        said.contains("with what it uses: src/price.py of build-shop-page/helper (`total`)"),
        "{said}"
    );
    // What that uses in turn, as it is now, and nothing else.
    assert!(said.contains("src/rates.py of") && said.contains("43 0"), "{said}");
    assert!(!said.contains("broken.py"), "{said}");
    // A commit has only what is its own, and says what it lacks if it is made nevertheless.
    let said = two.bash("cfork land -m Cart --lacking");
    assert!(
        said.contains("not committed yet: src/price.py of build-shop-page/helper (`total`)"),
        "{said}"
    );
    assert_eq!(p.git(&["show", "--name-only", "--format="]).trim(), "src/cart.py");
    p.sound();
}

/// The main agent is in the middle of its turn as long as its subagents work.
#[test]
fn what_the_main_agent_prepared_is_there_for_its_subagents() {
    let p = Project::new(&[("src/cart.py", CART)]);
    let mut main = p.agent("build the shop page");
    main.write("src/price.py", "def total(items):\n    return 43\n");
    std::thread::sleep(std::time::Duration::from_millis(5));
    let mut sub = main.subagent("general-purpose");
    sub.write("src/cart.py", "from price import total, tax\n\nprint(total([]))\n");
    main.write("src/tax.py", "def tax():\n    return 1\n");
    let said = sub.bash("cfork check --mine -- 'cat src/price.py; ls src'");
    assert!(
        said.contains("with what it uses: src/price.py of build-shop-page (`total`)"),
        "{said}"
    );
    assert!(said.contains("return 43") && !said.contains("\ntax.py"), "{said}");
}

/// "money" is a function inside of another one there, and a file here.
#[test]
fn what_is_inside_of_a_function_is_nobodys_need() {
    let p = Project::new(&[("shop/cart.py", CART)]);
    let main = p.agent("build the shop page");
    let (mut one, mut two) = (main.subagent("general-purpose"), main.subagent("general-purpose"));
    one.write(
        "shop/receipt.py",
        "def receipt(cart):\n    def money(cents):\n        return cents\n\n    return money(1)\n\n\nclass Roll:\n    def width(self):\n        return 40\n",
    );
    two.write("shop/money.py", "def dollars(cents):\n    return cents\n");
    two.edit("shop/cart.py", "import sys\n", "from shop.money import dollars\n");
    assert!(!two.bash("cfork land --dry-run").contains("uses"));
    two.edit("shop/cart.py", "import dollars\n", "import dollars\nfrom shop.receipt import Roll\n");
    two.edit("shop/cart.py", "len(items)", "Roll().width()");
    let said = two.bash("cfork land --dry-run");
    assert!(
        said.contains("shop/receipt.py of") && said.contains("`Roll`") && !said.contains("`money`"),
        "{said}"
    );
}

#[test]
fn a_file_that_defines_no_name_comes_by_its_own() {
    let p = Project::new(&[("src/page.ts", "export {};\n"), ("src/ui/index.ts", "export {};\n")]);
    let main = p.agent("build the shop page");
    let (mut one, mut two) = (main.subagent("general-purpose"), main.subagent("general-purpose"));
    one.write("src/cart.ts", "export default () => 1;\n");
    one.write("src/ui/button.ts", "export const Button = 1;\n");
    one.write("src/ui/index.ts", "export { Button } from \"./button\";\n");
    one.write("src/title.ts", "export const title = 1;\n");
    end(&one);
    two.write(
        "src/page.ts",
        "import cart from \"./cart\";\nimport { Button } from \"./ui\";\nconst title = cart(Button);\n",
    );
    let said = two.bash("cfork check --mine -- 'cat src/ui/index.ts; ls src src/ui'");
    assert!(said.contains("src/cart.ts of") && said.contains("button.ts"), "{said}");
    assert!(said.contains("from \"./button\""), "{said}");
    // Its own page has a title of its own.
    assert!(!said.contains("title.ts"), "{said}");
}

#[test]
fn a_failure_is_somebodys() {
    let old = "from price import total\n\n\ndef pay():\n    return total([])\n\n\ndef old():\n    return 1\n";
    let p = Project::new(&[
        ("src/cart.py", CART),
        ("src/price.py", "def total(items):\n    return 0\n"),
        ("src/pay.py", old),
    ]);
    let main = p.agent("build the shop page");
    let (mut one, mut two) = (main.subagent("general-purpose"), main.subagent("general-purpose"));
    one.write("src/tax.py", "def tax():\n    return 1\n");
    two.edit("src/cart.py", "import sys\n", "from tax import tax\n");
    two.edit("src/cart.py", "len(items)", "tax() + len(items)");
    two.edit("src/price.py", "def total(items):", "def total(items, rate):");
    let said = two.bash(&fails_at("src/cart.py:5:12: no tax"));
    assert!(said.contains("code 3"), "{said}");
    let want = "src/cart.py:5: yours, but uses `tax`, which build-shop-page/helper is still working on (src/tax.py)\nNothing for you to do there";
    assert!(said.contains(want), "{said}");
    let said = two.bash(&fails_at("src/pay.py:5:12: needs a rate; echo src/pay.py:9:1: odd"));
    let want = "src/pay.py:5: committed before, but uses `total`, which you changed (src/price.py)\n  src/pay.py:9: committed before";
    assert!(said.contains(want) && !said.contains("Nothing for you"), "{said}");
    // In the folder as it is.
    let merged = "cfork check -- 'echo src/tax.py:2:1: bad; echo src/cart.py:1:1: bad; exit 1'";
    let said = two.bash(merged);
    assert!(
        said.contains("src/tax.py:2: by build-shop-page/helper, who is still at work"),
        "{said}"
    );
    assert!(said.contains("src/cart.py:1: yours"), "{said}");
    // What works is nobody's fault.
    let said = two.bash("cfork check -- 'echo src/tax.py:2:1: fine'");
    assert!(said.contains("src/tax.py:2:1: fine") && !said.contains("whose"), "{said}");
}

/// Reading along changes nothing for the command.
#[test]
fn the_output_of_a_check_comes_as_it_is() {
    let p = Project::new(&[("a.txt", "one\n")]);
    let agent = p.agent("build the shop page");
    let said = agent.bash(
        "cfork check -- 'for i in 1 2 3; do echo out$i; echo err$i >&2; done; printf end' 2>&1",
    );
    assert!(said.contains("out1\nerr1\nout2\nerr2\nout3\nerr3\nend"), "{said}");
    let said =
        agent.bash("cfork check -- 'echo out; echo err >&2; exit 4' 2>/dev/null; echo \"code $?\"");
    assert!(said.contains("out\ncode 4") && !said.contains("err"), "{said}");
    // Something it leaves running does not hold it up.
    let before = std::time::Instant::now();
    agent.bash("cfork check -- 'sleep 30 & echo done'");
    assert!(before.elapsed() < std::time::Duration::from_secs(10));
}
