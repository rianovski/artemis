import { ERRORS, RELEASE, clock, verdictAt } from "./incident.js";

const $ = (id) => document.getElementById(id);
const still = matchMedia("(prefers-reduced-motion: reduce)");
const clamp = (x) => Math.min(1, Math.max(0, x));

// ---- the incident: scrolling is the clock ----

const FIRST = 14, LAST = 59;
/** Parts of the scroll: the opening gives way, the minutes run, then the camera flies into the app. */
const LEAVE = 0.09, RUN = 0.78, DIVE = 0.82;
const story = $("story");
const incident = { minute: FIRST, opening: 1, dive: 0 };
const totals = ERRORS[0].map((_, i) => ERRORS.reduce((sum, row) => sum + row[i], 0));
const most = Math.max(...totals);
$("bars").innerHTML = totals.slice(FIRST).map((n) => `<i class="${n ? "hot" : ""}" style="--h:${(6 + (n / most) * 94).toFixed(1)}"></i>`).join("");
const bars = [...$("bars").children];
const along = (m) => `${((m - FIRST + 0.5) / (LAST - FIRST + 1)) * 100}%`;
$("release").style.left = along(RELEASE);

let shown = "", shownMinute = -1;
function showMinute(m) {
  if (m === shownMinute) return;
  shownMinute = m;
  const v = verdictAt(m);
  $("minute").value = String(m);
  $("minute").setAttribute("aria-valuetext", `${clock(m)}. ${v.title}`);
  $("hud").style.setProperty("--at", along(m));
  $("clock").textContent = clock(m);
  $("release").classList.toggle("later", m < RELEASE);
  bars.forEach((bar, i) => bar.classList.toggle("later", i + FIRST > m));
  const html = `<h2>${v.title}</h2><p>${v.text}</p>`;
  if (html !== shown) { $("verdict").innerHTML = `${html}<dl></dl>`; shown = html; }
  $("verdict").dataset.state = v.state;
  $("verdict").lastElementChild.innerHTML = v.facts.map(([k, x]) => `<div><dt>${k}</dt><dd>${x}</dd></div>`).join("");
}

const stages = [];
function onScroll() {
  const progress = clamp(-story.getBoundingClientRect().top / (story.offsetHeight - innerHeight));
  incident.opening = 1 - clamp((progress - 0.015) / (LEAVE - 0.015));
  incident.minute = FIRST + clamp((progress - LEAVE) / (RUN - LEAVE)) * (LAST - FIRST);
  incident.dive = clamp((progress - DIVE) / (0.97 - DIVE));
  showMinute(Math.round(incident.minute));
  $("opening").style.opacity = clamp(incident.opening * 1.6 - 0.6);
  $("opening").style.transform = `translateY(${(incident.opening - 1) * 60}px)`;
  $("opening").inert = incident.opening < 0.4;
  $("hud").style.opacity = clamp(1 - incident.opening * 2) * clamp(1 - incident.dive * 6);
  $("hud").inert = incident.opening > 0.5 || incident.dive > 0.1;
  $("nav").classList.toggle("solid", incident.dive > 0.62 || story.getBoundingClientRect().bottom < 60);
  for (const stage of stages) stage.wake();
}
addEventListener("scroll", onScroll, { passive: true });
addEventListener("resize", onScroll);
onScroll();
$("minute").addEventListener("input", (e) => {
  const part = LEAVE + ((Number(e.target.value) - FIRST) / (LAST - FIRST)) * (RUN - LEAVE);
  scrollTo({ top: story.offsetTop + part * (story.offsetHeight - innerHeight), behavior: "instant" });
});

// ---- 3D: loaded after the page can be read; without WebGL the pictures stay ----

async function show(canvas, create) {
  try {
    stages.push(await create());
    canvas.classList.add("ready");
    onScroll();
  } catch (error) {
    console.warn("3D scene not shown:", error);
    canvas.parentElement.classList.add("flat");
  }
}
const near = (element, run) => new IntersectionObserver(([entry], watcher) => {
  if (entry.isIntersecting) { watcher.disconnect(); run(); }
}, { rootMargin: "600px" }).observe(element);

