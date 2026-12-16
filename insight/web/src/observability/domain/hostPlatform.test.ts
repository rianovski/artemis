import assert from "node:assert/strict";
import { briefHost, hostPlatform } from "./hostPlatform.ts";

assert.deepEqual(hostPlatform("ip-172-28-144-213.ap-southeast-1.compute.internal", "6.12.103-129.197.amzn2023.x86_64"),
  { cloud: "aws", cloudLabel: "AWS EC2", os: "Amazon Linux 2023", region: "ap-southeast-1", shortName: "ip-172-28-144-213" });
assert.equal(hostPlatform("ip-10-0-0-1.ec2.internal", "5.10.0-1.amzn2.x86_64").region, "us-east-1");
assert.equal(hostPlatform("ip-10-0-0-1.ec2.internal", "5.10.0-1.amzn2.x86_64").os, "Amazon Linux 2");
assert.deepEqual(hostPlatform("aks-system-12345678-vmss000000", "5.15.0-1068-azure"), { cloud: "azure", cloudLabel: "Azure", os: "Ubuntu", region: undefined, pool: "system", shortName: "aks-system-12345678-vmss000000" });
assert.deepEqual(hostPlatform("aks-digisvcdev-17883957-vmss000001", "6.6.130.1-3.azl3"), { cloud: "azure", cloudLabel: "Azure", os: "Azure Linux 3", region: undefined, pool: "digisvcdev", shortName: "aks-digisvcdev-17883957-vmss000001" });
assert.equal(hostPlatform("aks-pool1-1-vmss000000", "5.15.173.1-2.cm2").os, "CBL-Mariner 2");
assert.equal(hostPlatform("ip-10-0-0-1.ec2.internal", "").pool, undefined, "no pool where the name has none");
assert.equal(hostPlatform("gke-prod-pool-1-abcd", "6.1.85+").cloud, "gcp");
assert.equal(hostPlatform("worker-1.c.my-project.internal", "6.1.85+").cloud, "gcp");
assert.deepEqual(hostPlatform("node-itcmd", "5.14.0-427.13.1.el9_4.x86_64"), { cloud: "onprem", cloudLabel: "On-premises", os: "RHEL 9", region: undefined, shortName: "node-itcmd" });
assert.equal(hostPlatform("node-1", "6.8.0-45-generic").os, "Ubuntu");
assert.equal(hostPlatform("node-1", "").os, "", "no kernel, no guess");
assert.equal(hostPlatform("node-1", "6.6.1").os, "Linux");
assert.equal(hostPlatform("worker-1.c.my-project.internal", "").shortName, "worker-1");
assert.equal(hostPlatform("db.corp.example.com", "").shortName, "db.corp.example.com", "a name of one's own stays whole");

assert.equal(briefHost("aks-digifedev-33555777-vmss000000"), "digifedev/0");
assert.equal(briefHost("aks-digisvcstg-41204901-vmss00000a"), "digisvcstg/a");
assert.equal(briefHost("ip-10-0-1-2.ap-southeast-1.compute.internal"), "ip-10-0-1-2");
assert.equal(briefHost("worker-1"), "worker-1");

{ // a Windows host names its release, not Linux
  assert.equal(hostPlatform("TLP-IIS-01", "Windows Server 2019 Datacenter 10.0.17763").os, "Windows Server 2019");
  assert.equal(hostPlatform("TLP-IIS-01", "Windows 10.0.20348").os, "Windows");
}
