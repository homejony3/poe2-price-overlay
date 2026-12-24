use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const DESYNC_PAD: Duration = Duration::from_secs(2);

#[derive(Debug, Clone)]
pub struct RateRule {
    pub max_hits: usize,
    pub window: Duration,
    pub penalty: Duration,
}

#[derive(Debug)]
struct InnerState {
    rules: Vec<RateRule>,
    hits: Vec<VecDeque<Instant>>,
    /// External server-reported hit counts mapped to the earliest time we should assume expiry.
    blocked_until: Option<Instant>,
}

/// Sliding-window rate limiter matching Path of Exile trade API rate-limit headers.
#[derive(Debug)]
pub struct RateLimiter {
    name: &'static str,
    inner: Mutex<InnerState>,
}

impl RateLimiter {
    pub fn search_default() -> Self {
        Self::new(
            "search",
            vec![
                RateRule {
                    max_hits: 5,
                    window: Duration::from_secs(10),
                    penalty: Duration::from_secs(60),
                },
                RateRule {
                    max_hits: 15,
                    window: Duration::from_secs(60),
                    penalty: Duration::from_secs(300),
                },
                RateRule {
                    max_hits: 30,
                    window: Duration::from_secs(300),
                    penalty: Duration::from_secs(1800),
                },
            ],
        )
    }

    pub fn fetch_default() -> Self {
        Self::new(
            "fetch",
            vec![
                RateRule {
                    max_hits: 12,
                    window: Duration::from_secs(4),
                    penalty: Duration::from_secs(10),
                },
                RateRule {
                    max_hits: 16,
                    window: Duration::from_secs(12),
                    penalty: Duration::from_secs(300),
                },
                RateRule {
                    max_hits: 50,
                    window: Duration::from_secs(300),
                    penalty: Duration::from_secs(300),
                },
            ],
        )
    }

    pub fn new(name: &'static str, rules: Vec<RateRule>) -> Self {
        let n = rules.len();
        Self {
            name,
            inner: Mutex::new(InnerState {
                rules,
                hits: vec![VecDeque::new(); n],
                blocked_until: None,
            }),
        }
    }

    pub fn name(&self) -> &'static str {
        self.name
    }

    /// Computes how long a caller must wait right now without reserving a slot.
    pub fn current_wait(&self) -> Option<Duration> {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        let wait = compute_wait(&mut st, now);
        if wait.is_zero() {
            None
        } else {
            Some(wait)
        }
    }

    /// Blocks asynchronously until a request slot is available, then reserves it.
    pub async fn acquire(&self) {
        loop {
            let wait = {
                let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                let now = Instant::now();
                let w = compute_wait(&mut st, now);
                if w.is_zero() {
                    for dq in &mut st.hits {
                        dq.push_back(now);
                    }
                    return;
                }
                w
            };
            tokio::time::sleep(wait.min(Duration::from_secs(30))).await;
        }
    }

    /// Acquires a slot immediately, waits briefly if `< max_stall`, or fails fast with retry seconds.
    pub async fn acquire_or_fail_fast(&self, max_stall: Duration) -> Result<(), u64> {
        for attempt in 0..2 {
            let wait = {
                let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                let now = Instant::now();
                let w = compute_wait(&mut st, now);
                if w.is_zero() {
                    for dq in &mut st.hits {
                        dq.push_back(now);
                    }
                    return Ok(());
                }
                w
            };
            if wait >= max_stall || attempt == 1 {
                return Err(wait.as_secs().max(1));
            }
            tokio::time::sleep(wait).await;
        }
        Err(1)
    }

    /// Updates rules and local state from `X-Rate-Limit-Ip` and `X-Rate-Limit-Ip-State` headers.
    pub fn update_from_headers(&self, limit_hdr: Option<&str>, state_hdr: Option<&str>) {
        let Some(limit_str) = limit_hdr else {
            return;
        };
        let parsed_rules = parse_rules(limit_str);
        if parsed_rules.is_empty() {
            return;
        }

        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();

        let state_tuples = state_hdr.map(parse_state).unwrap_or_default();
        let mut new_hits = Vec::with_capacity(parsed_rules.len());
        let mut max_penalty_until = st.blocked_until;

        for (idx, rule) in parsed_rules.iter().enumerate() {
            let mut dq = st
                .hits
                .get(idx)
                .cloned()
                .unwrap_or_default();
            prune_deque(&mut dq, now, rule.window);

            if let Some(&(server_hits, _server_window, active_penalty_secs)) = state_tuples.get(idx) {
                if active_penalty_secs > 0 {
                    let until = now + Duration::from_secs(active_penalty_secs + 1);
                    max_penalty_until = Some(max_penalty_until.map_or(until, |p| p.max(until)));
                }
                // If the server counts more hits than our local deque (e.g. from another process or restart),
                // pad the deque so we stay safely within the limit.
                while dq.len() < server_hits {
                    dq.push_front(now);
                }
            }

            new_hits.push(dq);
        }

        st.rules = parsed_rules;
        st.hits = new_hits;
        st.blocked_until = max_penalty_until;
    }

    /// Marks this policy blocked for `retry_after_secs` (typically on HTTP 429).
    pub fn mark_rate_limited(&self, retry_after_secs: u64) {
        let secs = retry_after_secs.max(1);
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let until = Instant::now() + Duration::from_secs(secs);
        st.blocked_until = Some(st.blocked_until.map_or(until, |p| p.max(until)));
    }
}