near($("city"), () => show($("city"), async () => (await import("./city.js")).createCity($("city"), $("city-labels"), () => incident)));
near($("estate"), () => show($("estate"), async () => (await import("./estate.js")).createEstate($("estate"), $("estate-labels"), () => {
  const box = $("estate").getBoundingClientRect();
  return clamp((innerHeight - box.top - box.height * 0.45) / (innerHeight * 0.55));
})));

/** 0 when the element comes in from below, 1 when its middle reaches `end` of the window's height. */
const entered = (element, end) => { const box = element.getBoundingClientRect(); return clamp((innerHeight - box.top) / (box.height / 2 + innerHeight * (1 - end))); };
/** Memory in MiB while writing: the other tool, then Artemis. The table under the picture has the same numbers. */
const MEMORY = [["Loki", 146.8, 18.4], ["Tempo", 214.8, 41.3], ["Pyroscope", 105.6, 9], ["Alloy", 211.2, 28.8], ["VictoriaMetrics", 49.7, 57.7]];
near($("weight"), () => show($("weight"), async () => (await import("./weight.js")).createWeight($("weight"), $("weight-labels"), MEMORY, () => {
  const box = $("weight").getBoundingClientRect();
  return clamp((innerHeight * 0.95 - box.top) / (innerHeight * 0.95 - innerHeight * 0.28));
})));
near($("cable"), () => show($("cable"), async () => (await import("./cable.js")).createCable($("cable"), $("cable-labels"), () => entered($("cable"), 0.45))));
near($("archer"), () => show($("archer"), async () => (await import("./archer.js")).createArcher($("archer"), () => entered($("archer"), 0.6))));

// ---- the example break-in: scrolling walks through the steps ----

const trail = $("trail"), steps = [...$("steps").children];
const pinned = matchMedia("(min-height: 600px)");
/** 0 at the first step, and the number of steps at the end. Without the pinned stage the whole path is shown. */
const walked = () => (pinned.matches ? clamp(-trail.getBoundingClientRect().top / (trail.offsetHeight - innerHeight)) * steps.length : steps.length);
function showStep() {
  const now = Math.min(steps.length - 1, Math.floor(walked() + 0.06));
  steps.forEach((step, i) => step.classList.toggle("now", i === now));
}
addEventListener("scroll", showStep, { passive: true });
showStep();
near($("trail-view"), () => show($("trail-view"), async () => (await import("./trail.js")).createTrail($("trail-view"), $("trail-labels"), walked)));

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
  ["signals", "Triage attack signals", "Each signal names the rule, the workload or host, and what to check. Assign it, add notes and close it with a reason.", "Signals page listing detections from a web app, a Linux host and a database"],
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
// The section holds still while scrolling turns the screens. On very low windows
// the tabs change one picture instead.
const roomy = matchMedia("(min-height: 600px)");
const product = $("product");
const turning = () => roomy.matches;
const place = () => clamp(-product.getBoundingClientRect().top / (product.offsetHeight - innerHeight)) * SCREENS.length;
function goTo(i, focus) {
  if (!turning()) return openScreen(i, focus);
  if (focus) tabs[i].focus({ preventScroll: true });
  scrollTo({ top: product.offsetTop + ((i + 0.12) / SCREENS.length) * (product.offsetHeight - innerHeight), behavior: still.matches ? "instant" : "smooth" });
}
tabs.forEach((tab, i) => {
  tab.addEventListener("click", () => goTo(i, false));
  tab.addEventListener("keydown", (e) => {
    const step = { ArrowDown: 1, ArrowRight: 1, ArrowUp: -1, ArrowLeft: -1 }[e.key];
    if (!step) return;
    e.preventDefault();
    goTo((i + step + tabs.length) % tabs.length, true);
  });
});
let open = 0;
addEventListener("scroll", () => {
  if (!turning()) return;
  const now = Math.min(SCREENS.length - 1, Math.floor(place() + 0.47));
  if (now !== open) { open = now; openScreen(now, tabs.includes(document.activeElement)); }
}, { passive: true });
near(product, () => {
  let made = false;
  const make = () => {
    if (made || !roomy.matches) return;
    made = true;
    show($("gallery"), async () => (await import("./gallery.js")).createGallery($("gallery"), SCREENS.map(([id]) => id), () => Math.min(place(), SCREENS.length - 1 + 0.2), innerWidth <= 720));
  };
  roomy.addEventListener("change", make);
  make();
});
