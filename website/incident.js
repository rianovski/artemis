/** The sample incident: an hour in minutes. All of it is made up. */
export const RELEASE = 27;
/** The minute all three are failing and the arrow lands. */
export const FOUND = 43;
export const LANES = [
  { name: "card-api", from: 32, rate: 34 },
  { name: "payments", from: 34, rate: 29 },
  { name: "checkout", from: 37, rate: 14 },
];

/** Repeatable wobble, so the picture is the same on every visit. */
const wobble = (i, k) => Math.sin(i * 1.7 + k * 2.3) * 0.6 + Math.sin(i * 0.61 + k) * 0.4;
/** Errors in each minute, one row for each lane. */
export const ERRORS = LANES.map((lane, k) => Array.from({ length: 60 }, (_, i) => {
  const climb = Math.min(1, Math.max(0, (i - lane.from + 1) / 4));
  return Math.round(climb * lane.rate * (0.9 + wobble(i, k) * 0.1));
}));

export const clock = (m) => `09:${String(m).padStart(2, "0")}`;

/** What Artemis can say at minute `m`. */
export function verdictAt(m) {
  const failing = LANES.filter((lane) => m >= lane.from);
  const errors = ERRORS.reduce((sum, row) => sum + row.slice(0, m + 1).reduce((a, b) => a + b, 0), 0);
  const facts = (last) => [["Errors", errors.toLocaleString("en")], ["Failing", String(failing.length)], last];
  if (m < RELEASE) return { state: "ok", title: "Every service is healthy", text: "Requests move through the shop as they usually do. Artemis watches each call between services.", facts: facts(["Release", "none"]) };
  if (!failing.length) return { state: "ok", title: "payments 2.14.0 goes out", text: "No errors so far. Artemis keeps the release on the same clock, in case trouble follows.", facts: facts(["Release", m === RELEASE ? "now" : `${m - RELEASE} min ago`]) };
  if (m >= FOUND) return { state: "found", title: "Most likely starts at card-api", text: `card-api is failing and calls nothing else that fails. payments and checkout are most likely only reacting. Trouble began ${LANES[0].from - RELEASE} minutes after payments 2.14.0.`, facts: facts(["Started", clock(LANES[0].from)]) };
  if (failing.length === 3) return { state: "bad", title: "Three services are failing", text: "Three alerts, and each one looks like the cause. Artemis compares when errors climbed and who calls whom.", facts: facts(["Started", clock(LANES[0].from)]) };
  return { state: "bad", title: failing.length === 1 ? "card-api starts to fail" : "payments fails next", text: failing.length === 1 ? "This one is outside your walls: a card network that payments depends on." : "Every payment needs card-api, so errors climb one step up the chain.", facts: facts(["Started", clock(LANES[0].from)]) };
}
