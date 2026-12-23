import {
  BackSide, BoxGeometry, Color, ExtrudeGeometry, Group, Mesh, MeshBasicMaterial, MeshStandardMaterial, PMREMGenerator, Scene, SRGBColorSpace,
} from "three";
import { SVGLoader } from "three/examples/jsm/loaders/SVGLoader.js";

/** Soft studio light with bright panels, so that smooth surfaces have something to reflect. */
export function studio(renderer, { sky = "#9db8ff", strength = 5 } = {}) {
  const room = new Scene();
  const add = (color, power, size, at) => {
    const mesh = new Mesh(new BoxGeometry(...size), new MeshBasicMaterial({ color: new Color(color).multiplyScalar(power), side: BackSide }));
    mesh.position.set(...at);
    room.add(mesh);
  };
  add(sky, 0.7, [60, 40, 60], [0, 0, 0]);
  add("#ffffff", strength, [26, 0.5, 14], [-4, 17, 4]);
  add("#ffffff", strength * 0.8, [0.5, 16, 10], [-26, 5, 6]);
  add("#dfe8ff", strength * 0.6, [14, 10, 0.5], [12, 6, -26]);
  const maker = new PMREMGenerator(renderer);
  const texture = maker.fromScene(room, 0.03).texture;
  maker.dispose();
  return texture;
}

/**
 * Draws a window grid on the sides of whatever uses the material, in world
 * units, so no texture is stretched. The grid fades where it would flicker.
 */
export function windows(material, { width, height, base = 0, lit, share, frame = 0.14 }) {
  material.onBeforeCompile = (shader) => {
    shader.uniforms.litColor = { value: new Color(lit) };
    shader.vertexShader = shader.vertexShader
      .replace("#include <common>", "#include <common>\nvarying vec3 vSpot; varying vec3 vSide;")
      .replace("#include <begin_vertex>", `#include <begin_vertex>
        vec4 spot = vec4(position, 1.0);
        #ifdef USE_INSTANCING
          spot = instanceMatrix * spot;
        #endif
        vSpot = (modelMatrix * spot).xyz;
        vSide = normal;`);
    shader.fragmentShader = shader.fragmentShader
      .replace("#include <common>", `#include <common>
        varying vec3 vSpot; varying vec3 vSide; uniform vec3 litColor;
        float chance(vec2 p) { return fract(sin(dot(p, vec2(12.9898, 78.233))) * 43758.5453); }`)
      .replace("#include <emissivemap_fragment>", `#include <emissivemap_fragment>
        float upright = step(abs(vSide.y), 0.3);
        bool alongZ = abs(vSide.x) > abs(vSide.z);
        vec2 grid = vec2(alongZ ? vSpot.z : vSpot.x, vSpot.y - ${base.toFixed(3)}) / vec2(${width.toFixed(3)}, ${height.toFixed(3)});
        vec2 cell = floor(grid) + (alongZ ? 57.0 : 0.0);
        vec2 near = abs(fract(grid) - 0.5), soft = fwidth(grid) * 0.75;
        vec2 inside = 1.0 - smoothstep(vec2(${(0.5 - frame).toFixed(3)}) - soft, vec2(${(0.5 - frame).toFixed(3)}) + soft, near);
        float pane = inside.x * inside.y * upright * (1.0 - smoothstep(0.35, 0.8, max(soft.x, soft.y)));
        float on = step(${(1 - share).toFixed(3)}, chance(cell)) * (0.45 + 0.55 * chance(cell + 3.7));
        diffuseColor.rgb = mix(diffuseColor.rgb, diffuseColor.rgb * 0.62, pane);
        roughnessFactor = mix(roughnessFactor, 0.12, pane);
        totalEmissiveRadiance += litColor * pane * on;`);
  };
  return material;
}

/** The archer drawing as a relief: every shape of the SVG keeps its outline and tone, and gets a thickness. */
export async function archerRelief({ width, depth = 26 }) {
  const { paths } = await new SVGLoader().loadAsync("/assets/archer.svg");
  const relief = new Group(), drawing = new Group();
  paths.forEach((path, i) => {
    const material = new MeshStandardMaterial({ color: new Color().setStyle(path.userData.style.fill, SRGBColorSpace), roughness: 0.38, emissive: new Color().setStyle(path.userData.style.fill, SRGBColorSpace).multiplyScalar(0.32), metalness: 0.05, envMapIntensity: 0.35 });
    for (const shape of path.toShapes()) {
      const geometry = new ExtrudeGeometry(shape, { depth: depth + i * 1.2, bevelEnabled: false, curveSegments: 3 });
      drawing.add(new Mesh(geometry, material));
    }
  });
  const flip = new Group();
  flip.scale.set(width / 1760, -width / 1760, width / 1760);
  drawing.position.set(-880, -780, -depth / 2);
  flip.add(drawing);
  relief.add(flip);
  return relief;
}
