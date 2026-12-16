use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

#[derive(Default)]
pub struct Stats {
    pub accepted_samples: AtomicU64,
    pub filtered_samples: AtomicU64,
    pub aggregated_samples: AtomicU64,
    pub exported_samples: AtomicU64,
    pub dropped_samples: AtomicU64,
    pub rejected_requests: AtomicU64,
    pub overloaded_requests: AtomicU64,
    pub cardinality_rejected_requests: AtomicU64,
    pub export_attempts: AtomicU64,
    pub export_retries: AtomicU64,
    pub export_failures: AtomicU64,
    pub scrape_failures: AtomicU64,
    pub spool_failures: AtomicU64,
    pub recovered_samples: AtomicU64,
    pub buffered_bytes: AtomicU64,
    pub buffered_samples: AtomicU64,
    pub active_series: AtomicU64,
    pub series_bytes: AtomicU64,
    pub export_healthy: AtomicBool,
}

impl Stats {
    pub fn render(&self) -> String {
        let mut output = String::new();
        macro_rules! emit {
            ($field:ident, $kind:literal) => {
                let suffix = if $kind == "counter" { "_total" } else { "" };
                output.push_str(&format!(
                    "# TYPE artemis_{}{} {}\nartemis_{}{} {}\n",
                    stringify!($field),
                    suffix,
                    $kind,
                    stringify!($field),
                    suffix,
                    self.$field.load(Ordering::Relaxed)
                ));
            };
        }
        emit!(accepted_samples, "counter");
        emit!(filtered_samples, "counter");
        emit!(aggregated_samples, "counter");
        emit!(exported_samples, "counter");
        emit!(dropped_samples, "counter");
        emit!(rejected_requests, "counter");
        emit!(overloaded_requests, "counter");
        emit!(cardinality_rejected_requests, "counter");
        emit!(export_attempts, "counter");
        emit!(export_retries, "counter");
        emit!(export_failures, "counter");
        emit!(scrape_failures, "counter");
        emit!(spool_failures, "counter");
        emit!(recovered_samples, "counter");
        emit!(buffered_bytes, "gauge");
        emit!(buffered_samples, "gauge");
        emit!(active_series, "gauge");
        emit!(series_bytes, "gauge");
        output.push_str(&format!(
            "# TYPE artemis_export_healthy gauge\nartemis_export_healthy {}\n",
            u8::from(self.export_healthy.load(Ordering::Relaxed))
        ));
        output
    }
}
