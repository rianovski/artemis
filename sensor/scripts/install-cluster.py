#!/usr/bin/env python3
"""Install the Rust Artemis Sensor on every node of a Kubernetes cluster, in one command.

  scripts/install-cluster.py --kubeconfig FILE --cluster NAME [--env dev] [--project NAME] [--beyla] [--dry-run]

It checks the cluster can reach the hub and the registry, issues the cluster's
client certificate, creates the namespace and Secrets, and runs helm. Values
start from deploy/agent-demo-prod.json. Run it again to upgrade. No key
material is printed. --dry-run renders the chart and changes nothing.
"""
import argparse, json, os, re, subprocess, sys, tempfile, time
from pathlib import Path

REPO = Path(__file__).resolve().parents[1]
WORK = Path.home() / 'Documents/Codex/2026-10-08/bro/work'
NS, RELEASE = 'artemis', 'artemis-sensor'
PORT_SETS = [(12345, 12347, 12348, 2112, 12349, 12350), (19345, 19347, 19348, 19112, 19349, 19350),
             (29345, 29347, 29348, 29112, 29349, 29350), (39345, 39347, 39348, 39112, 39349, 39350)]

p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
p.add_argument('--kubeconfig', required=True)
p.add_argument('--cluster', required=True, help='unique name; the Observability workspace is named after it')
p.add_argument('--env', default='dev', help='default env; pods override it with artemis.example.com/env')
p.add_argument('--project', default='', help='default project (the cluster name); pods override it with artemis.example.com/project')
p.add_argument('--beyla', action='store_true', help='also run Beyla; an EDR such as Cortex XDR may kill it')
p.add_argument('--chart', default=str(WORK / 'artemis-charts-0.10.9/artemis-sensor'))
p.add_argument('--ca-dir', default=str(WORK / 'runtime-tls'))
p.add_argument('--state-dir', default=str(WORK / 'agents'))
p.add_argument('--pull-config', default=str(WORK / 'registry-pull.json'))
p.add_argument('--cert-days', type=int, default=90)
p.add_argument('--dry-run', action='store_true')
a = p.parse_args()


def run(*cmd, stdin=None, check=True):
    r = subprocess.run(cmd, input=stdin, text=True, capture_output=True)
    if check and r.returncode:
        sys.exit(f'failed: {" ".join(cmd[:4])}\n{r.stderr[-800:]}')
    return r


def kc(*args, stdin=None, check=True):
    return run('kubectl', '--kubeconfig', a.kubeconfig, '--request-timeout=60s', *args, stdin=stdin, check=check)


def step(text):
    print(f'== {text}', flush=True)


def free_ports(pods):
    used = set()
    for pod in pods:
        if pod['metadata']['namespace'] == NS:
            continue
        for c in pod['spec'].get('containers', []):
            for port in c.get('ports', []):
                if port.get('hostPort'):
                    used.add(port['hostPort'])
                elif pod['spec'].get('hostNetwork'):
                    used.add(port['containerPort'])
    if used & {34317, 34318}:
        print('warning: SDK intake ports 34317/34318 are host ports on some nodes', file=sys.stderr)
    for ports in PORT_SETS:
        if not used & set(ports):
            return dict(zip(['alloy', 'profiler', 'telemetry', 'tetragonMetrics', 'podTags', 'podTagsTelemetry'], ports))
    sys.exit('no free loopback port set')


def curl_image(pods):
    for pod in pods:
        for c in pod['spec'].get('containers', []):
            if c['image'].startswith('curlimages/curl'):
                return c['image']
    return 'curlimages/curl:8.10.1'


def reach(image, domain, ip, registry, registry_ip):
    """What a pod can reach, by name and through the gateway's address. Exits when something is unreachable."""
    probe = (f'c() {{ curl -sk -o /dev/null -m 15 -w "%{{http_code}}" "$@"; }}; '
             f'echo "gw $(c https://{domain}/) gwip $(c --resolve {domain}:443:{ip} https://{domain}/) '
             f'reg $(c https://{registry}/v2/) regip $(c --resolve {registry}:443:{registry_ip} https://{registry}/v2/)"')
    name = f'artemis-preflight-{int(time.time())}'
    kc('-n', NS, 'run', name, '--restart=Never', f'--image={image}', '--command', '--', 'sh', '-c', probe)
    try:
        for _ in range(40):
            phase = kc('-n', NS, 'get', 'pod', name, '-o', 'jsonpath={.status.phase}').stdout
            if phase in ('Succeeded', 'Failed'):
                break
            time.sleep(5)
        else:
            sys.exit(f'preflight pod did not finish (image {image})')
        got = dict(re.findall(r'(\w+) (\d+)', kc('-n', NS, 'logs', name).stdout))
    finally:
        kc('-n', NS, 'delete', 'pod', name, '--now', check=False)
    ok = lambda k: got.get(k, '000') != '000'
    print(f'   hub {"ok" if ok("gw") else "by address" if ok("gwip") else "UNREACHABLE"}, '
          f'registry {"ok" if ok("reg") else "by address" if ok("regip") else "UNREACHABLE"}')
    if not (ok('gw') or ok('gwip')) or not (ok('reg') or ok('regip')):
        sys.exit(f'the cluster cannot reach {domain} or {registry}: open 443 from its nodes, then run this again. Nothing was installed.')
    return not (ok('gw') and ok('reg'))


