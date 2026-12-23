import {
  AmbientLight, BoxGeometry, CatmullRomCurve3, Color, ConeGeometry, CylinderGeometry, DirectionalLight, Fog, Group,
  InstancedMesh, Mesh, MeshBasicMaterial, MeshPhysicalMaterial, MeshStandardMaterial, Object3D, PCFShadowMap, PlaneGeometry,
  QuadraticBezierCurve3, RingGeometry, ShadowMaterial, SRGBColorSpace, TextureLoader, TubeGeometry, Vector3,
} from "three";
import { RoundedBoxGeometry } from "three/examples/jsm/geometries/RoundedBoxGeometry.js";
import { sheet } from "./gallery.js";
import { archerRelief, studio, windows } from "./look.js";
import { clamp, createStage, lerp, pinLabel, ramp, still } from "./stage.js";
import { FOUND, LANES, RELEASE } from "./incident.js";

const BLUE = "#1f4fd8";
const WHITE = new Color("#ffffff"), RED = new Color("#e5322d"), AMBER = new Color("#f2a33a"), LINE = new Color("#a9c0fa"), PALE = new Color("#5c98ff"), GLASS = new Color("#2d62ea");

/** What stands in the city: place, shape and height. */
const SERVICES = {
  "api-gateway": { at: [-12, 0], shape: "gate", height: 4.2 },
  checkout: { at: [-4, 0], shape: "tower", floors: 5 },
  payments: { at: [4, 0], shape: "tower", floors: 6 },
  "card-api": { at: [15, 0], shape: "tower", floors: 4 },
  catalog: { at: [-4, 8], shape: "tower", floors: 3 },
  "orders-api": { at: [4, -8], shape: "tower", floors: 4 },
  postgres: { at: [4, 8], shape: "disks", floors: 4 },
  kafka: { at: [-4, -8], shape: "queue" },
};
const CALLS = [["api-gateway", "checkout"], ["checkout", "payments"], ["payments", "card-api"], ["api-gateway", "catalog"], ["checkout", "kafka"], ["kafka", "orders-api"], ["payments", "postgres"], ["catalog", "postgres"]];
const FLOOR = 0.92;

/** Shots of the camera: where it stands, what it looks at, and the minute it is there. */
const SHOTS = [
  { minute: 14, from: [-15, 17, 45], to: [1, 1.5, -1] },
  { minute: 19, from: [-22, 19, 34], to: [-1, 0, 0] },
  { minute: RELEASE - 1, from: [15, 14, 29], to: [3, 3, 0] },
  { minute: RELEASE + 3, from: [17, 14, 29], to: [4, 2.5, 0] },
  { minute: 36, from: [18, 15, 31], to: [8, 1, 0] },
  { minute: 41, from: [-2, 24, 36], to: [5, 0, 0] },
  { minute: FOUND + 2, from: [27, 13, 29], to: [12.5, 3, 0] },
  { minute: 59, from: [31, 17, 30], to: [9.5, 2, 0] },
];

const seeded = (seed) => () => { seed = (seed * 16807) % 2147483647; return seed / 2147483647; };

function road([ax, az], [bx, bz]) {
  const y = 0.1, mid = (ax + bx) / 2, points = [];
  const turn = Math.min(1.4, Math.abs(bz - az) / 2) * Math.sign(bz - az);
  const v = (x, z) => new Vector3(x, y, z);
  if (az === bz) return new CatmullRomCurve3([v(ax, az), v(mid, az), v(bx, bz)]);
  const side = Math.abs(turn);
  points.push(v(ax, az), v(lerp(ax, mid - side, 0.5), az));
  points.push(...new QuadraticBezierCurve3(v(mid - side, az), v(mid, az), v(mid, az + turn)).getPoints(8));
  points.push(v(mid, (az + bz) / 2));
  points.push(...new QuadraticBezierCurve3(v(mid, bz - turn), v(mid, bz), v(mid + side, bz)).getPoints(8));
  points.push(v(lerp(mid + side, bx, 0.5), bz), v(bx, bz));
  if (ax === bx) return new CatmullRomCurve3([v(ax, az), v(ax, (az + bz) / 2), v(bx, bz)]);
  return new CatmullRomCurve3(points);
}

