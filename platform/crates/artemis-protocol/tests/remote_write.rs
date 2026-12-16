use artemis_protocol::remote_write::{
    self, Label, MetricMetadata, RemoteWriteError, Sample, TimeSeries, WriteRequest,
};
use proptest::prelude::*;
use prost::Message;

fn request(value: f64, timestamp: i64) -> WriteRequest {
    WriteRequest {
        timeseries: vec![TimeSeries {
            labels: vec![Label {
                name: "__name__".into(),
                value: "counter_total".into(),
            }],
            samples: vec![Sample {
                value: Some(value),
                timestamp,
            }],
            ..Default::default()
        }],
        metadata: vec![MetricMetadata {
            r#type: 1,
            metric_family_name: "counter_total".into(),
            help: "fixture counter".into(),
            unit: "1".into(),
        }],
    }
}

#[test]
fn standard_field_numbers_metadata_and_unsupported_records_survive_decode() {
    let mut original = request(7.5, 1_700_000_000_123);
    original.timeseries[0].exemplars.push(vec![8, 1]);
    original.timeseries[0].histograms.push(vec![8, 2]);
    let encoded = remote_write::encode(&original).unwrap();
    let decoded = remote_write::decode(&encoded, 4096).unwrap();
    assert_eq!(decoded, original);
    let raw = snap::raw::Decoder::new().decompress_vec(&encoded).unwrap();
    assert_eq!(raw[0], 0x0a); // repeated TimeSeries field 1, length-delimited
    assert!(
        WriteRequest::decode(raw.as_slice()).unwrap().metadata[0]
            .help
            .contains("fixture")
    );
}

#[test]
fn negative_zero_staleness_nan_and_infinities_are_not_canonicalized_away() {
    for bits in [
        (-0.0_f64).to_bits(),
        f64::INFINITY.to_bits(),
        f64::NEG_INFINITY.to_bits(),
        0x7ff0000000000002,
        0x7ff8000000000001,
    ] {
        let encoded = remote_write::encode(&request(f64::from_bits(bits), -1)).unwrap();
        let decoded = remote_write::decode(&encoded, 4096).unwrap();
        assert_eq!(
            decoded.timeseries[0].samples[0].value.unwrap().to_bits(),
            bits
        );
        assert_eq!(decoded.timeseries[0].samples[0].timestamp, -1);
    }
    let sample = Sample::decode(&b""[..]).unwrap();
    assert_eq!(sample.value.unwrap_or(0.0).to_bits(), 0.0_f64.to_bits());
}

#[test]
fn decoded_size_is_checked_before_allocation_and_stream_frames_are_rejected() {
    let encoded = snap::raw::Encoder::new()
        .compress_vec(&vec![0; 4097])
        .unwrap();
    assert_eq!(
        remote_write::decode(&encoded, 4096),
        Err(RemoteWriteError::TooLarge)
    );
    assert!(remote_write::decode(b"not snappy", 4096).is_err());
    let mut framed = snap::write::FrameEncoder::new(Vec::new());
    std::io::Write::write_all(&mut framed, &request(1.0, 1).encode_to_vec()).unwrap();
    assert!(remote_write::decode(&framed.into_inner().unwrap(), 4096).is_err());
    let bad = snap::raw::Encoder::new().compress_vec(&[255]).unwrap();
    assert_eq!(
        remote_write::decode(&bad, 4096),
        Err(RemoteWriteError::Protobuf)
    );
}

proptest! {
    #[test]
    fn all_f64_bit_patterns_and_i64_timestamps_roundtrip(bits in any::<u64>(),timestamp in any::<i64>()) {
        let encoded=remote_write::encode(&request(f64::from_bits(bits),timestamp)).unwrap();
        let decoded=remote_write::decode(&encoded,4096).unwrap();
        prop_assert_eq!(decoded.timeseries[0].samples[0].value.unwrap().to_bits(),bits);
        prop_assert_eq!(decoded.timeseries[0].samples[0].timestamp,timestamp);
    }
}
