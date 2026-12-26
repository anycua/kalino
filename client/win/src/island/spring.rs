//! Critically-damped spring physics for 120fps Dynamic Island morphing, text crossfade timing,
//! rolling loudness waveform history, and stable/live subtitle layering.

/// Spring parameters `(stiffness, damping)`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpringPreset {
    pub stiffness: f64,
    pub damping: f64,
}

impl SpringPreset {
    /// Damping ratio `zeta = c / (2 * sqrt(k))`.
    /// `zeta < 1.0` is underdamped (jelly overshoot), `zeta == 1.0` is critically damped (monotonic).
    pub fn damping_ratio(&self) -> f64 {
        if self.stiffness <= 0.0 {
            return 1.0;
        }
        self.damping / (2.0 * self.stiffness.sqrt())
    }
}

/// Critical damping for unit mass: c = 2 sqrt(k) (zero-overshoot preset for opacity & legacy contracts).
pub const SPRING_EXPAND: SpringPreset = SpringPreset {
    stiffness: 320.0,
    damping: 35.77708763999664,
};
/// Slightly softer critically-damped collapse.
pub const SPRING_COLLAPSE: SpringPreset = SpringPreset {
    stiffness: 260.0,
    damping: 32.2490309931942,
};
/// Faster critically-damped approval expansion without overshoot.
pub const SPRING_APPROVAL: SpringPreset = SpringPreset {
    stiffness: 420.0,
    damping: 40.98780306383839,
};

/// Underdamped Q-bouncy jelly presets (`zeta ~= 0.72..=0.76`, ~3–4% graceful overshoot).
pub const SPRING_JELLY_EXPAND: SpringPreset = SpringPreset {
    stiffness: 340.0,
    damping: 27.5, // zeta ~= 0.7457 (~3.0% overshoot)
};
pub const SPRING_JELLY_COLLAPSE: SpringPreset = SpringPreset {
    stiffness: 300.0,
    damping: 25.8, // zeta ~= 0.7448 (~3.0% overshoot)
};
pub const SPRING_JELLY_APPROVAL: SpringPreset = SpringPreset {
    stiffness: 440.0,
    damping: 31.0, // zeta ~= 0.7389 (~3.2% overshoot)
};
/// Snappy jelly spring for drag-stretch recovery, press squash-and-stretch, and wall impact bounce.
pub const SPRING_JELLY_DEFORM: SpringPreset = SpringPreset {
    stiffness: 380.0,
    damping: 28.2, // zeta ~= 0.7233 (~3.8% overshoot)
};
/// Smooth 2D position spring for magnetic edge snapping, flick gliding, and double-click fly-home.
pub const SPRING_JELLY_POSITION: SpringPreset = SpringPreset {
    stiffness: 320.0,
    damping: 26.5, // zeta ~= 0.7407 (~3.1% overshoot)
};
/// Higher-damped vertical position preset when gliding into the top screen edge (`y = top + 10dp`)
/// so large upward flights never clip flat against `y = 0`.
pub const SPRING_JELLY_POSITION_TOP: SpringPreset = SpringPreset {
    stiffness: 320.0,
    damping: 30.7688153818115, // zeta ~= 0.86 (~0.5% subtle overshoot)
};
/// Gentle voice-breathing spring (soft, calm response with minimal bounce).
pub const SPRING_VOICE_BREATH: SpringPreset = SpringPreset {
    stiffness: 180.0,
    damping: 22.0, // zeta ~= 0.8199
};

const POS_EPS: f64 = 0.20;
const VEL_EPS: f64 = 0.80;
const SUBSTEP_MAX: f64 = 1.0 / 240.0;

/// 1D critically-damped spring that preserves velocity across mid-flight target interruptions.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spring1D {
    pub value: f64,
    pub target: f64,
    pub velocity: f64,
    pub preset: SpringPreset,
}

impl Spring1D {
    pub fn new(initial: f64, preset: SpringPreset) -> Self {
        Self {
            value: initial,
            target: initial,
            velocity: 0.0,
            preset,
        }
    }

