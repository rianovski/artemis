# Upstream provenance

Generated pod and configuration definitions derive from the Pixie repository
(https://github.com/pixie-io/pixie) and Kubescape operator chart
(https://github.com/kubescape/helm-charts). Patches modify the exact revisions in
`upstream-lock.json`, including Kubescape operator, kubevuln and prometheus-exporter sources.
These projects use Apache-2.0 licensing. Their copyright and license notices
must be retained in redistributed source and images. Base images and JavaScript
dependencies carry their own license notices; the Cloud UI build retains the
upstream image assets and notices except files explicitly replaced by the bundle.

The scheduler and build relay source in this chart use Apache-2.0 licensing.

The optional Tetragon agent module is imported from the Cilium Tetragon Helm
chart at the version recorded in `module-lock.json`. The optional CPU profiler
uses Grafana Alloy and Grafana Pyroscope images. Redistributors must retain the
upstream notices and licenses of those image and chart artifacts; this chart's
Apache-2.0 license does not replace their separate license terms.

The kube-state-metrics container derives from the official Kubernetes project
at the version and unchanged upstream image digest in `module-lock.json`.
Its Apache-2.0 copyright and license notices remain in the mirrored image.
