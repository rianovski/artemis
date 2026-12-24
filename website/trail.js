import {
  AmbientLight, CatmullRomCurve3, Color, CylinderGeometry, DirectionalLight, DoubleSide, Group, Mesh, MeshBasicMaterial, MeshPhysicalMaterial,
  MeshStandardMaterial, PCFShadowMap, PlaneGeometry, RingGeometry, ShadowMaterial, SphereGeometry, TubeGeometry, Vector3,
} from "three";
import { RoundedBoxGeometry } from "three/examples/jsm/geometries/RoundedBoxGeometry.js";
import { studio, windows } from "./look.js";
import { clamp, createStage, lerp, pinLabel, ramp, still } from "./stage.js";

const BRAND = "#1f4fd8", RED = "#dc2b2b";
const CLOUD = 5.2;
const v = (x, y, z) => new Vector3(x, y, z);
/** The attacker's way. */
const WAY = [
  v(-46, CLOUD + 3, 13), v(-34, CLOUD + 1.3, 7.6), v(-26, CLOUD + 0.75, 4.6), v(-20.4, CLOUD + 0.75, 2.6), v(-17, CLOUD + 0.75, 0.6), v(-13.4, CLOUD + 0.75, -1.6), v(-9, CLOUD + 0.75, -1.2),
  v(-5.4, CLOUD + 0.75, -0.2), v(-3.2, CLOUD + 0.72, 0), v(0.25, CLOUD * 0.5 + 0.95, 0), v(3.8, 0.8, 0.1), v(6.6, 0.75, 1.5), v(10.4, 0.75, 2.6), v(14.4, 0.75, 0.4), v(17, 0.75, -2.4), v(21, 0.75, -1.4), v(24.4, 0.75, 1),
];
/** Where the way pauses at each step, as x. */
const STOPS = [-19.6, -13.2, 7.4, 14.6, 24.4];
/** Where the camera looks, how far away it stands, and from which side, at the start and at each step. */
const SHOTS = [
  { at: v(-17, CLOUD, 1.5), far: 46, turn: -0.5, high: 0.5 },
  { at: v(-12.5, CLOUD, -0.5), far: 42, turn: -0.2, high: 0.62 },
  { at: v(3.5, 1.6, 0.8), far: 50, turn: 0.16, high: 0.52 },
  { at: v(15, 1.4, -0.4), far: 42, turn: 0.42, high: 0.58 },
  { at: v(22.5, 1.2, 0), far: 44, turn: 0.62, high: 0.56 },
];

