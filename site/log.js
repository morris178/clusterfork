// The picture behind "the trick is a log": a haiku by three agents, and every view of it worked
// out from the same seven edits. Drag the log back and the folder and the branches go along.
(function () {
  "use strict";
  const root = document.getElementById("log-picture");
  if (!root) return;

  const WHO = { ann: "a", bob: "b", cid: "c" };
  // An edit puts `text` on a line; `on` is the edit it builds on.
  const LOG = [
    { by: "ann", line: 1, text: "Three agents, one file." },
    { by: "bob", line: 2, text: "Everyone is very calm." },
    { by: "cid", line: 3, text: "Who renamed my soup?" },
    { by: "bob", line: 2, text: "Everyone is fairly calm.", on: 2 },
    { by: "cid", line: 3, text: "Who broke the build? Ann.", on: 3 },
    { by: "ann", line: 3, text: "Who broke the build? Cid.", on: 5 },
    { by: "ann", line: 0, text: "# haiku.md" },
  ];
  const LINES = [0, 1, 2, 3];

  function el(tag, className, text) {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text != null) node.textContent = text;
    return node;
  }

  const hidden = new Set();
  let at = LOG.length;
  let timer = null;

  // The edits in a view, with everything that stands on something missing left out.
  function view(wanted) {
    const rows = new Map(); // line -> the edit that shows there
    const inside = new Set();
    LOG.slice(0, at).forEach((e, i) => {
      if (!wanted(e, i + 1) || (e.on && !inside.has(e.on))) return;
      inside.add(i + 1);
      rows.set(e.line, { ...e, n: i + 1 });
    });
    rows.along = [...inside];
    return rows;
  }

  function branch(name) {
    const want = new Set();
    for (let n = at; n > 0; n--) {
      const e = LOG[n - 1];
      if (e.by === name || want.has(n)) want.add(n).add(e.on);
    }
    return view((e, n) => want.has(n));
  }

  function page(title, rows, own) {
    const box = el("div", "l-page");
    const head = el("p", "l-head", title);
    if (own) head.classList.add(`l-${WHO[own]}`);
    const list = el("ol");
    for (const line of LINES) {
      const e = rows.get(line);
      const li = el("li", e ? `l-${WHO[e.by]}` : "l-empty");
      if (e) {
        li.append(el("span", "l-n", `e${e.n}`), el("span", "", e.text));
      } else li.append(" ");
      list.append(li);
    }
    box.append(head, list);
    const along = own ? rows.along.filter((n) => LOG[n - 1].by !== own) : [];
    if (along.length) {
      const whose = [...new Set(along.map((n) => LOG[n - 1].by))].join(" and ");
      box.append(el("p", "l-along", `takes ${along.map((n) => `e${n}`).join(" and ")} by ${whose} along`));
    }
    return box;
  }

  const log = el("ol", "l-log");
  const entries = LOG.map((e, i) => {
    const li = el("li", `l-${WHO[e.by]}`);
    const b = el("button");
    b.type = "button";
    b.append(el("span", "l-n", `e${i + 1}`), el("b", "", e.by), el("span", "l-does", e.on ? `changes e${e.on}` : "adds a line"));
    b.setAttribute("aria-label", `Go to edit ${i + 1}: ${e.by} writes "${e.text}"`);
    b.addEventListener("click", () => { stop(); at = i + 1; draw(); });
    li.append(b);
    log.append(li);
    return li;
  });

  const range = el("input", "l-range");
  Object.assign(range, { type: "range", min: 0, max: LOG.length, step: 1 });
  range.setAttribute("aria-label", "How much of the log to replay");
  range.addEventListener("input", () => { stop(); at = Number(range.value); draw(); });
  const play = el("button", "l-play");
  play.type = "button";
  play.addEventListener("click", () => {
    if (timer) return stop(), draw();
    at = 0;
    timer = setInterval(() => {
      at++;
      if (at >= LOG.length) stop();
      draw();
    }, 1100);
    draw();
  });
  function stop() {
    clearInterval(timer);
    timer = null;
  }

  const toggles = el("div", "l-toggles");
  for (const name of Object.keys(WHO)) {
    const label = el("label", `l-${WHO[name]}`);
    const box = el("input");
    box.type = "checkbox";
    box.checked = true;
    box.addEventListener("change", () => {
      if (box.checked) hidden.delete(name);
      else hidden.add(name);
      draw();
    });
    label.append(box, name);
    toggles.append(label);
  }

  const column = (n, title, text, ...body) => {
    const box = el("div", `l-col l-col${n}`);
    box.append(el("h3", "", title), el("p", "l-text", text), ...body);
    return box;
  };
  const folder = el("div");
  const branches = el("div", "l-branches");
  const bar = el("div", "l-bar");
  bar.append(play, range);
  root.classList.add("logpic");
  root.replaceChildren(
    column(1, "The log", "Every edit, in the order it came, with who made it and what it builds on.", bar, log),
    column(2, "The folder", "Everybody's edits, replayed. Untick somebody and their work is gone, with what stands on it.", folder, toggles),
    column(3, "The branches", "One agent's edits, and the lines they stand on. This is what gets committed.", branches));

  function draw() {
    entries.forEach((li, i) => {
      li.classList.toggle("l-later", i >= at);
      li.classList.toggle("l-now", i === at - 1);
      li.classList.toggle("l-out", i < at && hidden.has(LOG[i].by));
    });
    range.value = at;
    range.setAttribute("aria-valuetext", at ? `up to edit ${at}` : "nothing yet");
    play.textContent = timer ? "Stop" : "Replay";
    folder.replaceChildren(page("merged", view((e) => !hidden.has(e.by))));
    branches.replaceChildren(...Object.keys(WHO).map((name) => page(name, branch(name), name)));
  }
  draw();
})();
