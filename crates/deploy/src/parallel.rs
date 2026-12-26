//! Work on several hosts at once.

use std::sync::{Mutex, PoisonError};

/// How many hosts are talked to at once. By default sshd starts to drop logins when more than ten are
/// under way, which matters for a bastion in front of the hosts.
pub const HOSTS: usize = 8;

/// Runs `work` on every item, up to `workers` at a time, and returns the results in the items'
/// order.
pub fn map<T: Send, R: Send>(
    items: Vec<T>,
    workers: usize,
    work: impl Fn(T) -> R + Sync,
) -> Vec<R> {
    let workers = workers.clamp(1, items.len().max(1));
    let queue = Mutex::new(items.into_iter().enumerate());
    let worker = || {
        let mut done = Vec::new();
        loop {
            let next = queue.lock().unwrap_or_else(PoisonError::into_inner).next();
            let Some((index, item)) = next else {
                return done;
            };
            done.push((index, work(item)));
        }
    };
    let mut done: Vec<(usize, R)> = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..workers).map(|_| scope.spawn(worker)).collect();
        threads
            .into_iter()
            .flat_map(|thread| {
                thread
                    .join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
            })
            .collect()
    });
    done.sort_by_key(|(index, _)| *index);
    done.into_iter().map(|(_, result)| result).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_order_whatever_finishes_first() {
        let slow_first = |item: u64| {
            std::thread::sleep(std::time::Duration::from_millis(20 - 5 * item));
            item * 10
        };
        assert_eq!(map(vec![0, 1, 2, 3], 4, slow_first), [0, 10, 20, 30]);
        assert_eq!(map(vec![0, 1, 2, 3], 1, slow_first), [0, 10, 20, 30]);
        assert_eq!(map(Vec::new(), 4, slow_first), [0_u64; 0]);
    }
}