/** An example break-in from a web app in the cloud to a database on site. `along()` runs from 0 to the number of steps. */
export async function createTrail(canvas, labels, along) {
  const stage = createStage(canvas, { fov: 26, background: "#edf1fc", shadows: true });
  const { scene, camera, renderer } = stage;
  renderer.shadowMap.type = PCFShadowMap;
  scene.environment = studio(renderer, { sky: "#c5d5ff" });
  scene.environmentIntensity = 0.55;
  const sun = new DirectionalLight("#ffffff", 2);
  sun.position.set(-14, 34, 16);
  sun.castShadow = true;
  sun.shadow.mapSize.set(2048, 2048);
  Object.assign(sun.shadow.camera, { left: -40, right: 40, top: 26, bottom: -26, near: 5, far: 90 });
  sun.shadow.normalBias = 0.05;
  scene.add(sun, new AmbientLight("#dfe8ff", 0.9));
  const ground = new Mesh(new PlaneGeometry(160, 120), new ShadowMaterial({ color: BRAND, opacity: 0.17 }));
  ground.rotation.x = -Math.PI / 2;
  ground.position.y = -0.62;
  ground.receiveShadow = true;
  scene.add(ground);

  const shiny = (color) => new MeshPhysicalMaterial({ color, roughness: 0.32, clearcoat: 0.6, clearcoatRoughness: 0.2 });
  const white = new MeshStandardMaterial({ color: "#ffffff", roughness: 0.5, emissive: "#ffffff", emissiveIntensity: 0.22 }), blue = shiny(BRAND), pale = shiny("#cfdcfb");
  const solid = (geometry, material, x, y, z, parent = scene) => {
    const mesh = new Mesh(geometry, material);
    mesh.position.set(x, y, z);
    mesh.castShadow = mesh.receiveShadow = true;
    parent.add(mesh);
    return mesh;
  };
  const box = (w, h, d, r = 0.2) => new RoundedBoxGeometry(w, h, d, 4, r);

  // Two sites and the private link between them.
  solid(box(25, 0.8, 17, 0.38), white, -15.5, CLOUD, -0.4);
  for (const [x, z] of [[-24, -5], [-24, 5], [-7, -5], [-7, 5]]) solid(new CylinderGeometry(0.42, 0.42, CLOUD, 28), pale, x, CLOUD / 2 - 0.6, z);
  solid(box(28, 0.8, 17, 0.38), white, 17.5, 0, -0.4);
  const link = solid(box(8.8, 0.34, 2.8, 0.14), blue, 0.25, CLOUD * 0.5 + 0.22, 0);
  link.rotation.z = -Math.atan2(CLOUD, 6.5);

  /** What an attacker can reach. Each one carries an agent on top, and turns red when it is taken. */
  const targets = [];
  const target = (step, name, x, y, z, build) => {
    const group = new Group(), skin = shiny("#cfdcfb");
    group.position.set(x, y + 0.4, z);
    scene.add(group);
    const top = build(group, skin);
    const agent = solid(new CylinderGeometry(0.55, 0.55, 0.26, 40), blue, 0, top + 0.13, 0, group);
    const ring = new Mesh(new RingGeometry(0.86, 1, 64), new MeshBasicMaterial({ color: BRAND, transparent: true, side: DoubleSide, depthWrite: false }));
    ring.rotation.x = -Math.PI / 2;
    ring.position.y = top + 0.3;
    group.add(ring);
    const label = document.createElement("span");
    label.textContent = name;
    labels.append(label);
    targets.push({ step, skin, agent, ring, label, tip: v(x, y + 0.4 + top + 0.7, z) });
  };
  const glass = (skin) => windows(skin, { width: 0.8, height: 0.8, base: 0, lit: "#ffffff", share: 0.35 });
  const block = (w, h, d) => (group, skin) => { solid(box(w, h, d), glass(skin), 0, h / 2, 0, group); return h; };
  const rack = (group, skin) => { for (let i = 0; i < 4; i += 1) solid(box(3.4, 0.72, 2.8, 0.12), skin, 0, 0.38 + i * 0.84, 0, group); return 3.3; };
  const disks = (group, skin) => { for (let i = 0; i < 4; i += 1) solid(new CylinderGeometry(1.9, 1.9, 0.72, 56), skin, 0, 0.38 + i * 0.86, 0, group); return 3.4; };

  target(0, "Web app", -20.2, CLOUD, -0.6, block(4, 4.6, 3.6));
  target(1, "Its container", -13.6, CLOUD, -4.8, block(3.4, 2.8, 3.2));
  target(2, "Linux host", 7.2, 0, -2, rack);
  target(3, "Next server", 14.2, 0, -3.6, rack);
  target(4, "Database", 24.6, 0, -2.4, disks);
  // The rest of both sites.
  for (const [x, z, w, h] of [[-25.4, -5.4, 2.4, 2], [-8.2, -5.2, 2.6, 2.1], [-7, 4.6, 2.4, 1.6], [-13.4, 4.8, 3, 1.9]]) solid(box(w, h, w), pale, x, CLOUD + 0.4 + h / 2, z);
  for (const [x, z, w, h] of [[5.6, -6.4, 2.6, 1.8], [18.4, 5, 3, 2], [11, 5.4, 2.6, 1.5], [20, -6.2, 2.6, 2.2], [29, 4.8, 2.6, 2.6]]) solid(box(w, h, w), pale, x, 0.4 + h / 2, z);

  // The red line grows behind the attacker.
  const way = new CatmullRomCurve3(WAY, false, "centripetal");
  const SEGMENTS = 520, SIDES = 12;
  const tube = new TubeGeometry(way, SEGMENTS, 0.17, SIDES);
  const red = new MeshStandardMaterial({ color: RED, roughness: 0.35, emissive: RED, emissiveIntensity: 0.25 });
  const line = new Mesh(tube, red);
  line.castShadow = true;
  scene.add(line);
  const head = solid(new SphereGeometry(0.52, 36, 24), red, 0, 0, 0);

  const site = (text, x, y, z) => {
    const label = document.createElement("span");
    label.textContent = text;
    label.className = "site";
    labels.append(label);
    return { label, tip: v(x, y, z) };
  };
  const sites = [site("Your cloud", -21, CLOUD - 0.5, 8.4), site("Your data centre", 12, -0.5, 8.4)];

  /** Parts of the way that are done when each step has been told. The way never turns back in x. */
  const partAt = (x) => { let u = 0; while (u < 1 && way.getPointAt(u).x < x) u += 0.002; return Math.min(u, 1); };
  const REACH = [partAt(-34), ...STOPS.map(partAt)];
  const calm = new Color("#cfdcfb"), taken = new Color("#ef8f8f");
  const look = v(0, 0, 0), spot = v(0, 0, 0);
  let now = null;
  stage.draw = (time, dt) => {
    now = now === null || still.matches ? along() : lerp(now, along(), 1 - Math.exp(-dt * 5));
    const steps = SHOTS.length, step = Math.min(steps - 1, Math.floor(now)), part = now - step;
    const gone = lerp(REACH[step], REACH[step + 1], ramp(part, 0, 0.42));
    tube.setDrawRange(0, Math.floor(SEGMENTS * gone) * SIDES * 6);
    way.getPointAt(clamp(gone, 0.001, 1), head.position);

    const a = SHOTS[step], b = SHOTS[Math.min(steps - 1, step + 1)], t = ramp(part, 0.72, 1.12) / ramp(1, 0.72, 1.12);
    const mix = (key) => lerp(a[key], b[key], clamp(t));
    look.lerpVectors(a.at, b.at, clamp(t));
    const wide = stage.width > 900, far = mix("far") * Math.max(1, (wide ? 1.5 : 0.92) / camera.aspect);
    const turn = mix("turn") + (still.matches ? 0 : Math.sin(time * 0.25) * 0.03), high = mix("high");
    camera.position.set(look.x + Math.sin(turn) * Math.cos(high) * far, look.y + Math.sin(high) * far, look.z + Math.cos(turn) * Math.cos(high) * far);
    camera.lookAt(look);
    // The text stands on the left of wide screens and at the bottom of narrow ones.
    camera.setViewOffset(stage.width, stage.height, wide ? -stage.width * 0.17 : 0, wide ? stage.height * -0.03 : stage.height * 0.18, stage.width, stage.height);
    camera.updateMatrixWorld();

    for (const { step: own, skin, agent, ring, label, tip } of targets) {
      const seen = ramp(now - own, 0.36, 0.5);
      skin.color.lerpColors(calm, taken, seen);
      agent.scale.setScalar(1 + 0.35 * seen);
      const wave = still.matches ? 0.5 : (time * 0.55 + own * 0.3) % 1;
      ring.scale.setScalar(1 + wave * 3.4);
      ring.material.opacity = seen * (1 - wave) * 0.85;
      label.dataset.state = seen > 0.5 ? "start" : "";
      pinLabel(stage, label, tip);
      label.style.opacity = clamp(1.6 - Math.abs(spot.copy(tip).sub(look).x) / 11);
    }
    for (const { label, tip } of sites) {
      pinLabel(stage, label, tip);
      label.style.opacity = clamp(2 - Math.abs(tip.x - look.x) / 9);
    }
    renderer.shadowMap.needsUpdate = true;
  };
  stage.start();
  return stage;
}
