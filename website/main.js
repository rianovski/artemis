const $ = (id) => document.getElementById(id);
const still = matchMedia("(prefers-reduced-motion: reduce)");

// ---- hero: the archer finds the failing node ----

/** Two drawings of one scene: beside each other on wide screens, stacked on phones. */
const WIDE = {
  view: [1240, 440], archer: [-20, 30, 430], panel: [400, 20, 840, 400], say: [428, 66], note: [428, 396], down: false,
  nodes: {
    "api-gateway": [428, 250, 150], checkout: [632, 250, 150], payments: [836, 250, 150], "card-api": [1060, 250, 156],
    catalog: [632, 338, 150], "orders-api": [836, 164, 150], postgres: [1060, 338, 156],
  },
  flight: "M379,170 C679,122 1138,30 1138,246", ring: 6,
};
const NARROW = {
  view: [360, 650], archer: [6, -14, 300], panel: [0, 246, 360, 404], say: [20, 286], note: [20, 632], down: true,
  nodes: {
    "api-gateway": [20, 308, 146], checkout: [20, 388, 146], payments: [20, 468, 146], "card-api": [20, 548, 176],
    catalog: [198, 308, 118], "orders-api": [198, 388, 118], postgres: [198, 468, 118],
  },
  flight: "M284,84 C360,72 346,260 341,400 C337,520 300,575 202,575", ring: 6,
};
const EDGES = [["api-gateway", "checkout"], ["checkout", "payments"], ["payments", "card-api"], ["api-gateway", "catalog"], ["checkout", "orders-api"], ["payments", "postgres"]];
const HEALTHY = { "api-gateway": "1.1% errors", checkout: "0.2% errors", payments: "0.3% errors", "card-api": "external API", catalog: "0.1% errors", "orders-api": "0.9% errors", postgres: "0.2% errors" };
const NODE_H = 54;
const ARROW = '<path d="M-74,0H-10" stroke-width="4" stroke-linecap="round"/><path d="M0,0L-19,-8L-14,0L-19,8Z" stroke-width="1"/><path d="M-74,0l-9,-7M-66,0l-9,-7M-74,0l-9,7M-66,0l-9,7" stroke-width="2.5" stroke-linecap="round"/>';

function edgePath(layout, from, to) {
  const [ax, ay, aw] = layout.nodes[from];
  const [bx, by, bw] = layout.nodes[to];
  if (layout.down && ax === bx) return `M${ax + 73},${ay + NODE_H}V${by}`;
  const x1 = ax + aw, y1 = ay + NODE_H / 2, x2 = bx, y2 = by + NODE_H / 2, mid = (x1 + x2) / 2;
  return `M${x1},${y1}C${mid},${y1} ${mid},${y2} ${x2},${y2}`;
}

