import {
  AmbientLight, CatmullRomCurve3, Color, Curve, CylinderGeometry, DirectionalLight, DoubleSide, Group, InstancedMesh, Mesh, MeshBasicMaterial,
  MeshPhysicalMaterial, Object3D, Plane, SphereGeometry, TubeGeometry, Vector3,
} from "three";
import { studio } from "./look.js";
import { createStage, lerp, pinLabel, ramp, still } from "./stage.js";

const HALF = 24;
class Helix extends Curve {
  constructor(radius, turns, phase) { super(); Object.assign(this, { radius, turns, phase }); }
  getPoint(t, out = new Vector3()) {
    const a = this.phase + t * this.turns * Math.PI * 2;
    return out.set(lerp(-HALF, HALF, t), Math.cos(a) * this.radius, Math.sin(a) * this.radius);
  }
}

/** A connection as a cable: telemetry inside, and one sleeve for each key exchange. `wrap()` runs from 0, bare, to 1. */
export async function createCable(canvas, labels, wrap) {
  const stage = createStage(canvas, { fov: 20, background: "#edf1fc" });
  const { scene, camera, renderer } = stage;
  renderer.localClippingEnabled = true;
  scene.environment = studio(renderer, { sky: "#c5d5ff" });
  scene.environmentIntensity = 0.8;
  const sun = new DirectionalLight("#ffffff", 1.6);
  sun.position.set(-4, 10, 8);
  scene.add(sun, new AmbientLight("#dfe8ff", 0.5));
  const cable = new Group();
  scene.add(cable);

  const wires = new Group(), pulses = [];
  cable.add(wires);
  const COLORS = ["#1f4fd8", "#5c8cff", "#0b1b3a", "#8fb0ff", "#1f4fd8", "#3f73f0"];
  COLORS.forEach((color, i) => {
    const curve = new Helix(0.4, 2.6, (i / COLORS.length) * Math.PI * 2);
    wires.add(new Mesh(new TubeGeometry(curve, 240, 0.2, 14), new MeshPhysicalMaterial({ color, roughness: 0.3, clearcoat: 1, clearcoatRoughness: 0.15 })));
    for (let k = 0; k < 6; k += 1) pulses.push({ curve, at: (k + i * 0.37) / 6 });
  });
  const lights = new InstancedMesh(new SphereGeometry(0.24, 20, 14), new MeshBasicMaterial({ color: "#ffffff" }), pulses.length);
  lights.frustumCulled = false;
  cable.add(lights);

  // Each sleeve is cut where its plane stands, so it can slide along the cable.
  const cut = (x) => new Plane(new Vector3(1, 0, 0), -x);
  const inner = cut(HALF), outer = cut(HALF);
  const sleeve = new Mesh(new CylinderGeometry(0.88, 0.88, HALF * 2, 72, 1, true), new MeshPhysicalMaterial({ color: "#ffffff", roughness: 0.22, clearcoat: 1, clearcoatRoughness: 0.1, side: DoubleSide, clippingPlanes: [inner] }));
  sleeve.rotation.z = Math.PI / 2;
  cable.add(sleeve);
  const rim = new Mesh(new TubeGeometry(new CatmullRomCurve3(Array.from({ length: 40 }, (_, i) => new Vector3(0, Math.cos((i / 40) * Math.PI * 2) * 0.86, Math.sin((i / 40) * Math.PI * 2) * 0.86)), true), 80, 0.05, 10, true), new MeshPhysicalMaterial({ color: "#ffffff", roughness: 0.3 }));
  cable.add(rim);
  const mesh = new Group(), blue = new MeshPhysicalMaterial({ color: new Color("#1f4fd8"), roughness: 0.28, clearcoat: 1, clearcoatRoughness: 0.12, clippingPlanes: [outer] });
  const STRANDS = 9;
  for (const way of [1, -1]) for (let i = 0; i < STRANDS; i += 1) mesh.add(new Mesh(new TubeGeometry(new Helix(1.02 + (way > 0 ? 0.05 : 0), 8 * way, (i / STRANDS) * Math.PI * 2), 480, 0.058, 7), blue));
  cable.add(mesh);

  const tags = [["Your telemetry", -5.3, 0.75], ["X25519", 0, 1.0], ["ML-KEM-768", 5.2, 1.25]].map(([text, x, y]) => {
    const label = document.createElement("span");
    label.textContent = text;
    labels.append(label);
    return { label, x, y };
  });

  const dummy = new Object3D(), at = new Vector3();
  let on = null;
  stage.draw = (time, dt) => {
    on = on === null || still.matches ? wrap() : lerp(on, wrap(), 1 - Math.exp(-dt * 5));
    const slim = Math.min(1, camera.aspect / 2.6), spin = still.matches ? 0 : time * 0.25;
    camera.position.set(-7 * slim, 5.2, 21);
    camera.lookAt(0, 0.1, 0);
    cable.scale.setScalar(lerp(0.95, 1, slim));
    const reach = lerp(0.42, 1, slim);
    const a = lerp(HALF * 0.6, -2.7 * reach, ramp(on, 0.05, 0.6)), b = lerp(HALF * 0.6, 2.5 * reach, ramp(on, 0.35, 0.95));
    const size = cable.scale.x;
    inner.constant = -a * size;
    outer.constant = -b * size;
    rim.position.x = a;
    wires.rotation.x = spin;
    lights.rotation.x = spin;
    mesh.rotation.x = -spin * 0.5;
    pulses.forEach((pulse, i) => {
      pulse.curve.getPoint((pulse.at + (still.matches ? 0 : time * 0.035)) % 1, at);
      dummy.position.copy(at);
      dummy.scale.set(2.1, 1, 1);
      dummy.updateMatrix();
      lights.setMatrixAt(i, dummy.matrix);
    });
    lights.instanceMatrix.needsUpdate = true;
    camera.updateMatrixWorld();
    const shows = [1, ramp(on, 0.4, 0.6), ramp(on, 0.75, 0.95)];
    tags.forEach(({ label, x, y }, i) => {
      pinLabel(stage, label, at.set(x * reach, y + 0.25, 0).multiplyScalar(size));
      label.style.opacity = shows[i];
    });
  };
  stage.start();
  return stage;
}
