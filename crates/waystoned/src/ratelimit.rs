//! Pre-authentication rate limiting and connection caps for `/ws`.
//!
//! Protects the public signaling listener against:
//!
//! * **Token / signature brute-force**: tracks failed `PairRequest`, `Auth`,
//!   malformed pre-auth frames, and auth timeouts per source IP within a
//!   sliding window, temporarily banning offending IPs (`429 Too Many Requests`
//!   before WebSocket upgrade, and immediate disconnect for an open socket).
//! * **Slow-loris / FD exhaustion**: caps concurrent unauthenticated WebSocket
//!   handshakes both per IP and globally.
//! * **Memory exhaustion**: bounds the number of tracked IP records by evicting
//!   expired and least-recently-active entries.

use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tracing::warn;

/// Policy parameters for [`RateLimiter`].
#[derive(Debug, Clone, Copy)]
pub struct RateLimitConfig {
    /// Sliding window for counting pre-auth failures per IP.
    pub failure_window: Duration,
    /// Number of failures within `failure_window` that triggers a temporary ban.
    pub max_failures: usize,
    /// Duration an offending IP is blocked after hitting `max_failures`.
    pub ban_duration: Duration,
    /// Maximum concurrent unauthenticated `/ws` sockets per IP.
    pub max_pending_per_ip: usize,
    /// Maximum concurrent unauthenticated `/ws` sockets across all IPs.
    pub max_pending_total: usize,
    /// Upper bound on tracked IP entries to keep memory bounded.
    pub max_tracked_ips: usize,
}

impl Default for RateLimitConfig {
    fn default() -> Self {
        Self {
            failure_window: Duration::from_secs(60),
            max_failures: 10,
            ban_duration: Duration::from_secs(300),
            max_pending_per_ip: 8,
            max_pending_total: 128,
            max_tracked_ips: 8192,
        }
    }
}

/// Why a new `/ws` connection was refused before upgrade.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RejectReason {
    /// The source IP is temporarily banned due to repeated auth/pair failures.
    Banned { retry_after_secs: u64 },
    /// Too many concurrent unauthenticated handshakes (per-IP or global).
    TooManyPending,
}

#[derive(Default)]
struct IpState {
    failures: VecDeque<Instant>,
    banned_until: Option<Instant>,
    pending: usize,
    last_seen: Option<Instant>,
}

struct Inner {
    config: RateLimitConfig,
    ips: HashMap<IpAddr, IpState>,
    pending_total: usize,
}

/// Shared per-IP pre-auth rate limiter and pending-socket gate.
#[derive(Clone)]
pub struct RateLimiter {
    inner: Arc<Mutex<Inner>>,
}

impl Default for RateLimiter {
    fn default() -> Self {
        Self::new(RateLimitConfig::default())
    }
}