    /// Updates the target and spring preset while preserving current momentum (`velocity`).
    pub fn set_target(&mut self, target: f64, preset: SpringPreset) {
        self.target = target;
        self.preset = preset;
    }

    /// Snaps immediately to `value` with zero velocity (used for reduced motion or initialization).
    pub fn snap(&mut self, value: f64) {
        self.value = value;
        self.target = value;
        self.velocity = 0.0;
    }

    /// Adds an instantaneous velocity impulse (e.g., press bounce, wall impact, or flick momentum).
    pub fn impulse(&mut self, delta_velocity: f64) {
        self.velocity += delta_velocity;
    }

    pub fn is_settled(&self) -> bool {
        self.is_settled_within(POS_EPS, VEL_EPS)
    }

    pub fn is_settled_within(&self, pos_eps: f64, vel_eps: f64) -> bool {
        (self.value - self.target).abs() <= pos_eps && self.velocity.abs() <= vel_eps
    }

    /// Advances the spring by `dt` seconds. Returns `true` if still animating.
    /// When `less_motion` is true, jumps directly to `target` and returns `false`.
    pub fn step(&mut self, dt: f64, less_motion: bool) -> bool {
        self.step_with_eps(dt, less_motion, POS_EPS, VEL_EPS)
    }

    /// Advances the spring using custom settle tolerances.
    pub fn step_with_eps(&mut self, dt: f64, less_motion: bool, pos_eps: f64, vel_eps: f64) -> bool {
        if less_motion {
            self.snap(self.target);
            return false;
        }
        if self.is_settled_within(pos_eps, vel_eps) {
            self.value = self.target;
            self.velocity = 0.0;
            return false;
        }
        let clamped_dt = dt.clamp(0.0, 0.05);
        let steps = (clamped_dt / SUBSTEP_MAX).ceil().max(1.0) as usize;
        let h = clamped_dt / steps as f64;
        let k = self.preset.stiffness;
        let c = self.preset.damping;
        for _ in 0..steps {
            // Semi-implicit Euler at <= 4.16ms substeps is unconditionally stable for k <= 500.
            let force = -k * (self.value - self.target) - c * self.velocity;
            self.velocity += force * h;
            self.value += self.velocity * h;
        }
        if self.is_settled_within(pos_eps, vel_eps) {
            self.value = self.target;
            self.velocity = 0.0;
            false
        } else {
            true
        }
    }

    /// Advances the spring while clamping its instantaneous position within `[min_val, max_val]`
    /// so underdamped overshoot never escapes safe visual bounds.
    pub fn step_clamped(&mut self, dt: f64, less_motion: bool, min_val: f64, max_val: f64) -> bool {
        let moving = self.step(dt, less_motion);
        if self.value < min_val {
            self.value = min_val;
            if self.velocity < 0.0 {
                self.velocity = 0.0;
            }
        } else if self.value > max_val {
            self.value = max_val;
            if self.velocity > 0.0 {
                self.velocity = 0.0;
            }
        }
        moving && !self.is_settled()
    }
}

/// 2D `(width, height)` spring pair for Dynamic Island capsule morphing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spring2D {
    pub w: Spring1D,
    pub h: Spring1D,
}

impl Spring2D {
    pub fn new(size: (f64, f64)) -> Self {
        Self {
            w: Spring1D::new(size.0, SPRING_EXPAND),
            h: Spring1D::new(size.1, SPRING_EXPAND),
        }
    }

    pub fn value(&self) -> (f64, f64) {
        (self.w.value, self.h.value)
    }

    pub fn target(&self) -> (f64, f64) {
        (self.w.target, self.h.target)
    }

    pub fn velocity(&self) -> (f64, f64) {
        (self.w.velocity, self.h.velocity)
    }

    /// Sets a new target size, selecting the appropriate preset if none is forced, while preserving velocity.
    pub fn set_target(&mut self, target: (f64, f64), preset: SpringPreset) {
        self.w.set_target(target.0, preset);
        self.h.set_target(target.1, preset);
    }

