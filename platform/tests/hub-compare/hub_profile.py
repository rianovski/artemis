#!/usr/bin/env python3
"""Series templates for the Rust load driver (crates/artemis-load).

Writes hubgen's "small" catalog: every metric name, label key and value the
hub's PromQL corpus uses, with histograms split per `le`. The driver repeats
the templates to the hub's series count.

  python3 -I tests/hub-compare/hub_profile.py [out.json]
"""
import json
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
import hubgen  # noqa: E402


def main():
    out = sys.argv[1] if len(sys.argv) > 1 else os.path.join(HERE, "results", "hub-profile.json")
    templates = [{"labels": labels, "kind": kind, "seed": seed} for labels, kind, seed in hubgen.series("small")]
    os.makedirs(os.path.dirname(os.path.abspath(out)), exist_ok=True)
    with open(out, "w") as f:
        json.dump(templates, f, separators=(",", ":"))
        f.write("\n")
    print(f"{len(templates)} templates -> {out}")


if __name__ == "__main__":
    main()