impl RateLimiter {
    pub fn new(config: RateLimitConfig) -> Self {
        Self {
            inner: Arc::new(Mutex::new(Inner {
                config,
                ips: HashMap::new(),
                pending_total: 0,
            })),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Attempts to reserve an unauthenticated handshake slot for `ip`.
    ///
    /// Returns a [`PendingGuard`] that automatically releases the slot when the
    /// socket authenticates (via [`PendingGuard::mark_authenticated`]) or drops.
    pub fn try_acquire_pending(&self, ip: IpAddr) -> Result<PendingGuard, RejectReason> {
        let now = Instant::now();
        let mut inner = self.lock();

        if let Some(state) = inner.ips.get(&ip) {
            if let Some(until) = state.banned_until {
                if until > now {
                    let retry_after_secs = until.saturating_duration_since(now).as_secs().max(1);
                    return Err(RejectReason::Banned { retry_after_secs });
                }
            }
            if state.pending >= inner.config.max_pending_per_ip {
                return Err(RejectReason::TooManyPending);
            }
        }

        if inner.pending_total >= inner.config.max_pending_total {
            return Err(RejectReason::TooManyPending);
        }

        inner.maybe_evict(now);
        let state = inner.ips.entry(ip).or_default();
        if state.banned_until.is_some_and(|until| until <= now) {
            state.banned_until = None;
        }
        state.pending += 1;
        state.last_seen = Some(now);
        inner.pending_total += 1;

        Ok(PendingGuard {
            limiter: self.clone(),
            ip,
            released: false,
        })
    }

    /// Records a pre-auth failure for `ip`.
    ///
    /// Returns `true` if `ip` is now banned (so an open socket can be closed
    /// immediately instead of allowing further attempts on the same connection).
    pub fn record_failure(&self, ip: IpAddr) -> bool {
        let now = Instant::now();
        let mut inner = self.lock();
        let window = inner.config.failure_window;
        let max_failures = inner.config.max_failures;
        let ban_duration = inner.config.ban_duration;

        inner.maybe_evict(now);
        let state = inner.ips.entry(ip).or_default();
        state.last_seen = Some(now);
        while state
            .failures
            .front()
            .is_some_and(|ts| now.saturating_duration_since(*ts) > window)
        {
            state.failures.pop_front();
        }
        state.failures.push_back(now);
        if state.failures.len() >= max_failures {
            state.failures.clear();
            state.banned_until = Some(now + ban_duration);
            warn!(
                "temporarily banning {ip} for {}s after {max_failures} failed handshakes",
                ban_duration.as_secs()
            );
            return true;
        }
        state.banned_until.is_some_and(|until| until > now)
    }

    /// True if `ip` is currently banned.
    pub fn is_banned(&self, ip: IpAddr) -> bool {
        let now = Instant::now();
        let inner = self.lock();
        inner
            .ips
            .get(&ip)
            .and_then(|state| state.banned_until)
            .is_some_and(|until| until > now)
    }

    fn release_pending(&self, ip: IpAddr, clear_failures: bool) {
        let mut inner = self.lock();
        inner.pending_total = inner.pending_total.saturating_sub(1);
        if let Some(state) = inner.ips.get_mut(&ip) {
            state.pending = state.pending.saturating_sub(1);
            if clear_failures {
                state.failures.clear();
            }
            if state.pending == 0
                && state.failures.is_empty()
                && state
                    .banned_until
                    .is_none_or(|until| until <= Instant::now())
            {
                inner.ips.remove(&ip);
            }
        }
    }
}

impl Inner {
    fn maybe_evict(&mut self, now: Instant) {
        if self.ips.len() < self.config.max_tracked_ips {
            return;
        }
        let window = self.config.failure_window;
        // First pass: drop idle entries whose failures and bans expired.
        self.ips.retain(|_, state| {
            let banned = state.banned_until.is_some_and(|until| until > now);
            let recent_fail = state
                .failures
                .back()
                .is_some_and(|ts| now.saturating_duration_since(*ts) <= window);
            state.pending > 0 || banned || recent_fail
        });
        // Second pass: if still at capacity, evict the oldest non-pending entry.
        if self.ips.len() >= self.config.max_tracked_ips {
            if let Some(oldest) = self
                .ips
                .iter()
                .filter(|(_, state)| state.pending == 0)
                .min_by_key(|(_, state)| state.last_seen)
                .map(|(ip, _)| *ip)
            {
                self.ips.remove(&oldest);
            }
        }
    }
}

/// RAII token holding one unauthenticated handshake slot.
pub struct PendingGuard {
    limiter: RateLimiter,
    ip: IpAddr,
    released: bool,
}

impl PendingGuard {
    /// Releases the pending slot and clears prior failure history for this IP.
    pub fn mark_authenticated(mut self) {
        if !self.released {
            self.released = true;
            self.limiter.release_pending(self.ip, true);
        }
    }
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        if !self.released {
            self.released = true;
            self.limiter.release_pending(self.ip, false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    fn ip(last: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(10, 0, 0, last))
    }

    #[test]
    fn bans_after_repeated_failures_and_clears_on_success() {
        let limiter = RateLimiter::new(RateLimitConfig {
            max_failures: 3,
            ban_duration: Duration::from_secs(60),
            ..RateLimitConfig::default()
        });

        let a = ip(1);
        assert!(!limiter.record_failure(a));
        assert!(!limiter.record_failure(a));
        // A successful auth clears the failure streak.
        let guard = limiter.try_acquire_pending(a).unwrap();
        guard.mark_authenticated();
        assert!(!limiter.record_failure(a));
        assert!(!limiter.record_failure(a));
        assert!(limiter.record_failure(a));
        assert!(limiter.is_banned(a));
        assert!(matches!(
            limiter.try_acquire_pending(a),
            Err(RejectReason::Banned { .. })
        ));
        // Other IPs are unaffected.
        assert!(limiter.try_acquire_pending(ip(2)).is_ok());
    }

    #[test]
    fn enforces_per_ip_and_global_pending_caps() {
        let limiter = RateLimiter::new(RateLimitConfig {
            max_pending_per_ip: 2,
            max_pending_total: 3,
            ..RateLimitConfig::default()
        });

        let g1 = limiter.try_acquire_pending(ip(1)).unwrap();
        let g2 = limiter.try_acquire_pending(ip(1)).unwrap();
        assert!(matches!(
            limiter.try_acquire_pending(ip(1)),
            Err(RejectReason::TooManyPending)
        ));

        let g3 = limiter.try_acquire_pending(ip(2)).unwrap();
        // Global cap (3) reached.
        assert!(matches!(
            limiter.try_acquire_pending(ip(3)),
            Err(RejectReason::TooManyPending)
        ));

        // Dropping or authenticating frees a slot.
        drop(g1);
        let _g4 = limiter.try_acquire_pending(ip(3)).unwrap();
        g2.mark_authenticated();
        drop(g3);
        assert!(limiter.try_acquire_pending(ip(1)).is_ok());
    }
}