    /// Sets a new target size with independent per-axis spring presets (e.g. travel-adaptive damping).
    pub fn set_target_per_axis(
        &mut self,
        target: (f64, f64),
        preset_w: SpringPreset,
        preset_h: SpringPreset,
    ) {
        self.w.set_target(target.0, preset_w);
        self.h.set_target(target.1, preset_h);
    }

    pub fn snap(&mut self, size: (f64, f64)) {
        self.w.snap(size.0);
        self.h.snap(size.1);
    }

    pub fn impulse(&mut self, dv_w: f64, dv_h: f64) {
        self.w.impulse(dv_w);
        self.h.impulse(dv_h);
    }

    pub fn step(&mut self, dt: f64, less_motion: bool) -> bool {
        let mw = self.w.step(dt, less_motion);
        let mh = self.h.step(dt, less_motion);
        mw || mh
    }

    /// Advances both axes while clamping overshoot inside `[(min_w..=max_w), (min_h..=max_h)]`.
    pub fn step_clamped(
        &mut self,
        dt: f64,
        less_motion: bool,
        w_bounds: (f64, f64),
        h_bounds: (f64, f64),
    ) -> bool {
        let mw = self.w.step_clamped(dt, less_motion, w_bounds.0, w_bounds.1);
        let mh = self.h.step_clamped(dt, less_motion, h_bounds.0, h_bounds.1);
        mw || mh
    }

    pub fn is_settled(&self) -> bool {
        self.w.is_settled() && self.h.is_settled()
    }
}

// ------------------------------------------------------------------ Text crossfade (90ms out, 60ms delay, 140ms in)

pub const FADE_OUT_SECS: f64 = 0.090;
pub const FADE_IN_DELAY_SECS: f64 = 0.060;
pub const FADE_IN_SECS: f64 = 0.140;

#[derive(Clone, Debug, PartialEq)]
pub struct TextCrossfade {
    current: String,
    previous: Option<String>,
    elapsed: f64,
    active: bool,
}

impl Default for TextCrossfade {
    fn default() -> Self {
        Self {
            current: String::new(),
            previous: None,
            elapsed: 0.0,
            active: false,
        }
    }
}

impl TextCrossfade {
    pub fn set_text(&mut self, next: &str, less_motion: bool) {
        if self.current == next {
            return;
        }
        if less_motion || self.current.is_empty() {
            self.current = next.to_string();
            self.previous = None;
            self.elapsed = FADE_IN_DELAY_SECS + FADE_IN_SECS;
            self.active = false;
            return;
        }
        self.previous = Some(std::mem::replace(&mut self.current, next.to_string()));
        self.elapsed = 0.0;
        self.active = true;
    }

    pub fn step(&mut self, dt: f64, less_motion: bool) -> bool {
        if !self.active {
            return false;
        }
        if less_motion {
            self.previous = None;
            self.active = false;
            return false;
        }
        self.elapsed += dt.clamp(0.0, 0.05);
        if self.elapsed >= FADE_IN_DELAY_SECS + FADE_IN_SECS {
            self.previous = None;
            self.active = false;
            return false;
        }
        true
    }

    /// Returns `(outgoing_text_with_alpha, incoming_text_with_alpha)`.
    pub fn layers(&self) -> (Option<(&str, f64)>, (&str, f64)) {
        if !self.active {
            return (None, (&self.current, 1.0));
        }
        let out = self.previous.as_deref().and_then(|txt| {
            let a = (1.0 - self.elapsed / FADE_OUT_SECS).clamp(0.0, 1.0);
            (a > 0.01).then_some((txt, a))
        });
        let in_alpha = ((self.elapsed - FADE_IN_DELAY_SECS) / FADE_IN_SECS).clamp(0.0, 1.0);
        (out, (&self.current, in_alpha))
    }

    pub fn is_animating(&self) -> bool {
        self.active
    }
}

// ------------------------------------------------------------------ Rolling loudness waveform

pub const WAVE_BARS: usize = 9;
pub const WAVE_ATTACK: f64 = 0.70;
pub const WAVE_RELEASE: f64 = 0.15;
const WAVE_PUSH_INTERVAL: f64 = 0.045; // shift rolling history every ~45ms

