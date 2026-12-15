// A toy of Clusterfork. The real one is written in Rust and looks after a whole folder, with new
// files, moves and Git; this one knows one restaurant. What they share is the idea: there is only
// a log of edits, each with what its author had seen, and every view is computed from it.
(function () {
  "use strict";

  // ---- the log and what is computed from it ----

  // An edit: { n, by, line, text, dep }, where `dep` is the edit of that line the author had seen
  // (0: none). `text: null` deletes, `after` makes a new line, `settles` ends the clash of that edit.
  function replay(base, log, shown) {
    const rows = base.map((l) => ({ ...l, tip: 0, past: [l.text] }));
    const gone = new Set(); // edits that are not in this view
    const lost = new Map(); // first losing edit -> the clash
    const rootOf = new Map();
    for (const e of log) {
      if (!shown(e) || gone.has(e.dep) || gone.has(e.settles)) {
        gone.add(e.n);
        continue;
      }
      if (e.settles) lost.delete(e.settles);
      if (e.yields) continue;
      let row = rows.find((r) => r.id === e.line);
      if (!row) {
        const at = rows.findIndex((r) => r.id === e.after);
        row = { id: e.line, text: e.text, by: e.by, tip: e.n, time: e.time, past: [e.text] };
        rows.splice(at < 0 ? rows.length - 1 : at + 1, 0, row);
        continue;
      }
      const root = rootOf.get(e.dep);
      if (root && lost.has(root)) {
        rootOf.set(e.n, root);
        lost.get(root).text = e.text;
        continue;
      }
      if (e.dep !== row.tip && !e.settles) {
        if (e.text === row.text) continue;
        rootOf.set(e.n, e.n);
        const seen = log.find((o) => o.n === e.dep);
        const before = seen ? seen.text : base.find((l) => l.id === e.line)?.text;
        lost.set(e.n, { n: e.n, line: e.line, by: e.by, text: e.text, before, winner: row.by });
        continue;
      }
      Object.assign(row, { before: row.text, text: e.text, by: e.by, tip: e.n, time: e.time });
      if (e.text !== null) row.past.push(e.text);
    }
    return { rows: rows.filter((r) => r.text !== null), clashes: [...lost.values()], gone };
  }

  // A branch is what its agent wrote, with what that builds on.
  function branch(log, by) {
    const want = new Set();
    for (let i = log.length - 1; i >= 0; i--) {
      const e = log[i];
      if (e.by !== by && !want.has(e.n)) continue;
      want.add(e.n);
      if (e.dep) want.add(e.dep);
      if (e.settles) want.add(e.settles);
    }
    return (e) => want.has(e.n);
  }

  // ---- menu.js, a language with one kind of statement ----

  const PROPERTY = /^(\s*)([A-Za-z_$][\w$]*)(\s*:\s*)("[^"]*"|-?\d+(?:\.\d+)?)(\s*,)(\s*(?:\/\/.*)?)$/;

  function property(text) {
    const m = PROPERTY.exec(text || "");
    return m && { key: m[2], value: m[4], rest: m[6] };
  }
  const line = (p) => `  ${p.key}: ${p.value},${p.rest || ""}`;

  function complaint(text) {
    if (/^\s*(\/\/.*)?$/.test(text) || PROPERTY.test(text)) return null;
    const m = /^\s*([\w$]+)\s*:\s*(.*)$/.exec(text);
    if (!m) return "Unexpected token";
    const value = m[2].replace(/\s*\/\/.*$/, "");
    if ((value.match(/"/g) || []).length % 2) return "Unterminated string";
    if (/^\d+,\d+/.test(value)) return "Unexpected number";
    if (/^[A-Za-z_$][\w$]*,?$/.test(value)) return `${value.replace(",", "")} is not defined`;
    if (!value.endsWith(",")) return 'Expected ","';
    return "Unexpected token";
  }

  function run(rows) {
    const shop = { name: "", sign: "", colour: "", tip: 0, dishes: [] };
    for (const [i, row] of rows.entries()) {
      if (row.fixed) continue;
      const text = complaint(row.text);
      if (text) return { error: { line: i + 1, id: row.id, by: row.by, text } };
      const p = property(row.text);
      if (!p) continue;
      const value = p.value.startsWith('"') ? p.value.slice(1, -1) : Number(p.value);
      if (p.key in shop && p.key !== "dishes") shop[p.key] = value;
      else shop.dishes.push({ name: spoken(p.key), price: value });
    }
    return { shop };
  }
  const spoken = (key) => key.replace(/([a-z])([A-Z])/g, "$1 $2").replace(/_/g, " ").toLowerCase();

  // Broken lines are held back, everything else goes through.
  const lastGood = (rows) =>
    rows.map((r) => (r.fixed || !complaint(r.text)
      ? r
      : { ...r, text: [...r.past].reverse().find((t) => t !== null && !complaint(t)) ?? "" }));

  // What somebody does who wants both changes to hold.
  function both(before, theirs, mine) {
    const [b, t, m] = [before, theirs, mine].map(property);
    if (!b || !t || !m) return null;
    const key = m.key === b.key ? t.key : m.key;
    let value = m.value;
    if (m.value === b.value) value = t.value;
    else if (t.value !== b.value && t.value !== m.value) {
      const words = t.value.startsWith('"') && m.value.startsWith('"');
      value = words
        ? `"${t.value.slice(1, -1)}, ${m.value.slice(1, -1).toLowerCase()}"`
        : String(Math.max(Number(t.value) || 0, Number(m.value) || 0));
    }
    return line({ key, value, rest: m.rest || t.rest });
  }

  // Two prices for one dish can't both hold.
  function haggled(before, theirs, mine) {
    const [b, t, m] = [before, theirs, mine].map((text) => property(text)?.value);
    return !!(t && m) && t !== m && t !== b && m !== b && !(t.startsWith('"') && m.startsWith('"'));
  }

  // ---- the staff ----

  const BASE = [
    { id: "top", text: "const menu = {", fixed: true },
    { id: "name", text: '  name: "Trattoria Main",' },
    { id: "sign", text: '  sign: "Open",' },
    { id: "colour", text: '  colour: "tomato",' },
    { id: "spaghetti", text: "  spaghetti: 9," },
    { id: "soup", text: "  soup: 6," },
    { id: "tiramisu", text: "  tiramisu: 5," },
    { id: "tip", text: "  tip: 0," },
    { id: "end", text: "};", fixed: true },
  ].map((l) => ({ by: null, ...l }));

  const change = (part, value) => (text) => {
    const p = property(text);
    return p && line({ ...p, [part]: value });
  };
  const key = (id, value) => ({ line: id, make: change("key", value) });
  const val = (id, value) => ({ line: id, make: change("value", value) });
  const rest = (id, value) => ({ line: id, make: change("rest", value) });
  const tell = (to, text) => ({ to, text });

  const STAFF = {
    rebrand: {
      colour: "a",
      steps: [
        val("name", '"Trattoria Rebase"'),
        key("spaghetti", "spaghettiCode"),
        val("colour", '"teal"'),
        tell("all", "We are teal now. Please feel teal."),
        key("soup", "bisque"),
        val("name", '"Merge & Basil"'),
        key("tiramisu", "tiramiTwo"),
        val("colour", '"rebeccapurple"'),
        tell("pricing", "Purple should be worth 2 more. Per dish."),
        val("name", '"Trattoria Main"'),
        tell("all", "The old name is back. The workshop went very well."),
        val("colour", '"tomato"'),
        key("spaghetti", "spaghetti"),
        key("tiramisu", "tiramisu"),
      ],
    },
    pricing: {
      colour: "b",
      steps: [
        val("spaghetti", "11"),
        val("soup", "7"),
        tell("soup", "Your soup costs 7 now. There is a spreadsheet."),
        val("tiramisu", "6.5"),
        val("tip", "15"),
        val("spaghetti", "13"),
        tell("all", "The tip was meant to be a surprise. Who looked?"),
        val("tip", "20"),
        val("spaghetti", "9"),
        val("soup", "6"),
        val("tiramisu", "5"),
        val("tip", "0"),
      ],
    },
    soup: {
      colour: "c",
      steps: [
        key("soup", "soupOfTheDay"),
        val("sign", '"Open-ish"'),
        rest("tiramisu", " // contains soup"),
        { insert: "  moreSoup: 8,", after: "soup" },
        tell("pricing", "I have touched only soup. And the sign. And the dessert."),
        key("soup", "soupOfYesterday"),
        val("sign", '"Open"'),
        rest("tiramisu", ""),
        { remove: true },
        tell("all", "Sorry about the second soup. It is gone."),
        key("soup", "soup"),
      ],
    },
  };
  const AGENTS = Object.keys(STAFF);

  const QUARRELS = [
    ["sign", '"Open late"', '"Cash only"'],
    ["name", '"Trattoria HEAD"', '"Detached Trattoria"'],
    ["colour", '"gold"', '"navy"'],
    ["sign", '"No shoes"', '"No forks"'],
  ];
  const ACCIDENTS = [
    ["spaghetti", "  spaghetti: 9,50,"],
    ["sign", '  sign: "Open,'],
    ["tip", "  tip: maybe,"],
  ];
  const DISHES = ["garlicBread: 4", "forkRental: 2", "regret: 12", "leftovers: 3"];

  if (typeof module !== "undefined") {
    module.exports = { replay, branch, run, both, lastGood, complaint, property, BASE, STAFF };
    return;
  }

  // ---- the page ----

  const root = document.getElementById("toy");
  if (!root) return;

  function el(tag, props, ...kids) {
    const node = document.createElement(tag);
    for (const [k, v] of Object.entries(props || {})) {
      if (k === "on") Object.entries(v).forEach(([name, f]) => node.addEventListener(name, f));
      else if (k in node && k !== "role") node[k] = v;
      else node.setAttribute(k, v);
    }
    node.append(...kids.filter((x) => x != null && x !== false));
    return node;
  }
  const button = (text, click, props) =>
    el("button", { type: "button", textContent: text, on: { click }, ...props });
  const put = (node, text) => {
    if (node.textContent !== text) node.textContent = text;
  };

  const calm = matchMedia("(prefers-reduced-motion: reduce)");
  const TICK = 70;
  let w; // the whole state
  let count = 0;

  function fresh() {
    return {
      base: BASE, log: [], hidden: new Set(), separate: false, table: "rebrand", app: "merged",
      running: !calm.matches, editing: null, error: null, quarrel: 0, accident: 0, dish: 0,
      clashes: new Map(),
      staff: Object.fromEntries(AGENTS.map((name, i) =>
        [name, { name, step: 0, wait: 12 + i * 22, draft: null, job: null }])),
    };
  }

  const colourOf = (by) => STAFF[by]?.colour || (by === "you" ? "you" : "none");
  const alone = (by) => w.separate || w.hidden.has(by);
  const merged = () => replay(w.base, w.log, (e) => !w.hidden.has(e.by));
  const viewOf = (by) => (alone(by) ? replay(w.base, w.log, branch(w.log, by)) : merged());
  const onScreen = () => (w.separate ? viewOf(w.table) : merged());
  const rowIn = (view, id) => view.rows.find((r) => r.id === id);
  const numberOf = (view, id) => view.rows.findIndex((r) => r.id === id) + 1;

  function record(by, edit) {
    const before = viewOf(by);
    const old = rowIn(before, edit.line);
    w.log.push({ n: ++count, by, time: Date.now(), dep: 0, ...edit });
    const n = count;
    if (!alone(by)) {
      const after = merged();
      const place = `menu.js:${numberOf(after, edit.line) || numberOf(before, edit.line)}`;
      const isLost = after.clashes.some((c) => c.n === n);
      if (old?.by && old.by !== by && !isLost && !edit.yields && !alone(old.by)) {
        note(old.by, "news", `${place}, by ${by}:`, {
          diff: [old.text, edit.text ?? null],
        });
      }
    }
    watchClashes();
    watchApp();
    return n;
  }

  // Both sides hear about a clash, and whoever came later is asked to settle it.
  function watchClashes() {
    if (w.separate) return;
    const view = merged();
    const open = new Map(view.clashes.map((c) => [c.n, c]));
    for (const [n, c] of w.clashes) {
      if (open.has(n)) continue;
      w.clashes.delete(n);
      c.item?.querySelector(".t-acts")?.remove();
    }
    for (const c of open.values()) {
      if (w.clashes.has(c.n)) continue;
      w.clashes.set(c.n, c);
      const row = rowIn(view, c.line);
      const place = `menu.js:${numberOf(view, c.line)}`;
      const id = `e${c.n}`;
      const mixed = row && both(c.before, row.text, c.text);
      c.haggled = haggled(c.before, row?.text, c.text);
      if (c.winner && c.winner !== c.by) {
        note(c.winner, "news", `clash ${id} at ${place}: ${c.by} also changed this line. Yours is in the file; ${c.by} ${c.by === "you" ? "were" : "was"} asked to settle it.`);
      }
      c.item = note(c.by, "todo", `clash ${id} at ${place}: ${c.winner || "somebody"} changed this first, and you had not seen that. Yours is kept, but not in the file. Settle it.`, {
        sides: [row ? row.text : "(deleted)", c.text ?? "(deleted)"],
        acts: [
          mixed && [c.haggled ? "Take the higher price" : "Keep both", () => settle(c, mixed)],
          [`cfork yield ${id}`, () => settle(c, null)],
        ].filter(Boolean),
      });
      announce(`Clash on line ${numberOf(view, c.line)} between ${c.winner} and ${c.by}. ${c.by} is asked to settle it.`);
      const s = w.staff[c.by];
      if (s) Object.assign(s, { draft: null, job: { kind: "settle", n: c.n }, wait: 130 });
    }
  }

  function settle(c, text) {
    if (!w.clashes.has(c.n)) return;
    const row = rowIn(merged(), c.line);
    if (text === null || !row) {
      record(c.by, { line: c.line, settles: c.n, yields: true, text: null });
      note(c.by, "quiet", `Settled: line ${numberOf(merged(), c.line)} keeps what is in the file.`);
    } else {
      record(c.by, { line: c.line, settles: c.n, text, dep: row.tip });
      note(c.by, "quiet", c.haggled
        ? "Settled: the higher price. It is a restaurant."
        : "Settled: both changes hold. Nobody had to open a merge tool.");
    }
    announce("Clash settled.");
    draw();
  }

  // Whoever broke the app is told, once. The others are left alone.
  function watchApp() {
    if (w.separate) return;
    const { error } = run(merged().rows);
    if (w.error && (!error || error.id !== w.error.id)) {
      const was = w.error;
      w.error = null;
      was.item?.querySelector(".t-acts")?.remove();
      if (was.told) note(was.by, "news", "The app works again (menu.js).");
      announce("The app works again.");
    }
    if (error && !w.error) w.error = { ...error, delay: 18 };
  }

  function blame() {
    const e = w.error;
    e.told = true;
    const spared = AGENTS.filter((a) => a !== e.by && !w.hidden.has(a));
    e.item = note(e.by, "todo", `The app is broken at menu.js:${e.line}: ${e.text}`, {
      acts: e.by === "you" ? [["Take it back", () => repair(e)]] : [],
    });
    note(null, "quiet", `${list(spared)}: not told. ${spared.length > 1 ? "They" : "It"} would only have apologised.`);
    announce(`The app is broken on line ${e.line}. Only ${e.by} is told.`);
    const s = w.staff[e.by];
    if (s) Object.assign(s, { draft: null, job: { kind: "repair" }, wait: 75 });
  }

  function repair(e) {
    const row = rowIn(merged(), e.id);
    if (!row || !complaint(row.text)) return;
    record(e.by, { line: e.id, dep: row.tip, text: lastGood([row])[0].text });
    draw();
  }

  const list = (names) =>
    names.length < 2 ? names.join("") : `${names.slice(0, -1).join(", ")} and ${names.at(-1)}`;

  // ---- agents at work ----

  function begin(name, id, text, accident) {
    const view = viewOf(name);
    const row = rowIn(view, id);
    if (!row || text == null || text === row.text) return false;
    let pre = 0;
    let post = 0;
    const [a, b] = [row.text, text];
    while (pre < a.length && pre < b.length && a[pre] === b[pre]) pre++;
    while (post < a.length - pre && post < b.length - pre && a.at(-1 - post) === b.at(-1 - post)) post++;
    Object.assign(w.staff[name], {
      draft: {
        id, text, dep: row.tip, accident, at: 0, pre: a.slice(0, pre), post: post ? a.slice(-post) : "",
        out: a.slice(pre, a.length - post), in: b.slice(pre, b.length - post),
      },
    });
    return true;
  }

  function finish(s) {
    const d = s.draft;
    s.draft = null;
    s.wait = 25 + Math.random() * 45;
    record(s.name, { line: d.id, text: d.text, dep: d.dep });
  }

  const busy = (name, id) =>
    !alone(name) && AGENTS.some((a) => a !== name && !alone(a) && w.staff[a].draft?.id === id);

  function next(s, hurry) {
    const { steps } = STAFF[s.name];
    const step = steps[s.step % steps.length];
    const view = viewOf(s.name);
    if (step.to) {
      if (!alone(s.name)) note(step.to, "message", `message from ${s.name}: ${step.text}`);
    } else if (step.insert) {
      if (view.rows.length < 12) {
        s.extra = `${s.name}-${s.step}`;
        record(s.name, { line: s.extra, after: step.after, text: step.insert });
      }
    } else if (step.remove) {
      const row = rowIn(view, s.extra);
      if (row) record(s.name, { line: row.id, text: null, dep: row.tip });
    } else {
      if (busy(s.name, step.line)) {
        s.wait = 12;
        return; // Somebody is on that line. It can wait; it has nowhere else to be.
      }
      const row = rowIn(view, step.line);
      const text = row && step.make(row.text);
      if (text && text !== row.text) {
        if (hurry) record(s.name, { line: step.line, text, dep: row.tip });
        else begin(s.name, step.line, text);
      }
    }
    s.step++;
    if (!s.draft) s.wait = 20 + Math.random() * 30;
  }

  function tick() {
    if (!w.running || !seen || document.hidden || w.bill) return;
    if (w.error && !w.error.told && --w.error.delay <= 0) blame();
    for (const s of Object.values(w.staff)) {
      if (s.draft) {
        const d = s.draft;
        d.at += calm.matches ? 1000 : 1;
        if (d.at > d.out.length + d.in.length + 6 + (d.late || 0)) finish(s);
      } else if (--s.wait <= 0) {
        if (s.job?.kind === "settle") {
          const c = w.clashes.get(s.job.n);
          s.job = null;
          const row = c && rowIn(merged(), c.line);
          if (c) settle(c, row ? both(c.before, row.text, c.text) : null);
        } else if (s.job?.kind === "repair") {
          s.job = null;
          if (w.error) repair(w.error);
        } else next(s);
      }
    }
    tidy();
    draw();
  }

  // Nobody wants to scroll through a toy's history: now and then everything is landed.
  function tidy() {
    const still = !w.editing && !w.clashes.size && !w.hidden.size && !w.error && !w.separate;
    if (w.log.length < 60 || !still || AGENTS.some((a) => w.staff[a].draft)) return;
    land();
    note(null, "quiet", 'cfork land --all -m "Dinner"');
  }
  function land() {
    w.base = merged().rows.map(({ id, text, by, fixed, before }) => ({ id, text, by, fixed, before }));
    w.log = [];
  }

  // ---- what the visitor can do ----

  function start() {
    w.running = true;
    draw();
  }

  function quarrel() {
    const free = AGENTS.filter((a) => !w.hidden.has(a) && !w.staff[a].job);
    if (w.separate || free.length < 2) return;
    const [id, one, two] = QUARRELS[w.quarrel++ % QUARRELS.length];
    const i = w.quarrel % free.length;
    const pair = [free[i], free[(i + 1) % free.length]];
    const row = rowIn(merged(), id);
    if (!row) return;
    AGENTS.forEach((a) => {
      if (w.staff[a].draft?.id === id || pair.includes(a)) w.staff[a].draft = null;
    });
    begin(pair[0], id, change("value", one)(row.text));
    begin(pair[1], id, change("value", two)(row.text));
    if (w.staff[pair[1]].draft) w.staff[pair[1]].draft.late = 14;
    announce(`${pair[0]} and ${pair[1]} both start changing line ${numberOf(merged(), id)}.`);
    start();
  }

  function crash() {
    const free = AGENTS.filter((a) => !w.hidden.has(a) && !w.staff[a].job);
    if (w.separate || w.error || !free.length) return;
    const [id, text] = ACCIDENTS[w.accident++ % ACCIDENTS.length];
    const name = free[w.accident % free.length];
    AGENTS.forEach((a) => {
      if (w.staff[a].draft?.id === id) w.staff[a].draft = null;
    });
    if (begin(name, id, text)) announce(`${name} is about to make a small mistake.`);
    start();
  }

  function hide(name, sure) {
    const back = w.hidden.has(name);
    if (!back && !sure) {
      const own = new Set(w.log.filter((e) => e.by === name).map((e) => e.n));
      const with_ = replay(w.base, w.log, (e) => !w.hidden.has(e.by) && e.by !== name);
      const others = w.log.filter((e) => with_.gone.has(e.n) && !own.has(e.n) && !w.hidden.has(e.by));
      if (others.length) {
        note("you", "command", `$ cfork hide ${name}`, {
          more: "this would also hide work that builds on it:\n" +
            [...new Set(others.map((e) => e.by))]
              .map((b) => `  ${b}: ${others.filter((e) => e.by === b).map((e) => `e${e.n}`).slice(-5).join(", ")}`)
              .join("\n"),
          acts: [[`cfork hide ${name} --yes`, (ev) => {
            ev.target.closest(".t-acts").remove();
            hide(name, true);
          }]],
        });
        announce(`Others have built on ${name}'s work. Confirm in the notes to hide it all.`);
        return;
      }
    }
    const s = w.staff[name];
    s.draft = null;
    s.job = null;
    if (back) w.hidden.delete(name);
    else w.hidden.add(name);
    note(name, "news", back
      ? "you put your branch back into the shared folder. Work there again."
      : "you took your branch out of the shared folder. Go on as before, in a private copy. Others do not see it.");
    announce(back ? `${name} is back in the folder.` : `${name} is hidden. The app is shown without its work.`);
    watchClashes();
    watchApp();
    draw();
  }

  function tables(separate) {
    if (w.separate === separate && !w.bill) return;
    const running = w.running;
    if (separate) {
      // Everybody starts from the same commit. This is the last thing they will agree on.
      const base = run(merged().rows).error || w.clashes.size ? BASE : (land(), w.base);
      w = { ...fresh(), base, separate: true, running };
    } else {
      w = { ...fresh(), running };
    }
    notes.replaceChildren();
    if (separate) {
      note(null, "quiet", "Four worktrees, four copies of menu.js. No notes, no clashes, no messages. Nobody knows anything. It is very peaceful.");
      announce("Separate worktrees. Everybody has a copy of their own.");
    } else {
      welcome();
      announce("Back in one folder.");
    }
    draw();
  }

  function mergeDay() {
    for (const s of Object.values(w.staff)) {
      s.draft = null;
      for (let i = 0; i < 14 && w.log.filter((e) => e.by === s.name).length < 5; i++) next(s, true);
      s.draft = null;
    }
    const all = replay(w.base, w.log, () => true);
    const lines = [...new Set(all.clashes.map((c) => c.line))].map((id) => {
      const first = w.base.find((l) => l.id === id);
      const sides = [...AGENTS, "you"].map((by) => ({ by, text: rowIn(viewOf(by), id)?.text ?? null }))
        .filter((s) => s.text !== first?.text);
      return { first, sides };
    }).filter((l) => new Set(l.sides.map((s) => s.text)).size > 1);
    w.bill = { lines, edits: w.log.length };
    draw();
    bill.querySelector("h3").focus();
  }

  function why(id) {
    const view = onScreen();
    const row = rowIn(view, id);
    const at = `$ cfork why menu.js:${numberOf(view, id)}`;
    if (!row.by) return note("you", "command", at, { more: "landed before anybody here got up" });
    const ago = row.time ? `, ${Math.max(1, Math.round((Date.now() - row.time) / 1000))} s ago` : ", landed";
    note("you", "command", at, {
      more: `${row.by}${row.tip ? `, e${row.tip}` : ""}${ago}` +
        (row.before ? `\nbefore that: ${row.before.trim()}` : ""),
    });
  }

  function edit(id) {
    const row = rowIn(w.separate ? viewOf("you") : merged(), id);
    if (!row || row.fixed) return;
    if (w.separate) w.table = "you";
    w.editing = { id, dep: row.tip, was: row.text };
    draw();
    const input = lines.get(id).input;
    input.value = row.text;
    input.focus();
    const value = /^(.*?:\s*"?)([^",]+)/.exec(row.text);
    if (value) input.setSelectionRange(value[1].length, value[0].length);
  }

  function save(keep) {
    const e = w.editing;
    if (!e) return;
    w.editing = null;
    const text = lines.get(e.id).input.value;
    if (keep && text !== e.was) {
      record("you", { line: e.id, text: text.trim() ? text : null, dep: e.dep });
    }
    draw();
  }

  function addDish() {
    const view = w.separate ? viewOf("you") : merged();
    if (view.rows.length > 12) {
      note(null, "quiet", "The kitchen can't cook more than this. It can barely cook this.");
      return;
    }
    if (w.separate) w.table = "you";
    const id = `you-${count + 1}`;
    const last = view.rows.filter((r) => !r.fixed && r.id !== "tip").at(-1);
    record("you", { line: id, after: last?.id, text: `  ${DISHES[w.dish++ % DISHES.length]},` });
    draw();
    edit(id);
  }

  // ---- drawing ----

  const said = el("p", { className: "t-said", role: "status" });
  const announce = (text) => put(said, text);

  const chips = {};
  const people = el("ul", { className: "t-people" }, ...[...AGENTS, "you"].map((name) => {
    const doing = el("span", { className: "t-doing" });
    const toggle = name === "you" ? null : button("Hide", () => hide(name));
    chips[name] = { doing, toggle, item: null };
    return (chips[name].item = el("li", { className: `t-who t-${colourOf(name)}` },
      el("span", { className: "t-name", textContent: name }), doing, toggle));
  }));

  const tabs = el("div", { className: "t-tabs", role: "group", "aria-label": "Whose copy to show" },
    ...[...AGENTS, "you"].map((name) =>
      button(name === "you" ? "yours" : name, () => { w.table = name; draw(); },
        { className: `t-tab t-${colourOf(name)}`, value: name })));
  const fileName = el("span", { className: "t-title", textContent: "menu.js" });
  const code = el("ol", { className: "t-code", "aria-label": "menu.js" });
  const add = button("+ a dish", addDish, { className: "t-add" });
  const lines = new Map();

  function lineFor(row) {
    if (lines.has(row.id)) return lines.get(row.id);
    const l = { id: row.id };
    l.no = button("", () => why(row.id), { className: "t-no" });
    l.text = button("", () => edit(row.id), { className: "t-text", disabled: !!row.fixed });
    l.drafts = el("span", { className: "t-drafts", "aria-hidden": "true" });
    l.input = el("input", {
      className: "t-input", hidden: true, spellcheck: false, autocomplete: "off",
      on: {
        blur: () => save(true),
        keydown: (ev) => {
          if (ev.key !== "Enter" && ev.key !== "Escape") return;
          ev.preventDefault();
          save(ev.key === "Enter");
          l.text.focus();
        },
      },
    });
    l.input.setAttribute("autocapitalize", "off");
    l.li = el("li", {}, l.no, l.text, l.drafts, l.input);
    lines.set(row.id, l);
    return l;
  }

  function drawFile(view) {
    const nodes = view.rows.map((row, i) => {
      const l = lineFor(row);
      const drafts = AGENTS.filter((a) => (w.separate ? a === w.table : !w.hidden.has(a)))
        .map((a) => [a, w.staff[a].draft]).filter(([, d]) => d?.id === row.id);
      const editing = w.editing?.id === row.id;
      const clash = !w.separate && view.clashes.some((c) => c.line === row.id);
      l.li.className = `t-line t-${colourOf(row.by)}${clash ? " t-clash" : ""}` +
        (!row.fixed && complaint(row.text) ? " t-bad" : "");
      put(l.no, String(i + 1));
      l.no.setAttribute("aria-label", `Line ${i + 1}${row.by ? `, by ${row.by}` : ""}. Who wrote this?`);
      put(l.text, row.text);
      if (!row.fixed) l.text.setAttribute("aria-label", `Edit line ${i + 1}: ${row.text.trim()}`);
      l.text.hidden = editing;
      l.text.classList.toggle("t-under", drafts.length > 0);
      l.input.hidden = !editing;
      l.input.setAttribute("aria-label", `Line ${i + 1}`);
      l.drafts.hidden = editing || !drafts.length;
      l.drafts.replaceChildren(...drafts.map(([a, d], k) => {
        const cut = Math.max(0, d.out.length - d.at);
        const more = Math.max(0, d.at - d.out.length);
        const pre = k ? d.pre.trimStart() : d.pre;
        return el("span", { className: `t-draft t-${colourOf(a)}` },
          pre + d.out.slice(0, cut) + d.in.slice(0, more), el("i", {}), d.post);
      }));
      return l.li;
    });
    // Moving a node would take the focus from it, so only touch the list if it has changed.
    if (nodes.length !== code.children.length || nodes.some((n, i) => code.children[i] !== n)) {
      for (const child of [...code.children]) if (!nodes.includes(child)) child.remove();
      nodes.forEach((n, i) => {
        if (code.children[i] !== n) code.insertBefore(n, code.children[i] || null);
      });
    }
  }

  const views = ["merged", "last-good"].map((name) =>
    button(name, () => { w.app = name; draw(); }, { className: "t-tab", value: name }));
  const appBar = el("div", { className: "t-tabs", role: "group", "aria-label": "Which view the app runs on" }, ...views);
  const shop = el("div", { className: "t-shop" });
  let drawn = "";

  function drawApp(view) {
    const good = w.app === "last-good" && !w.separate;
    const out = run(good ? lastGood(view.rows) : view.rows);
    const now = JSON.stringify(out);
    if (now === drawn) return;
    drawn = now;
    if (out.error) {
      shop.className = "t-shop t-broken";
      shop.style.removeProperty("--shop");
      shop.replaceChildren(
        el("div", { className: "t-awning" }),
        el("div", { className: "t-menu" },
          el("p", { className: "t-closed", textContent: "Closed" }),
          el("p", { className: "t-error", textContent: `menu.js:${out.error.line}` }, el("br"), out.error.text),
          el("p", { className: "t-tip", textContent: "The last-good view is still serving." })));
      if (w.separate) shop.querySelector(".t-tip").remove();
      return;
    }
    const { name, sign, colour, dishes, tip } = out.shop;
    shop.className = "t-shop";
    if (typeof colour === "string" && CSS.supports("color", colour)) shop.style.setProperty("--shop", colour);
    else shop.style.removeProperty("--shop");
    shop.replaceChildren(
      el("div", { className: "t-awning" }),
      el("div", { className: "t-menu" },
        el("p", { className: "t-shopname", textContent: String(name) || "(no name)" }),
        el("p", { className: "t-sign", textContent: String(sign) || "?" }),
        el("ul", {}, ...dishes.map((d) => el("li", {},
          el("span", { textContent: d.name }),
          el("span", { textContent: typeof d.price === "number" ? d.price.toFixed(2) : d.price })))),
        el("p", { className: "t-tip", textContent: `Tip: ${tip}${typeof tip === "number" ? " %" : ""}` })));
  }

  const notes = el("ol", { className: "t-notes", tabIndex: 0, "aria-label": "Notes, newest first" });

  function note(to, kind, text, extra) {
    const { diff, sides, more, acts } = extra || {};
    const head = { todo: "To do: ", news: "No action needed: " }[kind];
    const pairs = diff
      ? [["-", diff[0]], ["+", diff[1]]]
      : sides ? [["in the file", sides[0]], ["yours", sides[1]]] : [];
    const item = el("li", { className: `t-note t-${kind} t-${colourOf(to)}` },
      to != null && el("b", { className: "t-to", textContent: kind === "command" ? "you" : `to ${to}` }),
      el("span", { className: "t-what" }, head && el("strong", { textContent: head }), text),
      ...pairs.filter(([, t]) => t !== null).map(([mark, t]) =>
        el("code", {}, el("span", { className: "t-mark", textContent: mark }), ` ${t.trim()}`)),
      more && el("pre", { textContent: more }),
      acts?.length > 0 && el("span", { className: "t-acts" }, ...acts.map(([label, f]) => button(label, f))));
    notes.prepend(item);
    while (notes.children.length > 40) notes.lastChild.remove();
    notes.scrollTop = 0;
    return item;
  }

  function welcome() {
    note(null, "quiet", "Click a line and type; Enter saves. Click a line number to ask who it was.");
  }

  const bill = el("div", { className: "t-bill", hidden: true });

  function drawBill() {
    const was = bill.hidden;
    bill.hidden = !w.bill;
    stage.hidden = !!w.bill;
    if (!w.bill || !was) return;
    const { lines: rows, edits } = w.bill;
    const price = (what, n) => el("li", { className: "t-row" }, el("span", { textContent: what }), el("span", { textContent: String(n) }));
    bill.replaceChildren(
      el("h3", { textContent: "Merge day", tabIndex: -1 }),
      el("p", { textContent: "Separate tables, one bill." }),
      el("ul", {},
        price("Copies of the same folder", 4),
        price("Edits", edits),
        price("Times anybody knew about the others", 0),
        price(rows.length === 1 ? "Line with a conflict" : "Lines with a conflict", rows.length)),
      rows.length
        ? el("ul", { className: "t-conflicts" }, ...rows.map(({ first, sides }) => el("li", {},
          el("code", { textContent: first ? first.text.trim() : "(new line)" }),
          ...sides.map((s) => el("code", { className: `t-${colourOf(s.by)}` },
            el("b", { textContent: s.by }), ` ${s.text === null ? "(deleted)" : s.text.trim()}`)))))
        : el("p", { textContent: "No conflicts. Separate tables were the right choice. It happens, and then you should sit that way." }),
      el("p", { className: "t-total" }, el("span", { textContent: "To be paid by" }),
        el("span", { textContent: rows.length ? "whoever merges last" : "nobody" })),
      el("p", { className: "t-fine", textContent: "Toy numbers from a toy restaurant whose staff is written to overlap. In one folder they see each other's lines before they change them. If the work doesn't overlap, separate worktrees cost nothing on merge day." }),
      button("Push the tables together", () => {
        tables(false);
        controls.tables.focus();
      }));
  }

  const controls = {
    run: button("", () => { w.running = !w.running; draw(); }),
    clash: button("Start a clash", quarrel),
    crash: button("Break the app", crash),
    tables: button("Separate worktrees", () => tables(!w.separate), { role: "switch", className: "t-switch" }),
    merge: button("Skip to merge day", mergeDay, { className: "t-main" }),
    reset: button("Wipe the table", () => {
      const { running } = w;
      w = { ...fresh(), running };
      notes.replaceChildren();
      welcome();
      draw();
    }),
  };

  function draw() {
    const view = onScreen();
    root.classList.toggle("t-apart", w.separate);
    drawBill();
    people.hidden = !!w.bill;
    if (!w.bill) {
      drawFile(view);
      drawApp(view);
    }
    for (const name of [...AGENTS, "you"]) {
      const { doing, toggle, item } = chips[name];
      const s = w.staff[name];
      const hidden = w.hidden.has(name);
      const clash = [...w.clashes.values()].some((c) => c.by === name);
      const broke = w.error?.told && w.error.by === name;
      item.classList.toggle("t-hidden", hidden);
      put(doing, clash ? "has a clash to settle" : broke ? "broke the app"
        : hidden ? "in a private copy"
          : name === "you" ? (w.editing ? "typing" : w.log.some((e) => e.by === "you") ? "one of them now" : "not involved yet")
            : !w.running ? "paused" : s.draft ? "typing" : "thinking");
      if (toggle) {
        put(toggle, hidden ? "Unhide" : "Hide");
        toggle.setAttribute("aria-label", `${hidden ? "Unhide" : "Hide"} ${name}`);
        toggle.hidden = w.separate;
      }
    }
    put(fileName, w.separate ? "menu.js, in" : "menu.js");
    tabs.hidden = !w.separate;
    for (const t of tabs.children) t.setAttribute("aria-pressed", String(t.value === w.table));
    for (const v of views) v.setAttribute("aria-pressed", String(v.value === w.app));
    appBar.hidden = w.separate;
    put(controls.run, w.running ? "Pause" : w.log.length ? "Go on" : "Let them loose");
    controls.run.hidden = !!w.bill;
    controls.clash.hidden = controls.crash.hidden = w.separate;
    controls.tables.setAttribute("aria-checked", String(w.separate));
    controls.merge.hidden = !w.separate || !!w.bill;
  }

  const panel = (name, head, ...body) => el("section", { className: `t-panel t-p-${name}` }, el("header", {}, ...head), ...body);
  const stage = el("div", { className: "t-stage" },
    panel("file", [fileName, tabs, add], code),
    panel("app", [el("span", { className: "t-title", textContent: "the app" }), appBar], shop),
    panel("notes", [el("span", { className: "t-title", textContent: "who is told what" })], notes));

  w = fresh();
  root.classList.add("toy");
  root.replaceChildren(
    el("div", { className: "t-controls", role: "group", "aria-label": "Trouble" }, ...Object.values(controls)),
    people, stage, bill,
    el("p", { className: "t-fine", textContent: "One file, and whole lines only. The real agents save whole edits instead of typing letter by letter, and their notes say a little more." }),
    said);
  welcome();
  draw();

  let seen = !("IntersectionObserver" in window);
  if (!seen) new IntersectionObserver((all) => { seen = all.at(-1).isIntersecting; }).observe(root);
  setInterval(tick, TICK);
})();