function buildService(name, { at, shape, floors, height }) {
  const group = new Group();
  group.position.set(at[0], 0, at[1]);
  const material = new MeshPhysicalMaterial({ color: WHITE, roughness: 0.34, clearcoat: 0.6, clearcoatRoughness: 0.25 });
  const glass = windows(new MeshPhysicalMaterial({ color: GLASS, roughness: 0.16, metalness: 0.1, clearcoat: 1 }), { width: 0.4, height: 20, base: -10, lit: "#cfe0ff", share: 0.34, frame: 0.07 });
  const plinth = new Mesh(new RoundedBoxGeometry(4.4, 0.3, 4.4, 3, 0.14), new MeshStandardMaterial({ color: "#dbe5ff", roughness: 0.7 }));
  plinth.position.y = 0.15;
  group.add(plinth);
  const add = (geometry, x, y, z) => { const mesh = new Mesh(geometry, material); mesh.position.set(x, y, z); group.add(mesh); return mesh; };
  let top = height ?? 0, dropped = null;
  if (shape === "gate") {
    const pillar = new RoundedBoxGeometry(0.95, height, 3, 3, 0.2);
    add(pillar, -1.2, height / 2 + 0.3, 0);
    add(pillar, 1.2, height / 2 + 0.3, 0);
    add(new RoundedBoxGeometry(3.7, 0.95, 3.2, 3, 0.2), 0, height + 0.5, 0);
    top = height + 1;
  } else if (shape === "queue") {
    const plate = new RoundedBoxGeometry(0.42, 2.2, 2.9, 3, 0.16);
    for (let i = 0; i < 5; i += 1) add(plate, -1.5 + i * 0.75, 1.42, 0);
    top = 2.6;
  } else {
    const round = shape === "disks";
    const slab = round ? new CylinderGeometry(1.66, 1.66, 0.3, 64) : new RoundedBoxGeometry(3.1, 0.3, 3.1, 3, 0.1);
    const pane = round ? new CylinderGeometry(1.5, 1.5, FLOOR - 0.28, 64) : new BoxGeometry(2.8, FLOOR - 0.28, 2.8);
    for (let i = 0; i < floors; i += 1) {
      dropped = new Group();
      dropped.position.y = 0.3 + FLOOR * (i + 0.5);
      const inner = new Mesh(pane, glass), cap = new Mesh(slab, material);
      inner.position.y = -0.15;
      cap.position.y = FLOOR / 2 - 0.15;
      dropped.add(inner, cap);
      group.add(dropped);
    }
    top = 0.3 + floors * FLOOR;
  }
  group.traverse((o) => { if (o.isMesh) { o.castShadow = true; o.receiveShadow = true; } });
  const ring = new Mesh(new RingGeometry(0.93, 1, 72), new MeshBasicMaterial({ color: RED, transparent: true, opacity: 0, depthWrite: false }));
  ring.rotation.x = -Math.PI / 2;
  ring.position.set(at[0], 0.07, at[1]);
  return { name, group, material, glass, ring, dropped, top, lane: LANES.find((l) => l.name === name), color: new Color(WHITE) };
}

/** Low blue blocks all round: the rest of the estate. */
function buildBlocks(scene) {
  const random = seeded(77), dummy = new Object3D(), places = [];
  const free = (x, z) => !(Math.abs(z) < 11.6 && x > (z < 4 ? -27 : -16) && x < 19);
  for (let x = -62; x <= 66; x += 4) for (let z = -62; z <= 26; z += 4) if (free(x, z) && random() > 0.24) places.push([x, z]);
  const blocks = new InstancedMesh(new BoxGeometry(1, 1, 1), windows(new MeshStandardMaterial({ roughness: 0.5, envMapIntensity: 0.55 }), { width: 0.44, height: 0.52, lit: "#a9c8ff", share: 0.2 }), places.length);
  const color = new Color();
  places.forEach(([x, z], i) => {
    const far = clamp((-z - 10) / 45), front = z > 10 ? 0.35 : 1, high = 0.8 + random() ** 2.4 * (4 + far * 13) * front;
    dummy.position.set(x + (random() - 0.5) * 0.5, high / 2, z + (random() - 0.5) * 0.5);
    dummy.scale.set(2.3 + random(), high, 2.3 + random());
    dummy.updateMatrix();
    blocks.setMatrixAt(i, dummy.matrix);
    blocks.setColorAt(i, color.set("#1a52dc").lerp(PALE, random() * 0.3));
  });
  blocks.castShadow = true;
  blocks.receiveShadow = true;
  scene.add(blocks);
  return { set value(v) { blocks.scale.y = Math.max(0.001, v); } };
}

