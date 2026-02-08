use std::time::Duration;
use tonic::{Code, Status};

/// Configures retry behavior for RPC calls.
#[derive(Debug, Clone)]
pub struct RetryPolicy {
    pub max_attempts: u32,
    pub initial_backoff: Duration,
    pub max_backoff: Duration,
    pub backoff_multiplier: f64,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_attempts: 3,
            initial_backoff: Duration::from_secs(1),
            max_backoff: Duration::from_secs(30),
            backoff_multiplier: 2.0,
        }
    }
}

impl RetryPolicy {
    /// Create a policy with exponential backoff starting at `initial_backoff`.
    pub fn exponential(max_attempts: u32, initial_backoff: Duration) -> Self {
        Self {
            max_attempts,
            initial_backoff,
            ..Self::default()
        }
    }

    /// No retries -- fail immediately on the first error.
    pub fn no_retry() -> Self {
        Self {
            max_attempts: 1,
            ..Self::default()
        }
    }

    /// Returns true if the gRPC status code is worth retrying.
    pub fn is_retryable(status: &Status) -> bool {
        matches!(
            status.code(),
            Code::Unavailable
                | Code::DeadlineExceeded
                | Code::Internal
                | Code::ResourceExhausted
        )
    }

    /// Compute the backoff duration for the given attempt (0-indexed).
    /// Includes simple jitter: actual delay is 50%-100% of the computed value.
    pub fn delay_for_attempt(&self, attempt: u32) -> Duration {
        let base = self
            .initial_backoff
            .mul_f64(self.backoff_multiplier.powi(attempt as i32));
        let capped = base.min(self.max_backoff);
        // Deterministic jitter: scale to 75% of the computed delay so that
        // the value stays predictable in tests while still spreading retries.
        // In production a true random jitter source would be better, but this
        // avoids pulling in the `rand` crate.
        let jitter_factor = 0.75 + 0.25 * ((attempt as f64 * 0.618).fract());
        capped.mul_f64(jitter_factor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_values() {
        let p = RetryPolicy::default();
        assert_eq!(p.max_attempts, 3);
        assert_eq!(p.initial_backoff, Duration::from_secs(1));
        assert_eq!(p.max_backoff, Duration::from_secs(30));
        assert!((p.backoff_multiplier - 2.0).abs() < f64::EPSILON);
    }

    #[test]
    fn no_retry_has_one_attempt() {
        let p = RetryPolicy::no_retry();
        assert_eq!(p.max_attempts, 1);
    }

    #[test]
    fn exponential_custom() {
        let p = RetryPolicy::exponential(5, Duration::from_millis(200));
        assert_eq!(p.max_attempts, 5);
        assert_eq!(p.initial_backoff, Duration::from_millis(200));
    }

    #[test]
    fn backoff_increases_exponentially() {
        let p = RetryPolicy {
            max_attempts: 5,
            initial_backoff: Duration::from_secs(1),
            max_backoff: Duration::from_secs(30),
            backoff_multiplier: 2.0,
        };

        let d0 = p.delay_for_attempt(0);
        let d1 = p.delay_for_attempt(1);
        let d2 = p.delay_for_attempt(2);

        // Each successive delay should be roughly double the previous
        // (within jitter tolerance).
        assert!(d1 > d0, "d1={:?} should be > d0={:?}", d1, d0);
        assert!(d2 > d1, "d2={:?} should be > d1={:?}", d2, d1);
    }

    #[test]
    fn backoff_capped_at_max() {
        let p = RetryPolicy {
            max_attempts: 10,
            initial_backoff: Duration::from_secs(10),
            max_backoff: Duration::from_secs(30),
            backoff_multiplier: 10.0,
        };

        let d = p.delay_for_attempt(5);
        assert!(
            d <= Duration::from_secs(30),
            "delay {:?} should not exceed max_backoff",
            d
        );
    }

    #[test]
    fn retryable_status_codes() {
        assert!(RetryPolicy::is_retryable(&Status::unavailable("oops")));
        assert!(RetryPolicy::is_retryable(&Status::deadline_exceeded(
            "timeout"
        )));
        assert!(RetryPolicy::is_retryable(&Status::internal("crash")));
        assert!(RetryPolicy::is_retryable(&Status::resource_exhausted(
            "full"
        )));
    }

    #[test]
    fn non_retryable_status_codes() {
        assert!(!RetryPolicy::is_retryable(&Status::not_found("gone")));
        assert!(!RetryPolicy::is_retryable(&Status::invalid_argument(
            "bad"
        )));
        assert!(!RetryPolicy::is_retryable(&Status::permission_denied(
            "no"
        )));
        assert!(!RetryPolicy::is_retryable(&Status::unauthenticated(
            "who"
        )));
    }
}
