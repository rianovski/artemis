import { Color, NeutralToneMapping, PerspectiveCamera, Scene, Vector3, WebGLRenderer } from "three";

export const still = matchMedia("(prefers-reduced-motion: reduce)");
export const clamp = (x, a = 0, b = 1) => Math.min(b, Math.max(a, x));
export const lerp = (a, b, t) => a + (b - a) * t;
/** 0 before `a`, 1 after `b`, eased between them. */
export const ramp = (x, a, b) => { const t = clamp((x - a) / (b - a)); return t * t * (3 - 2 * t); };

/** A canvas that draws only while it is on screen, and lowers its resolution when frames are slow. */
export function createStage(canvas, { fov, background, shadows = false }) {
  const renderer = new WebGLRenderer({ canvas, antialias: true, powerPreference: "high-performance" });
  renderer.toneMapping = NeutralToneMapping;
  renderer.shadowMap.enabled = shadows;
  renderer.shadowMap.autoUpdate = false;
  const scene = new Scene();
  scene.background = new Color(background);
  const camera = new PerspectiveCamera(fov, 1, 1, 220);
  const stage = { renderer, scene, camera, width: 1, height: 1, draw: () => {} };

  let ratio = Math.min(devicePixelRatio, 2);
  const resize = () => {
    stage.width = canvas.clientWidth || 1;
    stage.height = canvas.clientHeight || 1;
    renderer.setPixelRatio(ratio);
    renderer.setSize(stage.width, stage.height, false);
    camera.aspect = stage.width / stage.height;
    camera.updateProjectionMatrix();
  };

  let visible = false, frame = 0, last = 0, slow = 0;
  const tick = (now) => {
    frame = 0;
    const gap = now - last;
    last = now;
    if (gap > 26 && gap < 200) slow += 1; else slow = Math.max(0, slow - 1);
    if (slow > 40 && ratio > 1) { ratio = Math.max(1, ratio - 0.5); slow = 0; resize(); }
    stage.draw(now / 1000, Math.min(gap, 50) / 1000);
    renderer.render(scene, camera);
    // With reduced motion nothing moves by itself: scrolling asks for each frame.
    if (visible && !still.matches) frame = requestAnimationFrame(tick);
  };
  stage.wake = () => { if (visible && !frame) frame = requestAnimationFrame(tick); };
  stage.start = () => {
    new ResizeObserver(() => { resize(); stage.wake(); }).observe(canvas);
    new IntersectionObserver(([entry]) => { visible = entry.isIntersecting; stage.wake(); }).observe(canvas);
    resize();
  };
  return stage;
}

const point = new Vector3();
/** Puts an HTML label over a point of the scene. */
export function pinLabel(stage, label, position) {
  point.copy(position).project(stage.camera);
  label.style.transform = `translate(-50%, -100%) translate(${((point.x + 1) / 2) * stage.width}px, ${((1 - point.y) / 2) * stage.height}px)`;
}
