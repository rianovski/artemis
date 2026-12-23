import {
  AmbientLight, DirectionalLight, InstancedMesh, Mesh, MeshPhysicalMaterial, Object3D, PCFShadowMap, PlaneGeometry, ShadowMaterial, Vector3,
} from "three";
import { RoundedBoxGeometry } from "three/examples/jsm/geometries/RoundedBoxGeometry.js";
import { studio } from "./look.js";
import { clamp, createStage, lerp, pinLabel, still } from "./stage.js";

const SIDE = 4, SPACE = 11.5, APART = 2.6;

/**
 * Memory as piles of blocks, one block for each MiB. `pairs` holds
 * [other tool, its MiB, Artemis's MiB]; `drop()` runs from 0, empty, to 1.
 */
export async function createWeight(canvas, labels, pairs, drop) {
  const stage = createStage(canvas, { fov: 18, background: "#ffffff", shadows: true });
  const { scene, camera, renderer } = stage;
  renderer.shadowMap.type = PCFShadowMap;
  scene.environment = studio(renderer, { sky: "#c5d5ff" });
  scene.environmentIntensity = 0.7;
  const sun = new DirectionalLight("#ffffff", 2.1);
  sun.position.set(-16, 34, 18);
  sun.castShadow = true;
  sun.shadow.mapSize.set(2048, 2048);
  Object.assign(sun.shadow.camera, { left: -36, right: 36, top: 26, bottom: -26, near: 5, far: 90 });
  sun.shadow.normalBias = 0.05;
  scene.add(sun, new AmbientLight("#e4ebff", 0.8));
  const ground = new Mesh(new PlaneGeometry(200, 120), new ShadowMaterial({ color: "#1f4fd8", opacity: 0.16 }));
  ground.rotation.x = -Math.PI / 2;
  ground.receiveShadow = true;
  scene.add(ground);

  const block = new RoundedBoxGeometry(0.94, 0.94, 0.94, 2, 0.1);
  const piles = [], tags = [], middle = (pairs.length - 1) / 2;
  const pile = (count, x, material, order) => {
    const mesh = new InstancedMesh(block, material, count);
    mesh.castShadow = mesh.receiveShadow = true;
    mesh.frustumCulled = false;
    scene.add(mesh);
    piles.push({ mesh, count, x, order });
  };
  const tag = (name, amount, x, ours) => {
    const label = document.createElement("span");
    label.innerHTML = `${name}<b>${amount} MiB</b>`;
    label.className = ours ? "ours" : "";
    labels.append(label);
    tags.push({ label, at: new Vector3(x, Math.ceil(amount / SIDE ** 2) + 0.6, 0) });
  };
  const pale = new MeshPhysicalMaterial({ color: "#b9c6e2", roughness: 0.45 });
  const blue = new MeshPhysicalMaterial({ color: "#1f4fd8", roughness: 0.28, clearcoat: 0.8, clearcoatRoughness: 0.2 });
  pairs.forEach(([name, theirs, ours], i) => {
    const x = (i - middle) * SPACE;
    pile(Math.round(theirs), x - APART, pale, i);
    pile(Math.round(ours), x + APART, blue, i);
    tag(name, Math.round(theirs), x - APART, false);
    tag("Artemis", Math.round(ours), x + APART, true);
  });

  const dummy = new Object3D(), at = new Vector3();
  let on = null, drawn = -1;
  stage.draw = (time, dt) => {
    on = on === null || still.matches ? drop() : lerp(on, drop(), 1 - Math.exp(-dt * 4));
    // Narrow screens cannot hold all pairs, so the camera walks past them.
    const full = pairs.length * SPACE + 7, seen = camera.aspect > 1.6 ? full : Math.max(15.5, camera.aspect * 23);
    const walk = (full - seen) / 2, x = lerp(-walk, walk, clamp((on - 0.25) / 0.7));
    const away = seen / camera.aspect / 2 / Math.tan((camera.fov * Math.PI) / 360);
    camera.position.set(x - away * 0.1, 5 + away * 0.36, away * 0.93);
    camera.lookAt(x, 6, 0);
    camera.updateMatrixWorld();
    if (Math.abs(on - drawn) > 0.0005) {
      drawn = on;
      for (const { mesh, count, x: px, order } of piles) {
        for (let i = 0; i < count; i += 1) {
          const layer = Math.floor(i / SIDE ** 2), spot = i % SIDE ** 2;
          const start = order * 0.06 + (i / 215) * 0.45, t = clamp((on * 1.05 - start) / 0.18);
          dummy.position.set(px + (spot % SIDE) - 1.5, layer + 0.5 + (1 - t * t) * 16, Math.floor(spot / SIDE) - 1.5);
          dummy.rotation.set((1 - t) * 1.2, (1 - t) * (i % 5), 0);
          dummy.scale.setScalar(Math.max(0.001, Math.min(1, t * 5)));
          dummy.updateMatrix();
          mesh.setMatrixAt(i, dummy.matrix);
        }
        mesh.instanceMatrix.needsUpdate = true;
      }
      renderer.shadowMap.needsUpdate = true;
    }
    tags.forEach(({ label, at: place }, i) => {
      pinLabel(stage, label, at.copy(place));
      label.style.opacity = clamp((on - 0.5 - Math.floor(i / 2) * 0.06) * 6);
    });
  };
  stage.start();
  return stage;
}
