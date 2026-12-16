// What a container runs, read from its image name, so the pod list can show a
// technology mark the way a host shows its cloud. Unknown images stay plain.

export interface ImageTech { key: string; label: string }

// Checked in order against the image's repository name (registry dropped).
const TECH: Array<[RegExp, string, string]> = [
  [/postgres|postgis|timescale/, "postgresql", "PostgreSQL"],
  [/(^|\/)redis|valkey|keydb/, "redis", "Redis"],
  [/rabbitmq/, "rabbitmq", "RabbitMQ"],
  [/kafka|redpanda/, "kafka", "Kafka"],
  [/zookeeper/, "zookeeper", "ZooKeeper"],
  [/(^|\/)solr/, "solr", "Solr"],
  [/elasticsearch|opensearch/, "elasticsearch", "Search engine"],
  [/mysql|mariadb|percona/, "mysql", "MySQL"],
  [/mongo/, "mongodb", "MongoDB"],
  [/temporal/, "temporal", "Temporal"],
  [/nginx|openresty/, "nginx", "NGINX"],
  [/envoy|contour|gateway-fabric/, "envoy", "Proxy"],
  [/traefik|haproxy|caddy/, "proxy", "Proxy"],
  [/prometheus|grafana|loki|tempo|alloy|otel|opentelemetry/, "telemetry", "Telemetry"],
  [/temurin|openjdk|jdk|jre|java|corretto|spring|tomcat|wildfly/, "java", "Java"],
  [/(^|\/)node(:|$)|nodejs|next|nest/, "node", "Node.js"],
  [/python|django|flask|fastapi|uvicorn/, "python", "Python"],
  [/golang|(^|\/)go(:|$)|distroless\/static/, "go", "Go"],
  [/php|laravel|wordpress/, "php", "PHP"],
  [/dotnet|aspnet|mcr\.microsoft\.com/, "dotnet", ".NET"],
  [/busybox|alpine|ubuntu|debian|curl/, "shell", "Base image"],
];

/** The image without its registry or digest ("temporalio/server:1.24"). */
export function imageShort(image: string): string {
  const parts = image.split("@")[0].split("/");
  const rest = parts.length > 1 && /[.:]/.test(parts[0]) ? parts.slice(1) : parts;
  return rest.join("/") || image;
}

/** The technology an image runs, or null when its name does not say. */
export function imageTech(image: string): ImageTech | null {
  const parts = image.toLowerCase().split("@")[0].split("/");
  // A first part with a dot or port is a registry, not part of the name.
  const repo = (parts.length > 1 && /[.:]/.test(parts[0]) ? parts.slice(1) : parts).join("/");
  for (const [pattern, key, label] of TECH) if (pattern.test(repo)) return { key, label };
  return null;
}

// Images that ride along a workload rather than say what it is.
const SIDECAR = new Set(["envoy", "proxy", "telemetry", "shell"]);

/** The technology a pod is grouped under: a main technology, else "own" (the team's own image), else a sidecar's, else "none". */
export function podTech(images: string[] | undefined): string {
  if (!images?.length) return "none";
  const techs = images.map(imageTech);
  const main = techs.find((t) => t && !SIDECAR.has(t.key));
  if (main) return main.key;
  if (techs.some((t) => !t)) return "own";
  return techs[0]!.key;
}

export interface TechCount { key: string; label: string; count: number }

/** Pods per technology, most first; "own" and "none" last. */
export function techCounts(pods: Array<{ images?: string[] }>): TechCount[] {
  const counts = new Map<string, TechCount>();
  for (const pod of pods) {
    const key = podTech(pod.images);
    const label = key === "own" ? "Own images" : key === "none" ? "No image" : (pod.images ?? []).map(imageTech).find((t) => t?.key === key)?.label ?? key;
    const entry = counts.get(key) ?? { key, label, count: 0 };
    entry.count++;
    counts.set(key, entry);
  }
  const rank = (k: string) => (k === "none" ? 2 : k === "own" ? 1 : 0);
  return [...counts.values()].sort((a, b) => rank(a.key) - rank(b.key) || b.count - a.count || a.label.localeCompare(b.label));
}

// Process names (the kernel's comm, up to 15 characters) to a technology.
const PROCESS_TECH: Array<[RegExp, string, string]> = [
  [/^java$/, "java", "Java"], [/^(node|nodejs|npm|next-server)$/, "node", "Node.js"], [/^python\d*(\.\d+)?$|^(gunicorn|uvicorn|celery)$/, "python", "Python"],
  [/^(postgres|postmaster)$/, "postgresql", "PostgreSQL"], [/^redis-(server|sentinel)$/, "redis", "Redis"], [/^(beam\.smp|rabbitmq.*)$/, "rabbitmq", "RabbitMQ"],
  [/^nginx$/, "nginx", "NGINX"], [/^(envoy|haproxy|traefik|caddy)$/, "proxy", "Proxy"], [/^(mysqld|mariadbd)$/, "mysql", "MySQL"], [/^mongod$/, "mongodb", "MongoDB"],
  [/^(php-fpm.*|php)$/, "php", "PHP"], [/^dotnet$/, "dotnet", ".NET"], [/^(kubelet|kube-proxy)$/, "kubernetes", "Kubernetes"],
  [/^(containerd.*|dockerd|runc|crio)$/, "container", "Container runtime"], [/^(temporal-server|temporal)$/, "temporal", "Temporal"],
];

/** The technology a process runs, from its name, or null. */
export function processTech(name: string): ImageTech | null {
  const n = name.toLowerCase();
  for (const [pattern, key, label] of PROCESS_TECH) if (pattern.test(n)) return { key, label };
  return null;
}

/** Processes per technology, most first, the unrecognised ones last as "other". */
export function processTechCounts(processes: Array<{ name: string }>): TechCount[] {
  const counts = new Map<string, TechCount>();
  for (const p of processes) {
    const tech = processTech(p.name);
    const key = tech?.key ?? "other";
    const entry = counts.get(key) ?? { key, label: tech?.label ?? "Other", count: 0 };
    entry.count++;
    counts.set(key, entry);
  }
  return [...counts.values()].sort((a, b) => Number(a.key === "other") - Number(b.key === "other") || b.count - a.count || a.label.localeCompare(b.label));
}