let sceneRun = 0;
function drawScene(layout) {
  const run = ++sceneRun;
  const [w, h] = layout.view;
  const [ax, ay, aw] = layout.archer;
  const [px, py, pw, ph] = layout.panel;
  const [rx, ry, rw] = layout.nodes["card-api"];
  $("scene").innerHTML = `<svg viewBox="0 0 ${w} ${h}" aria-hidden="true">
    <defs><clipPath id="in-panel"><rect x="${px}" y="${py}" width="${pw}" height="${ph}" rx="24"/></clipPath></defs>
    <image href="/assets/archer.svg" x="${ax}" y="${ay}" width="${aw}" height="${(aw * 1560) / 1760}"/>
    <path class="trail" stroke="#fff" d="${layout.flight}"/><g class="arrow" fill="#fff" stroke="#fff">${ARROW}</g>
    <rect class="panel" x="${px}" y="${py}" width="${pw}" height="${ph}" rx="24"/>
    <text class="say" x="${layout.say[0]}" y="${layout.say[1]}"></text>
    <text class="note" x="${layout.note[0]}" y="${layout.note[1]}">Sample data</text>
    ${EDGES.map(([a, b]) => `<path class="edge" data-to="${b}" d="${edgePath(layout, a, b)}"/>`).join("")}
    <rect class="pulse" x="${rx}" y="${ry}" width="${rw}" height="${NODE_H}" rx="13"/>
    ${Object.entries(layout.nodes).map(([name, [x, y, nw]]) => `<g class="node" data-name="${name}"><rect x="${x}" y="${y}" width="${nw}" height="${NODE_H}" rx="13"/><circle cx="${x + 17}" cy="${y + 20}" r="4.5"/><text class="name" x="${x + 29}" y="${y + 25}">${name}</text><text class="sub" x="${x + 13}" y="${y + 43}">${HEALTHY[name]}</text></g>`).join("")}
    <g clip-path="url(#in-panel)"><path class="trail" stroke="#1f4fd8" d="${layout.flight}"/><g class="arrow" fill="#1f4fd8" stroke="#1f4fd8">${ARROW}</g></g>
  </svg>`;

  const svg = $("scene").firstElementChild;
  const all = (s) => [...svg.querySelectorAll(s)];
  const say = (text) => { svg.querySelector(".say").textContent = text; };
  const mark = (name, state, sub) => {
    const node = svg.querySelector(`[data-name="${name}"]`);
    node.setAttribute("class", `node ${state}`);
    node.querySelector(".sub").textContent = sub;
    const edge = svg.querySelector(`.edge[data-to="${name}"]`);
    if (edge && name !== "checkout") edge.classList.add("bad");
  };
  const path = svg.querySelector(".trail");
  const length = path.getTotalLength();
  const fly = (p) => {
    const at = path.getPointAtLength(length * p);
    const behind = path.getPointAtLength(Math.max(0, length * p - 6));
    const ahead = p === 0 ? path.getPointAtLength(6) : at;
    const from = p === 0 ? at : behind;
    const angle = (Math.atan2(ahead.y - from.y, ahead.x - from.x) * 180) / Math.PI;
    for (const g of all(".arrow")) { g.setAttribute("transform", `translate(${at.x} ${at.y}) rotate(${angle})`); g.style.opacity = p > 0.02 ? 1 : 0; }
    for (const t of all(".trail")) { t.style.strokeDasharray = `${Math.max(0, length * p - 80)} ${length}`; t.style.opacity = p > 0.1 ? 0.45 : 0; }
  };
  const failing = () => { mark("card-api", "bad", "4.1% errors"); mark("payments", "bad", "6.8% errors"); mark("checkout", "bad", "2.4% errors"); };
  const found = () => {
    mark("card-api", "start", "Starts here"); mark("payments", "react", "Reacting"); mark("checkout", "react", "Reacting");
    say("Most likely starts at card-api"); svg.classList.add("hit");
  };

  if (still.matches) { failing(); fly(1); found(); return; }
  fly(0);
  say("All services healthy");
  const steps = [
    [700, () => { mark("card-api", "bad", "4.1% errors"); say("Something is failing"); }],
    [1100, () => mark("payments", "bad", "6.8% errors")],
    [1500, () => { mark("checkout", "bad", "2.4% errors"); say("Three things are failing"); }],
  ];
  const release = 2300, flight = 1000;
  const start = performance.now();
  const frame = (now) => {
    if (run !== sceneRun) return;
    const t = now - start;
    while (steps.length && t >= steps[0][0]) steps.shift()[1]();
    if (t >= release) { const p = Math.min(1, (t - release) / flight); fly(1 - (1 - p) ** 1.6); if (p === 1) { found(); return; } }
    requestAnimationFrame(frame);
  };
  requestAnimationFrame(frame);
}
const narrow = matchMedia("(max-width: 900px)");
const pick = () => drawScene(narrow.matches ? NARROW : WIDE);
narrow.addEventListener("change", pick);
pick();

// ---- incident replay ----

