import { build } from 'esbuild';
import { createHash } from 'node:crypto';
import { mkdir, readFile, writeFile } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';

const root = new URL('../', import.meta.url);
const result = await build({ entryPoints: [fileURLToPath(new URL('src/player-frame.ts', root))], bundle: true, write: false,
  format: 'iife', platform: 'browser', minify: true, legalComments: 'inline', target: 'es2022' });
const script = result.outputFiles[0].text.replace(/<\/script/gi, '<\\/script');
const digest = createHash('sha256').update(script).digest('base64');
const csp = `default-src 'none'; script-src 'sha256-${digest}'; style-src 'unsafe-inline'; frame-src 'self'; connect-src 'none'; img-src 'none'; font-src 'none'; media-src 'none'; object-src 'none'; base-uri 'none'; form-action 'none'`;
const style = (await readFile(new URL('node_modules/rrweb/dist/style.css', root), 'utf8')).replace(/<\/style/gi, '<\\/style');
const html = `<!doctype html><html><head><meta charset="utf-8"><meta http-equiv="Content-Security-Policy" content="${csp}"><meta name="referrer" content="no-referrer"><title>Artemis session replay</title><style>html,body{margin:0;height:100%;overflow:auto}#replay{position:relative}${style}</style></head><body><main id="replay"></main><script>${script}</script></body></html>`;
await mkdir(new URL('dist/player/', root), { recursive: true });
await writeFile(new URL('dist/player/frame.html', root), html);
await writeFile(new URL('dist/player/headers.json', root), JSON.stringify({ 'Content-Security-Policy': csp, 'Referrer-Policy': 'no-referrer',
  'X-Content-Type-Options': 'nosniff', 'Cache-Control': 'no-store', 'Permissions-Policy': 'camera=(), microphone=(), geolocation=()' }, null, 2) + '\n');
console.log(`Built isolated replay frame: ${Buffer.byteLength(html)} bytes`);
