import { AmbientLight, DirectionalLight } from "three";
import { archerRelief, studio } from "./look.js";
import { createStage, lerp, still } from "./stage.js";

/** The archer as a relief that turns with the scroll and looks after the pointer. `turn()` runs from 0 to 1. */
export async function createArcher(canvas, turn) {
  const stage = createStage(canvas, { fov: 24, background: "#1f4fd8" });
  const { scene, camera, renderer } = stage;
  scene.environment = studio(renderer);
  scene.environmentIntensity = 0.8;
  const sun = new DirectionalLight("#ffffff", 1.6);
  sun.position.set(-6, 9, 12);
  scene.add(sun, new AmbientLight("#c9d8ff", 0.8));
  const archer = await archerRelief({ width: 9 });
  scene.add(archer);
  const pointer = { x: 0, y: 0 }, wish = { x: 0, y: 0 };
  if (matchMedia("(hover: hover)").matches && !still.matches) addEventListener("pointermove", (e) => { wish.x = e.clientX / innerWidth - 0.5; wish.y = e.clientY / innerHeight - 0.5; }, { passive: true });
  stage.draw = (time, dt) => {
    pointer.x = lerp(pointer.x, wish.x, 1 - Math.exp(-dt * 4));
    pointer.y = lerp(pointer.y, wish.y, 1 - Math.exp(-dt * 4));
    camera.position.set(0, 0, 24 * Math.max(1, 1.15 / camera.aspect));
    archer.rotation.set(pointer.y * 0.3, lerp(-0.75, -0.2, turn()) + pointer.x * 0.5, 0);
    archer.position.y = still.matches ? 0 : Math.sin(time * 0.8) * 0.12;
  };
  stage.start();
  return stage;
}