const RELEASE = 27;
const LANES = [
  { name: "card-api", from: 32, peak: 88, rate: 34 },
  { name: "payments", from: 34, peak: 78, rate: 29 },
  { name: "checkout", from: 37, peak: 52, rate: 14 },
  { name: "catalog", from: Infinity, peak: 0, rate: 0 },
];
/** Repeatable wobble, so the picture is the same on every visit. */
const wobble = (i, k) => Math.sin(i * 1.7 + k * 2.3) * 0.6 + Math.sin(i * 0.61 + k) * 0.4;
for (const [k, lane] of LANES.entries()) {
  lane.minutes = Array.from({ length: 60 }, (_, i) => {
    const climb = Math.min(1, Math.max(0, (i - lane.from + 1) / 4));
    return { hot: i >= lane.from, height: 6 + wobble(i, k) * 2 + climb * lane.peak * (0.9 + wobble(i, k) * 0.1), errors: Math.round(climb * lane.rate * (0.9 + wobble(i, k) * 0.1)) };
  });
}
$("lane-rows").innerHTML = LANES.map((lane, k) => `<div class="lane${k === 0 ? " first" : ""}"><b>${lane.name}</b><div class="bars">${lane.minutes.map((m) => `<i class="${m.hot ? "hot" : ""}" style="--h:${m.height.toFixed(1)}"></i>`).join("")}</div></div>`).join("")
  + '<div class="lane"><b>Releases</b><div class="releases"><span id="release">payments 2.14.0</span></div></div>';
const bars = [...document.querySelectorAll(".bars")].map((b) => [...b.children]);
const clock = (m) => `09:${String(m).padStart(2, "0")}`;

function verdictAt(m) {
  const failing = LANES.filter((l) => m >= l.from);
  const errors = LANES.reduce((sum, l) => sum + l.minutes.slice(0, m + 1).reduce((s, x) => s + x.errors, 0), 0);
  if (!failing.length) {
    return m < RELEASE
      ? { state: "ok", label: "All clear", title: "Nothing needs attention", text: "Every service answers as it usually does.", facts: [["Errors", "0"], ["Failing", "0"], ["Release", "none"]] }
      : { state: "ok", label: "Release seen", title: "payments 2.14.0 went out", text: "No change in errors so far. Artemis keeps the release on the same clock, in case trouble follows.", facts: [["Errors", "0"], ["Failing", "0"], ["Release", `${m - RELEASE} min ago`]] };
  }
  const others = failing.length - 1;
  const upstream = others === 0 ? "No other service has reacted yet." : others === 1 ? "payments, which calls it, is most likely only reacting." : "payments and checkout, further up, are most likely only reacting.";
  return { state: "bad", label: "Where it starts", title: "Most likely starts at card-api", text: `card-api is failing and calls nothing else that is failing. ${upstream} It began ${LANES[0].from - RELEASE} minutes after release payments 2.14.0.`, facts: [["Errors", errors.toLocaleString("en")], ["Failing", String(failing.length)], ["Started", clock(LANES[0].from)]] };
}

let shown = "";
function showMinute(m) {
  const input = $("minute");
  input.value = String(m);
  $("lanes").style.setProperty("--at", m);
  $("clock").textContent = clock(m);
  $("release").classList.toggle("later", m < RELEASE);
  for (const lane of bars) lane.forEach((bar, i) => bar.classList.toggle("later", i > m));
  const v = verdictAt(m);
  input.setAttribute("aria-valuetext", `${clock(m)}. ${v.title}`);
  const html = `<span>${v.label}</span><h3>${v.title}</h3><p>${v.text}</p><dl>${v.facts.map(([k, x]) => `<div><dt>${k}</dt><dd>${x}</dd></div>`).join("")}</dl>`;
  if (html !== shown) { $("verdict").innerHTML = shown = html; $("verdict").dataset.state = v.state; }
}
showMinute(52);

