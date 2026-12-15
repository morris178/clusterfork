// The load meter. It is a washing machine, because of the load.
(function () {
  "use strict";
  const root = document.getElementById("load-meter");
  if (!root) return;

  // Load, what is in the machine, what there is to say. Only the last one is a measurement.
  const STEPS = [
    [0, 0, "Off", "One folder, no agents. Everything is clean. Nothing gets done."],
    [1, 1, "Hand wash", "One agent. It has read the whole project twice and would like to ask a question."],
    [4, 3, "Delicates", "Three agents. They have said hello, and what they are going to break."],
    [9, 4, "Mixed colours", "Four agents and a dev server. The label says not to do this."],
    [20, 6, "Heavily soiled", "Somebody has started a type check. So has everybody else."],
    [40, 8, "Boil wash", "The fan has joined the conversation. The fan has concerns."],
    [65, 10, "Crowd test", "Agents, a person and crashes, all at once."],
  ];
  const SOCKS = ["a", "b", "c", "d", "you"];
  const calm = matchMedia("(prefers-reduced-motion: reduce)");

  const sock = (i) => {
    // Golden angle, so that any number of socks looks thrown in and none lies on another.
    const turn = i * 137.5;
    const far = 20 + 46 * Math.sqrt((i + 0.4) / 10);
    const striped = i >= SOCKS.length;
    return `<g class="m-sock m-${SOCKS[i % SOCKS.length]}" transform="rotate(${turn}) translate(${far} 0) rotate(${(i * 71) % 360})">
      <path d="M-9-20H9V4C9 8 12 10 18 11C28 13 27 25 16 25H2C-6 25-9 20-9 12Z"/>
      <path class="m-cuff" d="M-9-20H9V-13H-9Z"/>${striped ? '<path class="m-cuff" d="M-9-7H9V-2H-9Z"/>' : ""}</g>`;
  };

  root.classList.add("loadmeter");
  root.innerHTML = `
    <div class="m-machine">
      <svg viewBox="0 0 320 384" role="img" aria-label="A washing machine full of socks in the colours of the agents">
        <rect class="m-body" x="4" y="4" width="312" height="362" rx="18"/>
        <path class="m-feet" d="M34 366h44v14H34zM242 366h44v14h-44z"/>
        <path class="m-rule" d="M4 80H316"/>
        <rect class="m-drawer" x="22" y="24" width="84" height="38" rx="6"/>
        <path class="m-rule" d="M46 50h36"/>
        <text class="m-read" x="212" y="54" text-anchor="end">0</text>
        <g transform="translate(266 43)">
          <circle class="m-dial" r="26"/>
          <path class="m-hand" d="M0-21V-4"/>
        </g>
        <circle class="m-rim" cx="160" cy="222" r="122"/>
        <circle class="m-glass" cx="160" cy="222" r="100"/>
        <g transform="translate(160 222)"><g class="m-drum">${Array.from({ length: STEPS.at(-1)[1] }, (_, i) => sock(i)).join("")}</g></g>
        <path class="m-shine" d="M88 190A80 80 0 0 1 128 150"/>
        <rect class="m-catch" x="270" y="204" width="18" height="36" rx="6"/>
      </svg>
    </div>
    <div class="m-side">
      <label class="m-label" for="m-load">Load average: <output class="m-now" for="m-load">0</output></label>
      <input id="m-load" type="range" min="0" max="${STEPS.length - 1}" step="1" value="0">
      <div class="m-said">
        <p class="m-cycle"></p>
        <p class="m-text"></p>
        <div class="m-end" hidden>
          <p class="m-fact"><b>330</b> runs, load average up to <b>65</b>, <b>0</b> failures.</p>
          <p class="m-punch">It does actually help with the load.</p>
        </div>
      </div>
      <button class="m-more" type="button"></button>
      <p class="m-fine">Only the crowd test was measured. The other cycles are for the socks.</p>
    </div>`;

  const $ = (q) => root.querySelector(q);
  const range = $("input");
  const socks = [...root.querySelectorAll(".m-sock")];
  let angle = 0;
  let speed = 0;
  let level = 0;
  let shown = 0;
  let frame = 0;
  let visible = false;
  let touched = false; // Until somebody does, the machine fills itself.

  function draw() {
    level = Number(range.value);
    const [load, count, cycle, text] = STEPS[level];
    const last = level === STEPS.length - 1;
    range.setAttribute("aria-valuetext", `${load}, ${cycle}`);
    $(".m-now").textContent = last ? "up to 65" : load;
    $(".m-cycle").textContent = cycle;
    $(".m-text").textContent = text;
    $(".m-end").hidden = !last;
    $(".m-more").textContent = last ? "Empty the machine" : level ? "Put in more" : "Put in an agent";
    $(".m-hand").setAttribute("transform", `rotate(${(level / (STEPS.length - 1)) * 300})`);
    socks.forEach((s, i) => s.classList.toggle("m-in", i < count));
    root.classList.toggle("m-full", last);
    if (calm.matches) {
      shown = load;
      $(".m-read").textContent = load;
    }
    wake();
  }

  function turn() {
    frame = 0;
    const load = STEPS[level][0];
    const aim = level ? 0.5 + level * 1.15 : 0;
    speed += (aim - speed) * 0.04;
    shown += (load - shown) * 0.08;
    angle = (angle + speed) % 360;
    $(".m-read").textContent = Math.round(shown);
    $(".m-drum").setAttribute("transform", `rotate(${angle.toFixed(1)})`);
    const shake = level > 3 ? (level - 3) * 0.9 : 0;
    const x = Math.sin(angle * 0.35) * shake;
    $(".m-machine").style.transform = shake ? `translateX(${x.toFixed(2)}px) rotate(${(x * 0.16).toFixed(3)}deg)` : "";
    if (level || speed > 0.02 || shown > 0.4) wake();
  }
  function wake() {
    if (!frame && visible && !calm.matches) frame = requestAnimationFrame(turn);
  }

  function fill() {
    if (touched || level === STEPS.length - 1) return;
    if (visible && !document.hidden) {
      range.value = level + 1;
      draw();
    }
    setTimeout(fill, 1900);
  }
  function touch() {
    touched = true;
    $(".m-said").setAttribute("aria-live", "polite");
  }

  range.addEventListener("input", () => { touch(); draw(); });
  range.addEventListener("focus", touch);
  $(".m-more").addEventListener("click", () => {
    touch();
    range.value = level === STEPS.length - 1 ? 0 : level + 1;
    draw();
  });
  if ("IntersectionObserver" in window) {
    new IntersectionObserver((all) => {
      visible = all.at(-1).isIntersecting;
      wake();
    }).observe(root);
  } else visible = true;
  if (calm.matches) range.value = STEPS.length - 1;
  else setTimeout(fill, 1900);
  draw();
})();
