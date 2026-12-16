use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

#[derive(Default)]
pub struct TenantStats {
    pub admitted_requests: AtomicU64,
    pub completed_requests: AtomicU64,
    pub rejected_requests: AtomicU64,
    pub rate_limited_requests: AtomicU64,
    pub overloaded_requests: AtomicU64,
    pub canceled_requests: AtomicU64,
    pub timed_out_requests: AtomicU64,
    pub upstream_attempts: AtomicU64,
    pub upstream_retries: AtomicU64,
    pub upstream_failures: AtomicU64,
    pub buffered_bytes: AtomicU64,
    pub buffered_requests: AtomicU64,
    pub worker_alive: AtomicBool,
}

impl TenantStats {
    pub fn snapshot(&self) -> [(&'static str, &'static str, u64); 13] {
        macro_rules! counter {
            ($field:ident) => {
                (
                    concat!("artemis_gateway_", stringify!($field), "_total"),
                    "counter",
                    self.$field.load(Ordering::Relaxed),
                )
            };
        }
        macro_rules! gauge {
            ($field:ident) => {
                (
                    concat!("artemis_gateway_", stringify!($field)),
                    "gauge",
                    self.$field.load(Ordering::Relaxed),
                )
            };
        }
        [
            counter!(admitted_requests),
            counter!(completed_requests),
            counter!(rejected_requests),
            counter!(rate_limited_requests),
            counter!(overloaded_requests),
            counter!(canceled_requests),
            counter!(timed_out_requests),
            counter!(upstream_attempts),
            counter!(upstream_retries),
            counter!(upstream_failures),
            gauge!(buffered_bytes),
            gauge!(buffered_requests),
            (
                "artemis_gateway_worker_alive",
                "gauge",
                u64::from(self.worker_alive.load(Ordering::Relaxed)),
            ),
        ]
    }
}