function buildArrow() {
  const arrow = new Group();
  const material = new MeshStandardMaterial({ color: WHITE, roughness: 0.4 });
  const shaft = new Mesh(new CylinderGeometry(0.075, 0.075, 5, 12), material);
  shaft.position.y = 3;
  const head = new Mesh(new ConeGeometry(0.34, 1.05, 4), material);
  head.rotation.x = Math.PI;
  head.position.y = 0.5;
  arrow.add(shaft, head);
  for (let i = 0; i < 3; i += 1) {
    const feather = new Mesh(new BoxGeometry(0.5, 1.15, 0.05), material);
    const holder = new Group();
    feather.position.set(0.28, 5, 0);
    holder.rotation.y = (i * Math.PI * 2) / 3;
    holder.add(feather);
    arrow.add(holder);
  }
  arrow.traverse((o) => { o.castShadow = true; });
  return arrow;
}

/**
 * The service city. `state()` gives the minute of the incident to show and how
 * far the page has left the opening shot; labels is where names are written.
 */
export async function createCity(canvas, labels, state) {
  const stage = createStage(canvas, { fov: 30, background: BLUE, shadows: true });
  const { scene, camera, renderer } = stage;
  renderer.shadowMap.type = PCFShadowMap;
  scene.fog = new Fog(BLUE, 42, 92);

  const sun = new DirectionalLight("#fff6e8", 2.6);
  sun.position.set(-24, 34, 20);
  sun.castShadow = true;
  sun.shadow.mapSize.set(2048, 2048);
  Object.assign(sun.shadow.camera, { left: -34, right: 34, top: 30, bottom: -30, near: 5, far: 95 });
  sun.shadow.bias = -0.0006;
  sun.shadow.normalBias = 0.04;
  scene.add(sun, new AmbientLight("#c9d8ff", 0.55));
  scene.environment = studio(renderer);
  scene.environmentIntensity = 0.75;

  const ground = new Mesh(new PlaneGeometry(260, 260), new ShadowMaterial({ color: "#061c66", opacity: 0.42 }));
  ground.rotation.x = -Math.PI / 2;
  ground.receiveShadow = true;
  scene.add(ground);
  const grow = buildBlocks(scene);

  const services = Object.entries(SERVICES).map(([name, spec]) => buildService(name, spec));
  const byName = Object.fromEntries(services.map((s) => [s.name, s]));
  for (const s of services) {
    scene.add(s.group, s.ring);
    s.label = document.createElement("span");
    s.label.textContent = s.name;
    s.anchor = new Vector3(s.group.position.x, s.top + 0.75, s.group.position.z);
    labels.append(s.label);
  }

  const PACKETS = 7;
  const calls = CALLS.map(([from, to]) => {
    const curve = road(SERVICES[from].at, SERVICES[to].at);
    const material = new MeshBasicMaterial({ color: LINE });
    const line = new Mesh(new TubeGeometry(curve, 90, 0.07, 6), material);
    scene.add(line);
    return { to: byName[to], from: byName[from], curve, material, length: curve.getLength(), offset: 0 };
  });
  const packets = new InstancedMesh(new RoundedBoxGeometry(0.62, 0.3, 0.3, 3, 0.14), new MeshBasicMaterial(), calls.length * PACKETS);
  packets.frustumCulled = false;
  scene.add(packets);

  const target = byName["card-api"];
  const arrow = buildArrow();
  const landing = new Vector3(target.group.position.x, target.top - 0.55, 0);
  const flight = new QuadraticBezierCurve3(new Vector3(-15, 7, -3), new Vector3(3, 24, -2), landing);
  scene.add(arrow);
  const archer = await archerRelief({ width: 9.6 });
  archer.position.set(-18.6, 4.9, -5);
  scene.add(archer);

  // At the end the camera flies to card-api, where the app's own screen opens up
  // and the city gives way to the white of the page.
  const { mesh: screen } = sheet();
  Object.assign(screen.material, { fog: false, depthTest: false });
  screen.renderOrder = 12;
  const veil = new Mesh(new PlaneGeometry(200, 120), new MeshBasicMaterial({ color: WHITE, transparent: true, opacity: 0, fog: false, toneMapped: false, depthTest: false, depthWrite: false }));
  veil.renderOrder = 11;
  veil.visible = screen.visible = false;
  scene.add(veil, screen);
  new TextureLoader().load("/assets/screens/home.webp", (map) => {
    map.colorSpace = SRGBColorSpace;
    map.anisotropy = 8;
    screen.material.map = map;
    screen.material.needsUpdate = true;
  });

  const dummy = new Object3D(), color = new Color(), at = new Vector3(), ahead = new Vector3(), eye = new Vector3(), look = new Vector3(), up = new Vector3(0, 1, 0);
  let shown = null, shadowKey = "", age = still.matches ? 9 : 0;
  /** The city builds itself once: each part comes up after its own delay, in seconds. */
  const rise = (delay) => { const t = clamp((age - delay) / 1.1); return 1 - (1 - t) ** 4; };
  const pointer = { x: 0, y: 0 }, wish = { x: 0, y: 0 };
  if (matchMedia("(hover: hover)").matches && !still.matches) addEventListener("pointermove", (e) => { wish.x = (e.clientX / innerWidth) * 2 - 1; wish.y = (e.clientY / innerHeight) * 2 - 1; }, { passive: true });

  const aim = (minute, opening, dive) => {
    let i = 0;
    while (i < SHOTS.length - 2 && minute > SHOTS[i + 1].minute) i += 1;
    const [a, b] = [SHOTS[i], SHOTS[i + 1]];
    const t = ramp(minute, a.minute, b.minute);
    eye.set(...a.from).lerp(at.set(...b.from), t);
    look.set(...a.to).lerp(at.set(...b.to), t);
    const portrait = clamp((1.25 - camera.aspect) / 0.75);
    eye.sub(look).multiplyScalar(1 + portrait * lerp(0.85, 1.1, opening)).add(look);
    const arrive = (1 - rise(0)) * 0.35;
    eye.x += pointer.x * 1.6;
    eye.y += pointer.y * -0.9 + arrive * 14;
    const back = eye.distanceTo(look) * (1 - 1 / (1 + portrait * lerp(0.85, 1.1, opening)));
    scene.fog.near = 42 + back;
    scene.fog.far = 92 + back;
    camera.position.copy(eye);
    camera.lookAt(look);
    // Leaves room for the text: beside the scene when wide, below it on phones.
    const { width: w, height: h } = stage;
    const fly = ramp(dive, 0, 0.8);
    if (fly > 0) {
      const away = Math.max(6 * 1.42, (8 * 1.12) / camera.aspect) / 2 / Math.tan((camera.fov * Math.PI) / 360);
      camera.position.lerp(at.set(target.group.position.x, 7, 6 + away), fly);
      camera.lookAt(look.lerp(at.set(target.group.position.x, 7, 6), ramp(dive, 0, 0.6)));
    }
    const x = portrait ? 0 : lerp(-0.15, -0.07, opening), y = portrait ? lerp(0.2, -0.24, opening) : lerp(0.03, -0.2, opening);
    camera.setViewOffset(w, h, x * w * (1 - fly), lerp(y, -0.035, fly) * h, w, h);
    camera.updateMatrixWorld();
  };

  stage.draw = (time, dt) => {
    const goal = state();
    shown ??= { ...goal };
    const follow = still.matches ? 1 : 1 - Math.exp(-dt * 7);
    shown.minute = lerp(shown.minute, goal.minute, follow);
    shown.opening = lerp(shown.opening, goal.opening, follow);
    shown.dive = lerp(shown.dive, goal.dive, follow);
    const { minute, opening, dive } = shown;
    const moving = still.matches ? 0 : 1;
    age += dt;
    pointer.x = lerp(pointer.x, wish.x, 1 - Math.exp(-dt * 3));
    pointer.y = lerp(pointer.y, wish.y, 1 - Math.exp(-dt * 3));
    aim(minute, opening, dive);

    const found = ramp(minute, FOUND - 0.6, FOUND + 0.4);
    services.forEach((s, i) => { s.group.scale.y = Math.max(0.001, rise(0.35 + i * 0.12)); });
    grow.value = rise(0.1);
    for (const s of services) {
      const failing = s.lane ? ramp(minute, s.lane.from - 0.5, s.lane.from + 1) : 0;
      const start = s === target;
      s.color.copy(WHITE).lerp(RED, failing);
      if (!start) s.color.lerp(AMBER, failing * found);
      s.material.color.copy(s.color);
      s.material.emissive.copy(s.color).multiplyScalar(failing * 0.18);
      s.glass.color.copy(GLASS).lerp(s.color, failing);
      s.glass.emissive.copy(s.color).multiplyScalar(failing * 0.3);
      const wave = moving ? (time * 0.55) % 1 : 0.4;
      s.ring.scale.setScalar(lerp(2.6, start ? 8 : 5, wave));
      s.ring.material.color.copy(start ? WHITE : s.color);
      s.ring.material.opacity = failing * (1 - wave) * (start ? 1 : 1 - found) * 0.9;
      pinLabel(stage, s.label, s.anchor);
      if (!s.lane) s.label.style.opacity = 1 - ramp(minute, LANES[0].from, LANES[0].from + 2);
      s.label.dataset.state = failing > 0.5 ? (start ? "start" : found > 0.5 ? "react" : "bad") : "";
    }

    // A release adds a floor to payments.
    const drop = 1 - ramp(minute, RELEASE - 3, RELEASE);
    const { dropped, top } = byName.payments;
    dropped.position.y = top - FLOOR / 2 + drop * 9;
    dropped.visible = minute > RELEASE - 3.2;

    calls.forEach((call, c) => {
      const failing = call.to.lane ? ramp(minute, call.to.lane.from - 0.5, call.to.lane.from + 1) : 0;
      const calm = failing * found * (call.to === target ? 0 : 1);
      color.copy(LINE).lerp(RED, failing).lerp(AMBER, calm);
      call.material.color.copy(color);
      call.offset += (dt * moving * lerp(3.4, 0.7, failing)) / call.length;
      for (let i = 0; i < PACKETS; i += 1) {
        const p = (call.offset + i / PACKETS) % 1;
        call.curve.getPointAt(p, at);
        call.curve.getPointAt(Math.min(1, p + 0.01), ahead);
        dummy.position.set(at.x, 0.28, at.z);
        dummy.rotation.set(0, Math.atan2(at.z - ahead.z, ahead.x - at.x), 0);
        dummy.updateMatrix();
        packets.setMatrixAt(c * PACKETS + i, dummy.matrix);
        packets.setColorAt(c * PACKETS + i, color.lerp(WHITE, 0.55 * (1 - failing)));
      }
    });
    packets.instanceMatrix.needsUpdate = true;
    if (packets.instanceColor) packets.instanceColor.needsUpdate = true;

    const fly = clamp((minute - (FOUND - 3.4)) / 3.2);
    arrow.visible = fly > 0;
    if (arrow.visible) {
      flight.getPoint(fly, arrow.position);
      flight.getTangent(fly, ahead).negate();
      arrow.quaternion.setFromUnitVectors(up, ahead);
    }
    labels.style.opacity = (1 - opening) * (1 - ramp(dive, 0, 0.2));
    screen.visible = dive > 0.02 && Boolean(screen.material.map);
    veil.visible = dive > 0.3;
    const grown = ramp(dive, 0.02, 0.8), { x: tx } = target.group.position;
    screen.position.set(tx, lerp(2.2, 7, grown), lerp(1.45, 6, grown));
    screen.scale.setScalar(lerp(0.3, 1, grown));
    veil.position.set(tx, 7, 5.4);
    veil.material.opacity = ramp(dive, 0.42, 0.8);
    // The archer turns with the camera, but not all the way, so its thickness shows.
    archer.rotation.y = Math.atan2(camera.position.x - archer.position.x, camera.position.z - archer.position.z) - 0.3 + pointer.x * 0.12;
    const present = Math.max(1 - ramp(minute, RELEASE - 8, RELEASE - 4), ramp(minute, 38, 39.5) * (1 - ramp(minute, FOUND + 1, FOUND + 2.5)));
    archer.scale.setScalar(Math.max(0.001, present * rise(0.5)));
    archer.visible = present > 0.01;

    const key = `${Math.min(age, 3).toFixed(2)}|${archer.scale.x.toFixed(2)}|${dropped.position.y.toFixed(2)}|${dropped.visible}|${fly.toFixed(3)}`;
    if (key !== shadowKey) { shadowKey = key; renderer.shadowMap.needsUpdate = true; }
  };
  stage.start();
  return stage;
}
