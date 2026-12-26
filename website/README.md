# Artemis website

The marketing site: one page, plain HTML, CSS and JavaScript, with seven
Three.js scenes. Vite and `three` come from `insight/web`.

```bash
cd insight/web
npm ci
npm run dev:site   # http://localhost:5300
```

| File | What it holds |
| --- | --- |
| `index.html` | All copy, links and sections |
| `styles.css` | Signal Blue tokens (same values as `insight/web/src/app/app.css`) and layout |
| `main.js` | Ties scrolling to the incident, loads the 3D scenes, runs the product tour |
| `incident.js` | The sample incident: errors per minute, and what Artemis says at each minute |
| `city.js` | The 3D service city of the opening and the incident |
| `estate.js` | The 3D hosts, hub and web app in "It runs where your systems run" |
| `trail.js` | The example break-in of the security section, from a cloud web app to a database on site. Its steps are the list in `index.html` |
| `gallery.js` | The product screens as 3D sheets, turned by scrolling |
| `cable.js` | The connection and its two key exchanges, above the protection table |
| `weight.js` | Memory as piles of blocks, one for each MiB. Its numbers are in `main.js` and in the table of `index.html`, both from `platform/benchmarks/results` |
| `archer.js` | The archer as a relief, at the end of the page |
| `look.js` | Shared looks: studio light, building windows, the archer made from `archer.svg` |
| `stage.js` | Shared by all scenes: size, frame loop, labels |
| `public/assets/city-*.webp` | Pictures of the city, shown when WebGL is missing |
| `public/assets/screens/` | Screenshots of the web app's demo, 1120 by 840 at 2x, saved at 1792 pixels wide. The `wide-` ones are 1280 by 900 at 2x, saved at 1600 |
| `public/assets/og.jpg` | The picture shown when the link is shared |

- Scrolling is the clock of the incident. The time slider and the product
  tabs scroll the page, so there is one source for what is shown.
- With reduced motion, nothing moves by itself: a frame is drawn per scroll.
- After changing the opening shot of the city, take the `city-*.webp` pictures again.
- The security section names only rules that exist: `SiemRules` and
  `siemBuiltinRules` in `insight/api/internal/observability/artemis`. Update its
  counts (61 rules, 25 checks, 75 monitor templates) when those change.
- The buyer contact is the first button in the `#contact` section of `index.html`.
- Everything the page shows about the sample incident is made up. The third
  party that fails is called `card-api`, so no real company is named.
- `og:image`, `og:url` and the canonical link name artemis-insight.vercel.app:
  update them if the site gets its own domain.

## Where it is served

The site and the demo share one Vercel project, `artemis-insight`: this folder
at `/`, and the web app's demo at `/demo`. `npm run build:site` in
`insight/web` builds both into `insight/web/dist`, and
`insight/web/vercel.json` holds the routes. The demo's older addresses, such as
`/observability`, redirect to `/demo`. The demo buttons lead nowhere when only
this folder is served.
