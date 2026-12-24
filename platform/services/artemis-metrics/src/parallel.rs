//! Splits work over many series across a few threads.

/// Threads one query uses at once: enough to cut a dashboard's wait, few
/// enough that one query does not take a large node from the others.
const MAX_WORKERS: usize = 4;

fn workers() -> usize {
    static AVAILABLE: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    // Follows the affinity mask and the cgroup's CPU quota.
    *AVAILABLE.get_or_init(|| {
        std::thread::available_parallelism()
            .map_or(1, std::num::NonZero::get)
            .min(MAX_WORKERS)
    })
}

/// Runs `work` over `0..items` cut into consecutive ranges, on as many
/// threads as `cost` is worth (one per `grain` of it), and returns the
/// results in range order. One thread's worth runs on the caller's.
pub(crate) fn ranges<T: Send>(
    items: usize,
    cost: usize,
    grain: usize,
    work: impl Fn(std::ops::Range<usize>) -> T + Sync,
) -> Vec<T> {
    let threads = (cost / grain.max(1)).clamp(1, workers()).min(items.max(1));
    if threads == 1 {
        return vec![work(0..items)];
    }
    let bound = |index: usize| items * index / threads;
    std::thread::scope(|scope| {
        let work = &work;
        let others: Vec<_> = (1..threads)
            .map(|index| scope.spawn(move || work(bound(index)..bound(index + 1))))
            .collect();
        let mut results = vec![work(0..bound(1))];
        for other in others {
            match other.join() {
                Ok(result) => results.push(result),
                Err(panic) => std::panic::resume_unwind(panic),
            }
        }
        results
    })
}

/// Maps `items` with `work` on as many threads as `cost` is worth, as
/// [`ranges`] does, and returns the results in order.
pub(crate) fn map<T: Send, U: Send>(
    items: Vec<T>,
    cost: usize,
    grain: usize,
    work: impl Fn(T) -> U + Sync,
) -> Vec<U> {
    let threads = (cost / grain.max(1)).clamp(1, workers());
    if threads == 1 || items.len() < threads {
        return items.into_iter().map(work).collect();
    }
    let count = items.len();
    let mut rest = items.into_iter();
    let parts: Vec<std::sync::Mutex<Vec<T>>> = (0..threads)
        .map(|index| {
            let size = count * (index + 1) / threads - count * index / threads;
            std::sync::Mutex::new(rest.by_ref().take(size).collect())
        })
        .collect();
    ranges(threads, cost, grain, |range| {
        let mut results = Vec::with_capacity(range.len() * count.div_ceil(threads));
        for index in range {
            let part = parts[index]
                .lock()
                .map(|mut part| std::mem::take(&mut *part))
                .unwrap_or_default();
            results.extend(part.into_iter().map(&work));
        }
        results
    })
    .into_iter()
    .flatten()
    .collect()
}

#[cfg(test)]
mod tests {
    use super::{map, ranges};

    #[test]
    fn map_keeps_every_item_in_order() {
        for items in [0, 1, 3, 5, 1_001] {
            for cost in [0, 1_000_000] {
                let mapped = map((0..items).collect(), cost, 10, |item: usize| item * 2);
                assert_eq!(mapped, (0..items).map(|item| item * 2).collect::<Vec<_>>());
            }
        }
    }

    #[test]
    fn ranges_cover_every_item_once_in_order() {
        for items in [0, 1, 2, 3, 7, 1_000] {
            for cost in [0, 10, 1_000_000] {
                let seen: Vec<usize> = ranges(items, cost, 10, |range| range.collect::<Vec<_>>())
                    .into_iter()
                    .flatten()
                    .collect();
                assert_eq!(seen, (0..items).collect::<Vec<_>>());
            }
        }
    }
}