fn prune_deque(dq: &mut VecDeque<Instant>, now: Instant, window: Duration) {
    while let Some(&front) = dq.front() {
        if now.duration_since(front) >= window {
            dq.pop_front();
        } else {
            break;
        }
    }
}

fn compute_wait(st: &mut InnerState, now: Instant) -> Duration {
    let mut max_wait = Duration::ZERO;

    if let Some(until) = st.blocked_until {
        if until > now {
            max_wait = max_wait.max(until.duration_since(now));
        } else {
            st.blocked_until = None;
        }
    }

    for (rule, dq) in st.rules.iter().zip(st.hits.iter_mut()) {
        prune_deque(dq, now, rule.window);
        // Keep 1 spare slot as safety margin when max_hits > 1.
        let effective_max = if rule.max_hits > 1 {
            rule.max_hits - 1
        } else {
            1
        };
        if dq.len() >= effective_max {
            let need_pop = dq.len() - effective_max + 1;
            if let Some(&release_at) = dq.get(need_pop - 1) {
                let elapsed = now.duration_since(release_at);
                if elapsed < rule.window {
                    let w = (rule.window - elapsed) + Duration::from_millis(250);
                    max_wait = max_wait.max(w);
                }
            }
        }
    }

    max_wait
}

/// Parses e.g. `"5:10:60,15:60:300,30:300:1800"` -> Vec<RateRule>.
pub fn parse_rules(header: &str) -> Vec<RateRule> {
    let mut out = Vec::new();
    for part in header.split(',') {
        let nums: Vec<u64> = part
            .trim()
            .split(':')
            .filter_map(|s| s.trim().parse::<u64>().ok())
            .collect();
        if nums.len() >= 3 && nums[0] > 0 && nums[1] > 0 {
            out.push(RateRule {
                max_hits: nums[0] as usize,
                window: Duration::from_secs(nums[1]) + DESYNC_PAD,
                penalty: Duration::from_secs(nums[2]),
            });
        }
    }
    out
}

/// Parses e.g. `"2:10:0,2:60:0,58:21600:0"` -> Vec<(hits, window_secs, active_penalty_secs)>.
pub fn parse_state(header: &str) -> Vec<(usize, u64, u64)> {
    let mut out = Vec::new();
    for part in header.split(',') {
        let nums: Vec<u64> = part
            .trim()
            .split(':')
            .filter_map(|s| s.trim().parse::<u64>().ok())
            .collect();
        if nums.len() >= 3 {
            out.push((nums[0] as usize, nums[1], nums[2]));
        }
    }
    out
}
