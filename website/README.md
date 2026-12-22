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
- `og:image` needs a full address: update it when the site gets its own domain.
- On Vercel, set the project's root directory to `website`. `vercel.json` holds
  the rest.
