# Log service calibration

The first setup stopped before measurement because the runtime and builder came from two separate builds and failed the binary SHA-256 check. A shared Bake invocation produced a matching hash. The second setup used the old service image for a direct case smoke. Artemis passed at eight streams. Loki's image specified UID 10001 without a GID and failed the explicit UID/GID assertion. The runner now passes the UID and GID on startup.

The third setup verified paired cases at 8 and 256 streams with 25 measured queries per case. Both services passed. The final run used the source-matched Artemis runtime image, five repeats and 250 measured queries per case. Calibration timings were excluded.