def certificate():
    state = Path(a.state_dir) / a.cluster
    state.mkdir(parents=True, exist_ok=True)
    os.chmod(state, 0o700)
    ca, key, crt = Path(a.ca_dir), state / 'collector.key', state / 'collector.crt'
    fresh = crt.exists() and run('openssl', 'x509', '-in', str(crt), '-noout', '-checkend', str(30 * 86400), check=False).returncode == 0
    if not fresh:
        with tempfile.TemporaryDirectory() as tmp:
            ext, csr = Path(tmp) / 'ext', Path(tmp) / 'csr'
            ext.write_text('basicConstraints=CA:FALSE\nkeyUsage=digitalSignature,keyEncipherment\nextendedKeyUsage=clientAuth\n')
            run('openssl', 'req', '-new', '-newkey', 'rsa:3072', '-nodes', '-keyout', str(key), '-out', str(csr),
                '-subj', f'/O=Unified PoC/CN=unified-agent-{a.cluster}')
            run('openssl', 'x509', '-req', '-in', str(csr), '-CA', str(ca / 'ca.crt'), '-CAkey', str(ca / 'ca.key'), '-CAcreateserial',
                '-days', str(a.cert_days), '-sha256', '-extfile', str(ext), '-out', str(crt))
        os.chmod(key, 0o600)
        os.chmod(crt, 0o600)
    run('openssl', 'verify', '-CAfile', str(ca / 'ca.crt'), str(crt))
    print('   ' + run('openssl', 'x509', '-in', str(crt), '-noout', '-enddate').stdout.strip())
    secret = kc('-n', NS, 'create', 'secret', 'generic', 'unified-collector-tls', '--dry-run=client', '-o', 'yaml',
                f'--from-file=collector.crt={crt}', f'--from-file=collector.key={key}',
                f'--from-file=trust-bundle.crt={ca / "trust-bundle.crt"}').stdout
    kc('apply', '--server-side', '--force-conflicts', '-f', '-', stdin=secret)  # the trust bundle exceeds the client-side annotation limit
    pull = kc('-n', NS, 'create', 'secret', 'generic', 'unified-registry', '--type=kubernetes.io/dockerconfigjson',
              f'--from-file=.dockerconfigjson={a.pull_config}', '--dry-run=client', '-o', 'yaml').stdout
    kc('apply', '--server-side', '--force-conflicts', '-f', '-', stdin=pull)


for path in (a.chart, a.ca_dir, a.pull_config):
    if not Path(path).exists():
        sys.exit(f'not found: {path}')

step('reading the cluster')
nodes = json.loads(kc('get', 'nodes', '-o', 'json').stdout)['items']
pods = json.loads(kc('get', 'pods', '-A', '-o', 'json').stdout)['items']
print(f'   {len(nodes)} nodes, server {kc("config", "view", "--minify", "-o", "jsonpath={.clusters[0].cluster.server}").stdout}')

values = json.loads((REPO / 'deploy/agent-demo-prod.json').read_text())
agent = values['agent']
agent.update(clusterName=a.cluster, environment=a.env, project=a.project or a.cluster, canaryNode='',
             apmNamespaces='*', logNamespaces='*', ebpfApm=a.beyla, contextPropagation='disabled',
             bootstrapNodeDNS=False, localPorts=free_ports(pods))
gateway = values['gateway']
chart_values = (Path(a.chart) / 'values.yaml').read_text()
registry_ip = re.search(r'registryIP:\s*["\']?([\d.]+)', chart_values)
registry_ip = registry_ip.group(1) if registry_ip else gateway['ip']

with tempfile.TemporaryDirectory() as tmp:
    values_file = Path(tmp) / 'values.json'
    if a.dry_run:
        values_file.write_text(json.dumps(values))
        step('rendering the chart (nothing is changed)')
        out = run('helm', 'template', RELEASE, a.chart, '-n', NS, '-f', str(values_file)).stdout
        kinds = re.findall(r'^kind: (\w+)', out, re.M)
        print(f'   {len(kinds)} objects, {kinds.count("DaemonSet")} DaemonSet, ports {agent["localPorts"]}')
        print(f'   image {agent["rust"]["image"]}')
        print(f'   env {a.env}, project {agent["project"]}, Beyla {"on" if a.beyla else "off"}, logs from all namespaces')
        sys.exit(0)

    step('creating the namespace')
    kc('apply', '-f', '-', stdin=kc('create', 'namespace', NS, '--dry-run=client', '-o', 'yaml').stdout)
    step('checking the hub and registry from inside the cluster')
    agent['bootstrapNodeDNS'] = reach(curl_image(pods), gateway['domain'], gateway['ip'], 'registry.example.com', registry_ip)
    step('certificate and Secrets')
    certificate()
    values_file.write_text(json.dumps(values))
    step(f'helm upgrade --install on all {len(nodes)} nodes (up to 20 minutes)')
    r = run('helm', 'upgrade', '--install', RELEASE, a.chart, '-n', NS, '--kubeconfig', a.kubeconfig, '-f', str(values_file),
            '--wait', '--timeout', '20m', check=False)

print(kc('-n', NS, 'get', 'ds', check=False).stdout)
if r.returncode:
    sys.exit(f'helm failed: {r.stderr[-800:]}\nInspect with: kubectl -n {NS} get pods -o wide\nRemove with: helm uninstall {RELEASE} -n {NS}')
print(f'done: workspace {a.cluster}/{agent["project"]} appears in Observability by itself; grant it to a team on the Akses tab.')