let playing = 0;
const stop = () => { cancelAnimationFrame(playing); playing = 0; };
$("minute").addEventListener("input", (e) => { stop(); showMinute(Number(e.target.value)); });
$("minute").addEventListener("pointerdown", stop);
if (!still.matches) {
  new IntersectionObserver(([entry], watcher) => {
    if (!entry.isIntersecting) return;
    watcher.disconnect();
    const start = performance.now(), first = 18, last = 52, span = 6500;
    const tick = (now) => {
      const p = Math.min(1, (now - start) / span);
      showMinute(Math.round(first + (last - first) * p));
      if (p < 1) playing = requestAnimationFrame(tick);
    };
    playing = requestAnimationFrame(tick);
  }, { threshold: 0.6 }).observe($("lanes"));
}

// ---- product tour ----

const SCREENS = [
  ["home", "Find where it starts", "Home names the most likely start, how far the trouble has spread, when it began and whether a release came just before.", "Home page naming card-api as the most likely start of an incident"],
  ["map", "See how it spreads", "A live map of every service, database, cache and external API, with failing calls in red.", "Service map with a failing path from checkout to payments"],
  ["incidents", "Own the incident", "Open it from the problem itself, assign an owner, and track time to acknowledge and time to resolve.", "Incidents page with one critical incident open"],
  ["errors", "Fix errors, not noise", "Repeated errors become one issue, with how often it happens and which service raised it.", "Error inbox grouping errors into five issues"],
  ["logs", "Search every log", "Filter by service, level and namespace, spot patterns, and jump from a log line to its trace.", "Log explorer with a volume chart and filters"],
  ["slos", "Keep your promises", "SLOs show how much error budget is left and which service is burning it.", "SLO page listing error budgets for nine services"],
  ["databases", "Know your databases", "Connections, latency and slow queries, with findings that say what to do next.", "Database page with a deadlock finding and suggested steps"],
  ["mobile", "Watch your mobile apps", "Crashes, ANRs, slow starts, failed calls and session replay for Android, iOS and React Native.", "Mobile apps page with crash-free sessions and failed calls"],
  ["security", "Put risk in order", "Vulnerabilities, misconfigurations and threats, ranked by what to do first.", "Security page ranking findings by priority"],
];
$("tabs").innerHTML = SCREENS.map(([id, name], i) => `<button type="button" role="tab" id="tab-${id}" aria-controls="shot" aria-selected="${i === 0}" tabindex="${i === 0 ? 0 : -1}">${name}</button>`).join("");
$("shot-text").textContent = SCREENS[0][2];
const tabs = [...$("tabs").children];
async function openScreen(i, focus) {
  const [id, , text, alt] = SCREENS[i];
  tabs.forEach((tab, k) => { tab.setAttribute("aria-selected", String(k === i)); tab.tabIndex = k === i ? 0 : -1; });
  const row = $("tabs");
  row.scrollTo({ left: tabs[i].offsetLeft - row.offsetLeft - 20, behavior: still.matches ? "auto" : "smooth" });
  if (focus) tabs[i].focus({ preventScroll: true });
  const next = new Image();
  next.src = `/assets/screens/${id}.webp`;
  await next.decode().catch(() => {});
  if (tabs[i].getAttribute("aria-selected") !== "true") return;
  const shot = $("shot");
  Object.assign($("shot-img"), { src: next.src, alt });
  $("shot-text").textContent = text;
  shot.setAttribute("aria-labelledby", `tab-${id}`);
  shot.classList.remove("swap");
  void shot.offsetWidth;
  shot.classList.add("swap");
}
tabs.forEach((tab, i) => {
  tab.addEventListener("click", () => openScreen(i, false));
  tab.addEventListener("keydown", (e) => {
    const step = { ArrowDown: 1, ArrowRight: 1, ArrowUp: -1, ArrowLeft: -1 }[e.key];
    if (!step) return;
    e.preventDefault();
    openScreen((i + step + tabs.length) % tabs.length, true);
  });
});