/// Real loudness rolling waveform buffer with fast attack (0.7), slow release (0.15), and inter-frame smoothing.
#[derive(Clone, Debug)]
pub struct WaveformBuffer {
    history: [f64; WAVE_BARS],
    display: [f64; WAVE_BARS],
    envelope: f64,
    accum: f64,
}

impl Default for WaveformBuffer {
    fn default() -> Self {
        Self {
            history: [0.14; WAVE_BARS],
            display: [0.14; WAVE_BARS],
            envelope: 0.0,
            accum: 0.0,
        }
    }
}

impl WaveformBuffer {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Feeds live loudness `0.0..=1.0` and frame delta `dt`, updating fast-attack/slow-release envelope
    /// and rolling bar history with smooth inter-frame interpolation.
    pub fn update(&mut self, loudness: f64, dt: f64, phase: f64) -> [f64; WAVE_BARS] {
        let raw = loudness.clamp(0.0, 1.0);
        let coeff = if raw > self.envelope {
            WAVE_ATTACK
        } else {
            WAVE_RELEASE
        };
        // Scale envelope response to frame rate relative to 60Hz reference.
        let dt_clamped = dt.clamp(0.0, 0.05);
        let rate = 1.0 - (1.0 - coeff).powf((dt_clamped * 60.0).max(0.25));
        self.envelope = (self.envelope + (raw - self.envelope) * rate).clamp(0.0, 1.0);

        self.accum += dt_clamped;
        if self.accum >= WAVE_PUSH_INTERVAL {
            self.accum %= WAVE_PUSH_INTERVAL;
            self.history.rotate_left(1);
            // Subtle natural voice ripple when speaking, quiet baseline when silent.
            let ripple = 0.12 + 0.06 * (0.5 + 0.5 * (phase * 6.0).sin());
            let boosted = (self.envelope.powf(0.75) * 0.92 + ripple).clamp(0.14, 1.0);
            self.history[WAVE_BARS - 1] = boosted;
        }

        // Smooth inter-frame interpolation toward target history heights.
        let interp = 1.0 - (-dt_clamped * 26.0).exp();
        for i in 0..WAVE_BARS {
            // Subtle symmetric taper at outer bars so the waveform feels organic.
            let center_dist = ((i as f64) - (WAVE_BARS as f64 - 1.0) * 0.5).abs()
                / ((WAVE_BARS as f64) * 0.5);
            let taper = 1.0 - 0.22 * center_dist;
            let target = (self.history[i] * taper).clamp(0.14, 1.0);
            self.display[i] += (target - self.display[i]) * interp;
        }
        self.display
    }

    pub fn bars(&self) -> [f64; WAVE_BARS] {
        self.display
    }

    pub fn envelope(&self) -> f64 {
        self.envelope
    }
}

// ------------------------------------------------------------------ Stable / live caption layering

/// Splits live STT captions into a stable confirmed prefix (primary ink) and live changing tail (secondary ink).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CaptionLayers {
    last: String,
    stable_chars: usize,
}

impl CaptionLayers {
    pub fn clear(&mut self) {
        self.last.clear();
        self.stable_chars = 0;
    }

    /// Updates with the latest caption string and returns `(stable_prefix, live_tail)`.
    pub fn split<'a>(&mut self, caption: &'a str) -> (&'a str, &'a str) {
        let trimmed = caption.trim();
        if trimmed.is_empty() {
            self.clear();
            return ("", "");
        }
        if trimmed != self.last {
            let common = common_prefix_chars(&self.last, trimmed);
            // Only advance stable prefix when text grew or shared a substantial prefix.
            self.stable_chars = if common > 0 { common } else { 0 };
            self.last = trimmed.to_string();
        }
        let total_chars = trimmed.chars().count();
        let stable_n = self.stable_chars.min(total_chars);
        let split_byte = trimmed
            .char_indices()
            .nth(stable_n)
            .map(|(idx, _)| idx)
            .unwrap_or(trimmed.len());
        (&trimmed[..split_byte], &trimmed[split_byte..])
    }
}

fn common_prefix_chars(a: &str, b: &str) -> usize {
    a.chars().zip(b.chars()).take_while(|(x, y)| x == y).count()
}
