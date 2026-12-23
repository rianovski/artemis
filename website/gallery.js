import { Color, Group, LinearFilter, LinearMipmapLinearFilter, Mesh, MeshBasicMaterial, PlaneGeometry, SRGBColorSpace, TextureLoader } from "three";
import { clamp, createStage, lerp, ramp, still } from "./stage.js";

/** A screen with round corners that can bend like a sheet, and pales towards the page when it stands further back. */
export function sheet(wide = 8, high = 6) {
  const uniforms = { bend: { value: 0 }, pale: { value: 0 } };
  const material = new MeshBasicMaterial({ transparent: true, toneMapped: false });
  material.onBeforeCompile = (shader) => {
    Object.assign(shader.uniforms, uniforms);
    shader.vertexShader = shader.vertexShader
      .replace("#include <common>", "#include <common>\nuniform float bend; varying vec2 vPlace;")
      .replace("#include <begin_vertex>", `vec3 transformed = position;
        vPlace = position.xy;
        transformed.z -= bend * position.y * position.y * 0.09;`);
    shader.fragmentShader = shader.fragmentShader
      .replace("#include <common>", "#include <common>\nuniform float pale; varying vec2 vPlace;")
      .replace("#include <opaque_fragment>", `
        vec2 q = abs(vPlace) - vec2(${(wide / 2 - 0.2).toFixed(2)}, ${(high / 2 - 0.2).toFixed(2)});
        float edge = length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - 0.2, soft = fwidth(edge);
        diffuseColor.a *= 1.0 - smoothstep(-soft, soft * 0.2, edge);
        outgoingLight = mix(outgoingLight, vec3(0.62, 0.72, 0.95), smoothstep(-0.03, -0.01, edge));
        outgoingLight = mix(outgoingLight, vec3(0.86, 0.9, 1.0), pale);
        #include <opaque_fragment>`);
  };
  return { uniforms, mesh: new Mesh(new PlaneGeometry(wide, high, 1, 40), material) };
}

function shade(wide, high) {
  const material = new MeshBasicMaterial({ color: new Color("#0b1b3a"), transparent: true, depthWrite: false });
  material.onBeforeCompile = (shader) => {
    shader.vertexShader = shader.vertexShader.replace("#include <common>", "#include <common>\nvarying vec2 vPlace;").replace("#include <begin_vertex>", "vec3 transformed = position; vPlace = position.xy;");
    shader.fragmentShader = shader.fragmentShader.replace("#include <common>", "#include <common>\nvarying vec2 vPlace;").replace("#include <opaque_fragment>", `
      vec2 q = abs(vPlace) - vec2(${(wide / 2 - 0.7).toFixed(2)}, ${(high / 2 - 0.7).toFixed(2)});
      float away = length(max(q, 0.0));
      diffuseColor.a *= 0.2 * pow(1.0 - smoothstep(0.0, 1.7, away), 2.0);
      #include <opaque_fragment>`);
  };
  return new Mesh(new PlaneGeometry(wide + 3, high + 3), material);
}

/**
 * The product screens as a row of sheets. `place()` is how far along the row
 * the page is: 0 is the first screen. On phones, `close` shows the top left of
 * each screen at a size that can be read.
 */
export async function createGallery(canvas, ids, place, close) {
  const wide = close ? 5.4 : 8, high = close ? 6.3 : 6, room = close ? 0.5 : 1;
  const stage = createStage(canvas, { fov: 22, background: "#ffffff" });
  const { scene, camera, renderer } = stage;
  const loader = new TextureLoader();
  const cards = ids.map((id) => {
    const card = new Group(), { mesh, uniforms } = sheet(wide, high), shadow = shade(wide, high);
    shadow.position.set(0, -0.45, -0.12);
    card.add(shadow, mesh);
    card.visible = false;
    scene.add(card);
    return { id, card, mesh, shadow, uniforms, ready: false, asked: false };
  });
  const load = async (item) => {
    if (item.asked) return;
    item.asked = true;
    const map = await loader.loadAsync(`/assets/screens/${item.id}.webp`);
    Object.assign(map, { colorSpace: SRGBColorSpace, anisotropy: renderer.capabilities.getMaxAnisotropy(), minFilter: LinearMipmapLinearFilter, magFilter: LinearFilter });
    if (close) {
      map.repeat.set(0.52, (0.52 * 1792 * high) / wide / 1344);
      map.offset.set(0, 1 - map.repeat.y);
    }
    item.mesh.material.map = map;
    item.mesh.material.needsUpdate = true;
    renderer.initTexture(map);
    item.ready = true;
    stage.wake();
  };
  await load(cards[0]);

  const pointer = { x: 0, y: 0 }, wish = { x: 0, y: 0 };
  if (!still.matches) canvas.addEventListener("pointermove", (e) => { const box = canvas.getBoundingClientRect(); wish.x = (e.clientX - box.left) / box.width - 0.5; wish.y = (e.clientY - box.top) / box.height - 0.5; });
  canvas.addEventListener("pointerleave", () => { wish.x = 0; wish.y = 0; });

  let at = null;
  stage.draw = (time, dt) => {
    const goal = place();
    // Each screen rests in front for a while, then makes room for the next.
    const step = Math.floor(goal), rested = step + ramp(goal - step, 0.28, 0.78);
    at = at === null || still.matches ? rested : lerp(at, rested, 1 - Math.exp(-dt * 8));
    pointer.x = lerp(pointer.x, wish.x, 1 - Math.exp(-dt * 5));
    pointer.y = lerp(pointer.y, wish.y, 1 - Math.exp(-dt * 5));
    // The front sheet fills the left part of the canvas; the rest of the row shows behind it.
    const fit = Math.max((high + 3.1 * room) / 2, (wide + 2.4 * room) / 2 / camera.aspect);
    camera.position.set(0.95 * room, close ? 0.25 : -0.12, fit / Math.tan((camera.fov * Math.PI) / 360));
    cards.forEach((item, i) => {
      const d = i - at, back = Math.max(0, d), gone = Math.max(0, -d);
      item.card.visible = item.ready && d < 4 && gone < 1;
      if (d < 4.5 && gone < 2) load(item);
      else if (item.ready && (d > 5 || gone > 2.5)) {
        // Phones have little memory for pictures, so only the near ones are kept.
        item.mesh.material.map.dispose();
        item.ready = item.asked = false;
      }
      item.card.position.set(back * 0.98 * room, back * 0.5 * room + gone * 8.5, -back * 2.3 + gone * 1.6);
      item.card.rotation.set(pointer.y * 0.12 + gone * 0.7, -Math.min(back, 1) * 0.16 + pointer.x * 0.16, gone * 0.06);
      const turning = Math.sin(clamp(gone) * Math.PI);
      item.uniforms.bend.value = gone * 1.3 + Math.sin(clamp(back) * Math.PI) * 0.35;
      item.uniforms.pale.value = clamp(back * 0.2, 0, 0.75);
      const seen = (1 - ramp(gone, 0.7, 0.98)) * (1 - ramp(d, 3, 4));
      item.mesh.material.opacity = seen;
      item.shadow.material.opacity = seen * (1 - turning * 0.6);
      item.mesh.renderOrder = 100 - i * 2;
      item.shadow.renderOrder = 99 - i * 2;
    });
  };
  stage.start();
  return stage;
}
