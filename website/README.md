# Artemis website

The marketing site: one static page, no build step and no dependencies.

```bash
cd website
python3 -m http.server 5300   # http://localhost:5300
```

| File | What it holds |
| --- | --- |
| `index.html` | All copy, links and sections |
| `styles.css` | Signal Blue tokens (same values as `insight/web/src/app/app.css`) and layout |
| `main.js` | The archer scene, the incident replay and the product tour |
| `assets/screens/` | Screenshots of the web app's demo, 1120 by 840 at 2x, saved at 1792 pixels wide |
| `assets/og.jpg` | The picture shown when the link is shared |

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
