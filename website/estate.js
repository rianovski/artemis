import {
  AmbientLight, BoxGeometry, Color, CylinderGeometry, DirectionalLight, Group, InstancedMesh, Mesh, MeshBasicMaterial, MeshStandardMaterial,
  Object3D, PCFShadowMap, PlaneGeometry, ShadowMaterial, SRGBColorSpace, TextureLoader, Vector3,
} from "three";
import { RoundedBoxGeometry } from "three/examples/jsm/geometries/RoundedBoxGeometry.js";
import { clamp, createStage, lerp, pinLabel, still } from "./stage.js";

const BRAND = "#1f4fd8";
const STORES = [["Metrics", -4.4, -2.5], ["Logs", 4.4, -2.5], ["Traces", -4.4, 2.5], ["Profiles", 4.4, 2.5]];
/** Hosts on the lowest deck: place, size and height. Each one carries an agent. */
const HOSTS = [
  [-6.6, -3.6, 1.9, 1.1], [-4.1, -3.6, 1.9, 1.1], [-6.6, -1.1, 1.9, 1.1], [-4.1, -1.1, 1.9, 1.1], [-6.6, 1.4, 1.9, 1.1], [-4.1, 1.4, 1.9, 1.1],
  [0, -3, 2.7, 2.1], [0, 0.9, 2.7, 1.6], [5.4, -3, 3.1, 1.3], [5.4, 0.9, 3.1, 2.4],
];

/** Hosts, hub and web app as three decks that move apart. `spread()` is 0 when stacked and 1 when open. */
export async function createEstate(canvas, labels, spread) {
  const stage = createStage(canvas, { fov: 24, background: "#edf1fc", shadows: true });
  const { scene, camera, renderer } = stage;
  renderer.shadowMap.type = PCFShadowMap;
  const sun = new DirectionalLight("#ffffff", 2.3);
  sun.position.set(-7, 36, 9);
  sun.castShadow = true;
  sun.shadow.mapSize.set(1024, 1024);
  Object.assign(sun.shadow.camera, { left: -20, right: 20, top: 20, bottom: -20, near: 5, far: 70 });
  sun.shadow.normalBias = 0.05;
  scene.add(sun, new AmbientLight("#dfe8ff", 1.7));
  const ground = new Mesh(new PlaneGeometry(90, 90), new ShadowMaterial({ color: "#1f4fd8", opacity: 0.16 }));
  ground.rotation.x = -Math.PI / 2;
  ground.position.y = -0.5;
  ground.receiveShadow = true;
  scene.add(ground);

  const solid = (color) => new MeshStandardMaterial({ color, roughness: 0.6 });
  const white = solid("#ffffff"), blue = solid(BRAND), pale = solid("#cfdcfb");
  const deck = (material) => {
    const group = new Group();
    group.add(new Mesh(new RoundedBoxGeometry(18, 0.6, 11.4, 4, 0.28), material));
    scene.add(group);
    return group;
  };
  const put = (parent, geometry, material, x, y, z) => { const mesh = new Mesh(geometry, material); mesh.position.set(x, y, z); parent.add(mesh); return mesh; };

  const hosts = deck(white);
  for (const [x, z, size, high] of HOSTS) {
    put(hosts, new RoundedBoxGeometry(size, high, size, 3, 0.14), pale, x, 0.3 + high / 2, z + 0.9);
    put(hosts, new CylinderGeometry(0.42, 0.42, 0.24, 32), blue, x, 0.42 + high, z + 0.9);
  }
  const hub = deck(blue);
  for (const [, x, z] of STORES) for (let i = 0; i < 3; i += 1) put(hub, new CylinderGeometry(1.55, 1.55, 0.5, 48), white, x, 0.62 + i * 0.62, z);

  const app = deck(white);
  const screen = await new TextureLoader().loadAsync("/assets/screens/home.webp");
  screen.colorSpace = SRGBColorSpace;
  screen.anisotropy = 16;
  screen.repeat.set(1, 0.78);
  screen.offset.set(0, 0.22);
  const face = put(app, new PlaneGeometry(17.2, 10.6), new MeshBasicMaterial({ map: screen, toneMapped: false }), 0, 0.315, 0);
  face.rotation.x = -Math.PI / 2;
  scene.traverse((o) => { if (o.isMesh && o !== ground && o !== face) { o.castShadow = true; o.receiveShadow = true; } });

  // The upper decks would put everything below them in the shade.
  for (const group of [app, hub]) group.children[0].castShadow = false;

  const RISE = 6;
  const beads = new InstancedMesh(new BoxGeometry(0.13, 0.5, 0.13), new MeshBasicMaterial({ color: new Color(BRAND) }), (HOSTS.length + STORES.length) * RISE);
  beads.frustumCulled = false;
  scene.add(beads);

  const tag = (text, className, parent, x, y, z) => {
    const label = document.createElement("span");
    label.textContent = text;
    label.className = className;
    labels.append(label);
    return { label, parent, at: new Vector3(x, y, z) };
  };
  const tags = [
    ...STORES.map(([name, x, z]) => tag(name, "", hub, x, 2.5, z)),
    tag("Kubernetes", "", hosts, -5.3, 2.2, 0), tag("Linux VMs", "", hosts, 0, 3.1, 0), tag("Windows Server", "", hosts, 5.4, 3.3, 1.8),
  ];

  const dummy = new Object3D(), at = new Vector3();
  let open = null;
  stage.draw = (time, dt) => {
    open = open === null || still.matches ? spread() : lerp(open, spread(), 1 - Math.exp(-dt * 6));
    hub.position.y = lerp(3.4, 7.2, open);
    app.position.y = lerp(6.6, 14.2, open);
    const turn = lerp(0.72, 0.5, open), far = 63 * Math.max(1, 1.02 / camera.aspect);
    camera.position.set(Math.sin(turn) * far * 0.82, lerp(26, 33, open) * Math.max(1, 1.02 / camera.aspect), Math.cos(turn) * far * 0.82);
    camera.lookAt(0, lerp(3.8, 6.6, open), 0);
    let n = 0;
    const rise = (x, z, from, to, k) => {
      for (let i = 0; i < RISE; i += 1) {
        const p = ((still.matches ? 0 : time * 0.22) + i / RISE + k * 0.37) % 1;
        dummy.position.set(x, lerp(from, to, p), z);
        dummy.scale.setScalar(clamp(Math.min(p, 1 - p) * 9, 0.001, 1));
        dummy.updateMatrix();
        beads.setMatrixAt(n, dummy.matrix);
        n += 1;
      }
    };
    HOSTS.forEach(([x, z, , high], k) => rise(x, z + 0.9, high + 0.7, hub.position.y - 0.4, k));
    STORES.forEach(([, x, z], k) => rise(x, z, hub.position.y + 2.2, app.position.y - 0.4, k));
    beads.instanceMatrix.needsUpdate = true;
    camera.updateMatrixWorld();
    for (const { label, parent, at: place } of tags) pinLabel(stage, label, at.copy(place).add(parent.position));
    labels.style.opacity = clamp(open * 2 - 0.8);
    renderer.shadowMap.needsUpdate = true;
  };
  stage.start();
  return stage;
}
