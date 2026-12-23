# The key of an agent's certificate

An agent proves which cluster it is with the certificate it enrolled for: in
TLS to the hub, and by signing what it sends Artemis Insight. The key is ECDSA
P-256 by default. From agent 0.23 it can be ML-DSA-65 (FIPS 204), which a
quantum computer cannot forge.

This is not urgent the way encryption is. Recorded traffic can be decrypted
later, but a signature can only be forged once such a computer exists. Turn it
on when every part below is ready.

## What must be ready

| Part | Needs |
| --- | --- |
| Hub TLS edge | Verifies ML-DSA client certificates: nginx with OpenSSL 3.5 or newer, and TLS 1.3 |
| Enrollment CA | An ML-DSA root and issuing certificate. A P-256 CA works too, but then the chain is only as strong as P-256 |
| Artemis Insight | `ARTEMIS_ENROLL_ML_DSA=on` |
| Agent | 0.23 or newer |
| Alloy, where it runs | 1.22 or newer, as it presents the same certificate; the chart and the VM modules bring 1.22.1 (tested with 1.22.1; 1.20.1 cannot read the key and does not start) |

The edge keeps accepting P-256 agents if its client CA file holds the old CA as
well as the new one, so clusters can move one at a time.

## Turning it on

1. Prepare the edge and the CA, then set `ARTEMIS_ENROLL_ML_DSA=on` in Artemis
   Insight. Nothing changes for agents already enrolled.
2. Create an enrollment token for the cluster on the Observability Agents tab.
3. Install or upgrade with that token and `enroll.identity=ml-dsa-65`. Outside
   Kubernetes, set `ARTEMIS_IDENTITY=ml-dsa-65` for `artemis-sensor enroll`.

A new token is needed because a renewal keeps the key it renews. Without one the
agent says so and keeps its certificate. If Artemis Insight does not allow
ML-DSA it refuses before the token is spent.

Database passwords stay readable: `collector.key` keeps the P-256 and ML-KEM
keys they were sealed to ([dbm/managed.md](dbm/managed.md)).

## Going back

Enroll again with a new token and `p256`. Do this before going back to an agent
older than 0.23: it cannot read an ML-DSA key. Turning the switch off only stops
new ML-DSA enrollments; clusters that have such a certificate keep renewing it.
