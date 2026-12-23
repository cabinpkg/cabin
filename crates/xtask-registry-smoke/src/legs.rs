//! The run's checks, split by the surface each covers and sequenced by
//! the crate's `run`.

use std::time::Duration;

pub mod admission;
pub mod anonymous;
pub mod blobs;
pub mod claims;
pub mod download_logs;
pub mod finale;
pub mod notifications;
pub mod publish;
pub mod revisions;
pub mod session;
pub mod signin;
pub mod verifier_dispatch;

/// D1 and the Worker must see the same UTC day from the first fixture
/// insert through the last daily limit check. Allow five minutes.
fn avoid_utc_midnight() -> anyhow::Result<()> {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?;
    if let Some(wait) = allowance_delay(now.as_secs()) {
        crate::step("waiting for UTC midnight before checking daily limits");
        std::thread::sleep(wait);
    }
    Ok(())
}

fn allowance_delay(now: u64) -> Option<Duration> {
    let until = 86_400 - now % 86_400;
    (until <= 5 * 60).then_some(Duration::from_secs(until + 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_allowance_checks_wait_only_at_the_end_of_the_day() {
        let midnight = 2 * 86_400;
        assert_eq!(allowance_delay(midnight - 301), None);
        assert_eq!(
            allowance_delay(midnight - 300),
            Some(Duration::from_secs(301))
        );
        assert_eq!(allowance_delay(midnight - 1), Some(Duration::from_secs(2)));
        assert_eq!(allowance_delay(midnight), None);
    }
}
