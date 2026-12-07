//! Process-start timing, RSS sampling, frame/input telemetry, and HUD JSON export.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

const FRAME_WINDOW: Duration = Duration::from_secs(2);
const INPUT_HISTORY_CAP: usize = 50;
const KEYSTROKE_CORRELATION_WINDOW: Duration = Duration::from_millis(500);

#[derive(Default, Clone)]
pub struct HudSnapshot {
    pub startup_ms: Option<f64>,
    pub rss_mb: f64,
    pub frame_avg_ms: f64,
    pub frame_p95_ms: f64,
    pub frame_max_ms: f64,
    pub frames_over_33ms: usize,
    pub input_last_ms: f64,
    pub input_avg_ms: f64,
    pub input_p95_ms: f64,
    pub stream_cps: f64,
}

impl HudSnapshot {
    /// Emits a one-line JSON object matching the exact keys of the `iced` prototype.
    pub fn to_json(&self) -> String {
        let startup = self
            .startup_ms
            .map(|v| format!("{v:.2}"))
            .unwrap_or_else(|| "null".to_string());
        format!(
            concat!(
                "{{\"stack\":\"gpui\",",
                "\"startup_ms\":{},",
                "\"rss_process_mb\":{:.2},",
                "\"frame_avg_ms\":{:.2},",
                "\"frame_p95_ms\":{:.2},",
                "\"frame_max_ms\":{:.2},",
                "\"frames_over_33ms\":{},",
                "\"input_last_ms\":{:.2},",
                "\"input_avg_ms\":{:.2},",
                "\"input_p95_ms\":{:.2},",
                "\"stream_chars_per_sec\":{:.1}}}"
            ),
            startup,
            self.rss_mb,
            self.frame_avg_ms,
            self.frame_p95_ms,
            self.frame_max_ms,
            self.frames_over_33ms,
            self.input_last_ms,
            self.input_avg_ms,
            self.input_p95_ms,
            self.stream_cps,
        )
    }
}

pub struct Telemetry {
    main_start: Instant,
    pub hud: HudSnapshot,
    last_frame_at: Option<Instant>,
    frame_samples: VecDeque<(Instant, f64)>,
    pending_keystroke_at: Option<Instant>,
    pending_input_at: Option<Instant>,
    input_latencies_ms: VecDeque<f64>,
    chars_rendered_since_hud: usize,
    last_hud_update: Instant,
}

impl Telemetry {
    pub fn new(main_start: Instant) -> Self {
        let mut this = Self {
            main_start,
            hud: HudSnapshot::default(),
            last_frame_at: None,
            frame_samples: VecDeque::with_capacity(256),
            pending_keystroke_at: None,
            pending_input_at: None,
            input_latencies_ms: VecDeque::with_capacity(INPUT_HISTORY_CAP),
            chars_rendered_since_hud: 0,
            last_hud_update: Instant::now(),
        };
        this.hud.rss_mb = sample_rss_mb();
        this
    }

    pub fn record_frame(&mut self, now: Instant) {
        if let Some(prev) = self.last_frame_at {
            let dt_ms = now.saturating_duration_since(prev).as_secs_f64() * 1000.0;
            self.frame_samples.push_back((now, dt_ms));
            while let Some(&(ts, _)) = self.frame_samples.front() {
                if now.saturating_duration_since(ts) > FRAME_WINDOW {
                    self.frame_samples.pop_front();
                } else {
                    break;
                }
            }
        }
        self.last_frame_at = Some(now);
    }

    pub fn note_keystroke(&mut self, now: Instant) {
        self.pending_keystroke_at = Some(now);
    }

    /// Arms input-to-paint latency measurement when the composer processes an edit
    /// or submit event. Correlates with the preceding raw keystroke timestamp when
    /// available, or uses `now` directly for IME composition commits and paste.
    pub fn note_composer_input(&mut self, now: Instant) {
        let event_ts = self
            .pending_keystroke_at
            .take()
            .filter(|&ks| now.saturating_duration_since(ks) <= KEYSTROKE_CORRELATION_WINDOW)
            .unwrap_or(now);
        // Preserve the earliest unrendered input timestamp if multiple edits arrive
        // before the next display frame paints.
        self.pending_input_at.get_or_insert(event_ts);
    }

    pub fn add_streamed_chars(&mut self, count: usize) {
        self.chars_rendered_since_hud += count;
    }

    /// Called at the end of the root view's paint pass (immediately before present).
    /// Returns `true` when startup time was captured for the first time so the HUD
    /// can refresh promptly.
    pub fn on_paint(&mut self, now: Instant) -> bool {
        let mut captured_startup = false;
        if self.hud.startup_ms.is_none() {
            self.hud.startup_ms = Some(process_elapsed_ms(self.main_start));
            captured_startup = true;
        }

        if let Some(input_at) = self.pending_input_at.take() {
            let latency_ms = now.saturating_duration_since(input_at).as_secs_f64() * 1000.0;
            if self.input_latencies_ms.len() >= INPUT_HISTORY_CAP {
                self.input_latencies_ms.pop_front();
            }
            self.input_latencies_ms.push_back(latency_ms);
            self.recompute_input_stats();
        }

        captured_startup
    }

