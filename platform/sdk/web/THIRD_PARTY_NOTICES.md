# Third-party notices

The numeric CLS window and INP candidate aggregation in `src/performance.ts` adapt algorithms from GoogleChrome/web-vitals 6.2.3, Copyright 2022–2026 Google LLC, licensed under Apache-2.0. The full license is included in `THIRD_PARTY_LICENSE_web-vitals.txt`.

Artemis changes the retained representation to numbers, adds explicit disposal of observers/listeners and distinguishes missing measurements from numeric zero. This is an independent collector, not the unmodified web-vitals runtime. The upstream package is pinned as a development comparison fixture. Its higher-level support for soft-navigation metrics is not yet reproduced by the initial collector.

References: [upstream source and license](https://github.com/GoogleChrome/web-vitals), [Web Vitals definitions](https://web.dev/articles/vitals).
