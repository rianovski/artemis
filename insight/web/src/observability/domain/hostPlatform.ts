// Where a host runs and what it runs, read from what the agent already sends:
// the node name says the cloud (EC2, GCE and AKS name their nodes their own
// way) and the kernel release says the distribution.

export type HostCloud = "aws" | "azure" | "gcp" | "onprem";

export interface HostPlatform {
  cloud: HostCloud; cloudLabel: string; os: string; region?: string;
  /** The node pool when the name carries it (AKS: aks-<pool>-<id>-vmss<n>). */
  pool?: string;
  /** The name without the cloud's internal domain, which the region already says. */
  shortName: string;
}

const CLOUD_LABEL: Record<HostCloud, string> = { aws: "AWS EC2", azure: "Azure", gcp: "Google Cloud", onprem: "On-premises" };

/** The host's cloud, region when the name carries it, and a readable OS name. */
export function hostPlatform(node: string, kernel: string): HostPlatform {
  const name = node.toLowerCase(), k = kernel.toLowerCase();
  let cloud: HostCloud = "onprem";
  let region: string | undefined;
  const ec2 = /^ip-[\d-]+\.([a-z]{2}-[a-z]+-\d)\.compute\.internal$/.exec(name);
  if (ec2 || name.endsWith(".ec2.internal") || /-aws$/.test(k) || k.includes("amzn")) {
    cloud = "aws";
    region = ec2?.[1] ?? (name.endsWith(".ec2.internal") ? "us-east-1" : undefined);
  } else if (/^aks-/.test(name) || /-azure$/.test(k)) cloud = "azure";
  else if (/^gke-/.test(name) || /\.c\.[a-z0-9-]+\.internal$/.test(name) || /-gcp$/.test(k) || /-gke$/.test(k)) cloud = "gcp";
  const shortName = /\.(compute|ec2)\.internal$|\.c\.[a-z0-9-]+\.internal$/.test(name) ? node.slice(0, node.indexOf(".")) : node;
  const pool = /^aks-([a-z0-9]+)-\d+-vmss[0-9a-z]+$/.exec(name)?.[1];
  return { cloud, cloudLabel: CLOUD_LABEL[cloud], os: osOf(k), region, ...(pool ? { pool } : {}), shortName };
}

function osOf(k: string): string {
  // A Windows host reports its release ("Windows Server 2019 Datacenter 10.0.17763") where Linux has a kernel.
  if (k.includes("windows")) {
    const server = /windows server (\d{4}(?: r2)?)/.exec(k);
    return server ? `Windows Server ${server[1].toUpperCase()}` : "Windows";
  }
  const amzn = /amzn(\d+)/.exec(k);
  if (amzn) return `Amazon Linux ${amzn[1] === "2" ? "2" : amzn[1]}`;
  const azl = /\.azl(\d+)/.exec(k);
  if (azl) return `Azure Linux ${azl[1]}`;
  if (/\.cm(\d+)/.test(k)) return `CBL-Mariner ${/\.cm(\d+)/.exec(k)![1]}`;
  const el = /\.el(\d+)/.exec(k);
  if (el) return `RHEL ${el[1]}`;
  if (/-(generic|aws|azure|gcp|gke|lowlatency)$/.test(k) || k.includes("ubuntu")) return "Ubuntu";
  if (k.includes("cos")) return "Container-Optimized OS";
  if (k.includes("talos")) return "Talos";
  if (k.includes("microsoft-standard")) return "WSL";
  return k ? "Linux" : "";
}

/** A host name short enough for a tile's note: an AKS node as "pool/instance" (aks-digifedev-33555777-vmss000002 → digifedev/2). */
export function briefHost(node: string): string {
  const aks = /^aks-([a-z0-9]+)-\d+-vmss([0-9a-z]+)$/i.exec(node);
  if (aks) return `${aks[1]}/${aks[2].replace(/^0+(?=.)/, "")}`;
  return hostPlatform(node, "").shortName;
}