    pub fn refresh_hud(&mut self, now: Instant) {
        self.hud.rss_mb = sample_rss_mb();

        let elapsed_s = now
            .saturating_duration_since(self.last_hud_update)
            .as_secs_f64()
            .max(0.001);
        self.hud.stream_cps = self.chars_rendered_since_hud as f64 / elapsed_s;
        self.chars_rendered_since_hud = 0;
        self.last_hud_update = now;

        while let Some(&(ts, _)) = self.frame_samples.front() {
            if now.saturating_duration_since(ts) > FRAME_WINDOW {
                self.frame_samples.pop_front();
            } else {
                break;
            }
        }

        if !self.frame_samples.is_empty() {
            let mut vals: Vec<f64> = self.frame_samples.iter().map(|&(_, d)| d).collect();
            let sum: f64 = vals.iter().sum();
            self.hud.frame_avg_ms = sum / vals.len() as f64;
            self.hud.frames_over_33ms = vals.iter().filter(|&&d| d > 33.0).count();
            vals.sort_by(f64::total_cmp);
            self.hud.frame_max_ms = *vals.last().unwrap_or(&0.0);
            self.hud.frame_p95_ms = percentile(&vals, 0.95);
        } else {
            self.hud.frame_avg_ms = 0.0;
            self.hud.frame_p95_ms = 0.0;
            self.hud.frame_max_ms = 0.0;
            self.hud.frames_over_33ms = 0;
        }

        self.recompute_input_stats();
    }

    fn recompute_input_stats(&mut self) {
        if !self.input_latencies_ms.is_empty() {
            self.hud.input_last_ms = *self.input_latencies_ms.back().unwrap_or(&0.0);
            let mut vals: Vec<f64> = self.input_latencies_ms.iter().copied().collect();
            let sum: f64 = vals.iter().sum();
            self.hud.input_avg_ms = sum / vals.len() as f64;
            vals.sort_by(f64::total_cmp);
            self.hud.input_p95_ms = percentile(&vals, 0.95);
        }
    }
}

pub fn sample_rss_mb() -> f64 {
    memory_stats::memory_stats()
        .map(|stats| stats.physical_mem as f64 / (1024.0 * 1024.0))
        .unwrap_or(0.0)
}

/// Returns elapsed milliseconds since OS process creation (never smaller than
/// time since `main()`).
pub fn process_elapsed_ms(main_start: Instant) -> f64 {
    let fallback_ms = main_start.elapsed().as_secs_f64() * 1000.0;
    os_process_elapsed_ms()
        .map(|os_ms| os_ms.max(fallback_ms))
        .unwrap_or(fallback_ms)
}

#[cfg(target_os = "windows")]
fn os_process_elapsed_ms() -> Option<f64> {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::SystemInformation::GetSystemTimePreciseAsFileTime;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

    fn filetime_to_u64(ft: FILETIME) -> u64 {
        (u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime)
    }

    let mut creation = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut exit = creation;
    let mut kernel = creation;
    let mut user = creation;
    let mut now = creation;

    // SAFETY: Win32 functions receive valid pointers to stack-allocated FILETIME structs
    // and the pseudo-handle from GetCurrentProcess() requires no closing.
    let ok = unsafe {
        let process = GetCurrentProcess();
        let res = GetProcessTimes(process, &mut creation, &mut exit, &mut kernel, &mut user);
        GetSystemTimePreciseAsFileTime(&mut now);
        res != 0
    };

    if !ok {
        return None;
    }

    let created_100ns = filetime_to_u64(creation);
    let now_100ns = filetime_to_u64(now);
    Some(now_100ns.saturating_sub(created_100ns) as f64 / 10_000.0)
}

#[cfg(target_os = "linux")]
fn os_process_elapsed_ms() -> Option<f64> {
    let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
    let after_comm = stat.rsplit_once(')')?.1;
    // Field 3 ('state') is index 0 after ')'; field 22 ('starttime') is index 19.
    let starttime_ticks: u64 = after_comm.split_whitespace().nth(19)?.parse().ok()?;

    // SAFETY: sysconf(_SC_CLK_TCK) is a read-only POSIX query with no pointer arguments.
    let ticks_per_sec = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    if ticks_per_sec <= 0 {
        return None;
    }

    let boottime_secs = linux_boottime_secs()?;
    let start_secs = starttime_ticks as f64 / ticks_per_sec as f64;
    Some((boottime_secs - start_secs).max(0.0) * 1000.0)
}

#[cfg(target_os = "linux")]
fn linux_boottime_secs() -> Option<f64> {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: clock_gettime writes into our stack-allocated timespec.
    let rc = unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut ts) };
    if rc == 0 {
        return Some(ts.tv_sec as f64 + (ts.tv_nsec as f64) / 1_000_000_000.0);
    }

    let uptime = std::fs::read_to_string("/proc/uptime").ok()?;
    uptime.split_whitespace().next()?.parse::<f64>().ok()
}

#[cfg(not(any(target_os = "windows", target_os = "linux")))]
fn os_process_elapsed_ms() -> Option<f64> {
    None
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}
