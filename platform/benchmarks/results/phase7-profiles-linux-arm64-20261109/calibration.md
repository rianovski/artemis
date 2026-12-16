# Profile service calibration

The initial Pyroscope v1 calibration started in a network namespace with loopback alone. The version, scheduler and frontend modules expected addresses from a configured ring or a nonloopback interface. The fixture now assigns explicit loopback addresses to the internal components. Another calibration revealed that Pyroscope returned a gzip-compressed empty protobuf for a gzip push. The driver now decodes the advertised response encoding after measuring the HTTP round trip.

The final calibration passed both engines at 32 and 2,048 measured profiles with 16 queries per case. It verified the Pyroscope flush marker and exact recovered leaves and values after SIGKILL. The paired benchmark used five repetitions and excluded all calibration timings.
