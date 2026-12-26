use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const DESYNC_PAD: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RateLimiterSnapshot {
    pub rules: Vec<(usize, u64, u64)>,
    pub hits_ms: Vec<Vec<u64>>,
    pub blocked_until_ms: Option<u64>,
    pub hard_429_until_ms: Option<u64>,
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn effective_max(rule: &RateRule) -> usize {
    if rule.max_hits >= 4 {
        rule.max_hits - 1
    } else {
        rule.max_hits.max(1)
    }
}

#[derive(Debug, Clone)]
pub struct RateRule {
    pub max_hits: usize,
    pub window: Duration,
    pub penalty: Duration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RateLimitStatus {
    Ready {
        spare_tokens: usize,
        max_tokens: usize,
    },
    Throttled {
        wait_secs: u64,
    },
    RateLimited {
        retry_after_secs: u64,
    },
}

#[derive(Debug)]
struct InnerState {
    rules: Vec<RateRule>,
    hits: Vec<VecDeque<Instant>>,
    /// Soft lock / server penalty lock (blocks requests).
    blocked_until: Option<Instant>,
    /// Tracks explicit HTTP 429 or active server penalty for UI telemetry.
    hard_429_until: Option<Instant>,
}

/// Sliding-window rate limiter matching Path of Exile trade API rate-limit headers.
#[derive(Debug)]
pub struct RateLimiter {
    name: &'static str,
    inner: Mutex<InnerState>,
}

impl RateLimiter {
    /// Conservative cold-start rule (like Exiled Exchange 2) until GGG headers arrive.
    pub fn search_default() -> Self {
        Self::new(
            "search",
            vec![RateRule {
                max_hits: 1,
                window: Duration::from_secs(5) + DESYNC_PAD,
                penalty: Duration::from_secs(60),
            }],
        )
    }

    /// Conservative cold-start rule (like Exiled Exchange 2) until GGG headers arrive.
    pub fn fetch_default() -> Self {
        Self::new(
            "fetch",
            vec![RateRule {
                max_hits: 1,
                window: Duration::from_secs(4) + DESYNC_PAD,
                penalty: Duration::from_secs(10),
            }],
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
                hard_429_until: None,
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

    /// Simulates acquiring `count` tokens across all rules without reserving them.
    /// Returns `Err(secs)` if hard HTTP 429 locked, else `Ok(wait_duration)`.
    pub fn estimate_wait(&self, count: usize) -> Result<Duration, u64> {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        if let Some(until) = st.hard_429_until {
            if until > now {
                return Err(until.duration_since(now).as_secs().max(1));
            } else {
                st.hard_429_until = None;
            }
        }
        let mut max_wait = compute_wait(&mut st, now);
        if count > 0 {
            for (rule, dq) in st.rules.iter().zip(st.hits.iter()) {
                let eff_max = effective_max(rule);
                if dq.len() + count > eff_max {
                    let need_expire = (dq.len() + count) - eff_max;
                    if let Some(&ts) = dq.get(need_expire.saturating_sub(1)) {
                        let exp = ts + rule.window;
                        if exp > now {
                            max_wait = max_wait.max(exp.duration_since(now));
                        }
                    }
                }
            }
        }
        Ok(max_wait)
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

    /// Acquires a slot immediately, waits up to `max_stall` for soft local pacing,
    /// or fails fast immediately on an active HTTP 429 / server penalty lock.
    pub async fn acquire_or_fail_fast(&self, max_stall: Duration) -> Result<(), u64> {
        let deadline = Instant::now() + max_stall;
        loop {
            let wait = {
                let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                let now = Instant::now();
                if let Some(until) = st.hard_429_until {
                    if until > now {
                        return Err(until.duration_since(now).as_secs().max(1));
                    } else {
                        st.hard_429_until = None;
                    }
                }
                let w = compute_wait(&mut st, now);
                if w.is_zero() {
                    for dq in &mut st.hits {
                        dq.push_back(now);
                    }
                    return Ok(());
                }
                if now + w > deadline {
                    return Err(w.as_secs().max(1));
                }
                w
            };
            tokio::time::sleep(wait).await;
        }
    }

    /// Returns remaining safe tokens across the tightest active window (0 if locked/throttled).
    pub fn spare_tokens(&self) -> usize {
        match self.status() {
            RateLimitStatus::Ready { spare_tokens, .. } => spare_tokens,
            _ => 0,
        }
    }

    /// Returns telemetry status distinguishing Ready, soft Throttled, and hard HTTP 429 RateLimited.
    pub fn status(&self) -> RateLimitStatus {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        if let Some(until) = st.hard_429_until {
            if until > now {
                return RateLimitStatus::RateLimited {
                    retry_after_secs: until.duration_since(now).as_secs().max(1),
                };
            } else {
                st.hard_429_until = None;
            }
        }
        let wait = compute_wait(&mut st, now);
        if !wait.is_zero() {
            return RateLimitStatus::Throttled {
                wait_secs: wait.as_secs().max(1),
            };
        }
        let mut min_spare = usize::MAX;
        let mut tightest_max = 1usize;
        for (rule, dq) in st.rules.iter().zip(st.hits.iter()) {
            let eff_max = effective_max(rule);
            let spare = eff_max.saturating_sub(dq.len());
            if spare < min_spare {
                min_spare = spare;
                tightest_max = eff_max;
            }
        }
        RateLimitStatus::Ready {
            spare_tokens: if min_spare == usize::MAX {
                1
            } else {
                min_spare
            },
            max_tokens: tightest_max,
        }
    }

    /// Updates rules and local state from `X-Rate-Limit-Ip` and `X-Rate-Limit-Ip-State` headers.
    pub fn update_from_headers(&self, limit_hdr: Option<&str>, state_hdr: Option<&str>) {
        if let Some(limit_str) = limit_hdr {
            self.update_from_rule_headers(&[(limit_str, state_hdr)]);
        }
    }

    /// Updates rules and local state from paired `(limit_header, optional_state_header)` per rule
    /// (e.g. `Ip` + `Account`) so indices never drift when a rule omits its `-State` header.
    pub fn update_from_rule_headers(&self, pairs: &[(&str, Option<&str>)]) {
        let mut parsed_rules = Vec::new();
        let mut paired_states: Vec<Option<(usize, u64, u64)>> = Vec::new();

        for &(limit_str, state_opt) in pairs {
            let rules = parse_rules(limit_str);
            if rules.is_empty() {
                continue;
            }
            let state_tuples = state_opt.map(parse_state).unwrap_or_default();
            for (idx, rule) in rules.into_iter().enumerate() {
                paired_states.push(state_tuples.get(idx).copied());
                parsed_rules.push(rule);
            }
        }
        if parsed_rules.is_empty() {
            return;
        }

        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();

        let mut new_hits = Vec::with_capacity(parsed_rules.len());
        let mut used = vec![false; st.rules.len()];
        let mut max_penalty_until = st.blocked_until;
        let mut max_hard_until = st.hard_429_until;

        for (idx, rule) in parsed_rules.iter().enumerate() {
            let matched_prev = st
                .rules
                .iter()
                .enumerate()
                .find(|(pi, pr)| {
                    !used[*pi] && pr.max_hits == rule.max_hits && pr.window == rule.window
                })
                .map(|(pi, _)| pi);

            let mut dq = if let Some(pi) = matched_prev {
                used[pi] = true;
                st.hits.get(pi).cloned().unwrap_or_default()
            } else {
                VecDeque::new()
            };
            prune_deque(&mut dq, now, rule.window);

            if let Some(Some((server_hits, _server_window, active_penalty_secs))) =
                paired_states.get(idx)
            {
                if *active_penalty_secs > 0 {
                    let until = now + Duration::from_secs(*active_penalty_secs + 1);
                    max_penalty_until = Some(max_penalty_until.map_or(until, |p| p.max(until)));
                    max_hard_until = Some(max_hard_until.map_or(until, |p| p.max(until)));
                }
                if dq.len() < *server_hits {
                    // Pad missing server-reported hits at `now` (never backdate)
                    // so we never fire before GGG's sliding window genuinely drains.
                    while dq.len() < *server_hits {
                        dq.push_back(now);
                    }
                }
                // Never pop local hits when server reports fewer (out-of-order responses
                // can under-report recent reservations and trigger 429 cascades).
            }

            new_hits.push(dq);
        }

        st.rules = parsed_rules;
        st.hits = new_hits;
        st.blocked_until = max_penalty_until;
        st.hard_429_until = max_hard_until;
    }

    /// Marks this policy blocked for `retry_after_secs` (typically on HTTP 429).
    pub fn mark_rate_limited(&self, retry_after_secs: u64) {
        let secs = retry_after_secs.max(1);
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let until = Instant::now() + Duration::from_secs(secs);
        st.blocked_until = Some(st.blocked_until.map_or(until, |p| p.max(until)));
        st.hard_429_until = Some(st.hard_429_until.map_or(until, |p| p.max(until)));
    }

    /// Exports active rules, non-expired hit timestamps, and lock deadlines as Unix millis.
    pub fn export_snapshot(&self) -> RateLimiterSnapshot {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let st = &mut *st;
        let now = Instant::now();
        let unix_ms = now_unix_ms();
        let mut hits_ms = Vec::with_capacity(st.rules.len());
        for (rule, dq) in st.rules.iter().zip(st.hits.iter_mut()) {
            prune_deque(dq, now, rule.window);
            let ts: Vec<u64> = dq
                .iter()
                .map(|&inst| {
                    unix_ms.saturating_sub(now.saturating_duration_since(inst).as_millis() as u64)
                })
                .collect();
            hits_ms.push(ts);
        }
        let rules = st
            .rules
            .iter()
            .map(|r| {
                (
                    r.max_hits,
                    r.window.as_millis() as u64,
                    r.penalty.as_millis() as u64,
                )
            })
            .collect();
        let to_future_ms = |opt: Option<Instant>| {
            opt.filter(|&u| u > now)
                .map(|u| unix_ms.saturating_add(u.duration_since(now).as_millis() as u64))
        };
        RateLimiterSnapshot {
            rules,
            hits_ms,
            blocked_until_ms: to_future_ms(st.blocked_until),
            hard_429_until_ms: to_future_ms(st.hard_429_until),
        }
    }

    /// Restores active rules, non-expired hit timestamps, and lock deadlines from a snapshot.
    pub fn import_snapshot(&self, snap: &RateLimiterSnapshot) {
        if snap.rules.is_empty() {
            return;
        }
        let now = Instant::now();
        let unix_ms = now_unix_ms();
        let mut rules = Vec::with_capacity(snap.rules.len());
        let mut hits = Vec::with_capacity(snap.rules.len());
        for (idx, &(max_hits, window_ms, penalty_ms)) in snap.rules.iter().enumerate() {
            if max_hits == 0 || window_ms == 0 {
                continue;
            }
            let window = Duration::from_millis(window_ms);
            let mut dq = VecDeque::new();
            if let Some(ts_list) = snap.hits_ms.get(idx) {
                for &ts in ts_list {
                    let age_ms = unix_ms.saturating_sub(ts);
                    if age_ms < window_ms {
                        if let Some(inst) = now.checked_sub(Duration::from_millis(age_ms)) {
                            dq.push_back(inst);
                        }
                    }
                }
            }
            let mut sorted: Vec<Instant> = dq.into_iter().collect();
            sorted.sort();
            rules.push(RateRule {
                max_hits,
                window,
                penalty: Duration::from_millis(penalty_ms),
            });
            hits.push(sorted.into());
        }
        if rules.is_empty() {
            return;
        }
        let from_future_ms = |opt: Option<u64>| {
            opt.filter(|&u| u > unix_ms)
                .map(|u| now + Duration::from_millis(u - unix_ms))
        };
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        st.rules = rules;
        st.hits = hits;
        st.blocked_until = from_future_ms(snap.blocked_until_ms);
        st.hard_429_until = from_future_ms(snap.hard_429_until_ms);
    }

    /// Compact summary of active rate-limit rules and current hit counts for tooltip telemetry.
    pub fn debug_rules_summary(&self) -> String {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let st = &mut *st;
        let now = Instant::now();
        let parts: Vec<String> = st
            .rules
            .iter()
            .zip(st.hits.iter_mut())
            .map(|(rule, dq)| {
                prune_deque(dq, now, rule.window);
                let disp_win = rule.window.saturating_sub(DESYNC_PAD).as_secs().max(1);
                format!("{}/{}:{}s", dq.len(), rule.max_hits, disp_win)
            })
            .collect();
        let mut s = parts.join(", ");
        if let Some(until) = st.hard_429_until {
            if until > now {
                s.push_str(&format!(
                    " [429: {}s]",
                    until.duration_since(now).as_secs().max(1)
                ));
            }
        }
        s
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
        let effective_max = effective_max(rule);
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
