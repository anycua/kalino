use kalino_agent_core::action::Action;
use kalino_agent_core::desktop::Desktop;
use kalino_agent_core::duplex::{self, RefState, TimedAligner, Whole, HOLD, RATE};
use kalino_agent_core::frame::Frame;
use kalino_agent_core::picture::Format;
use kalino_agent_core::rest::Redraws;
use kalino_agent_core::wire::{unable, Error, Json};
use serde_json::Value;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

fn pulse_index(samples: &[i16], threshold: i16) -> Option<usize> {
    samples.iter().position(|&v| v.abs() >= threshold)
}

fn pulse_indices(samples: &[i16], threshold: i16, min_sep: usize) -> Vec<usize> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < samples.len() {
        if samples[i].abs() >= threshold {
            // Find peak around the burst.
            let end = (i + 16).min(samples.len());
            let mut best = i;
            for j in i..end {
                if samples[j].abs() > samples[best].abs() {
                    best = j;
                }
            }
            out.push(best);
            i = best + min_sep;
        } else {
            i += 1;
        }
    }
    out
}

fn render_burst(len: usize, offset: usize) -> Vec<i16> {
    // Symmetric triangular pulse with a unique peak at `offset + 4` so cubic interpolation
    // cannot shift the peak between flat-top edges.
    const SHAPE: [i16; 9] = [2000, 6000, 10000, 14000, 18000, 14000, 10000, 6000, 2000];
    let mut buf = vec![0i16; len];
    for (k, &v) in SHAPE.iter().enumerate() {
        if offset + k < len {
            buf[offset + k] = v;
        }
    }
    buf
}

#[test]
fn aligns_different_start_times_to_exact_hold_lead() {
    // Case 1: playback starts 0.35s earlier than mic; physical echo delay = 30ms (480 samples).
    // Expected output delay (near_pulse - far_pulse) = HOLD (1280) + 480 = 1760 samples.
    let echo_delay = 480usize;
    let mut aligner = TimedAligner::new();
    let mut near_all = Vec::new();
    let mut far_all = Vec::new();

    // Push played audio from t=10.00s to t=12.00s in 20ms chunks; inject a pulse at t=11.00s.
    let p_chunk = 320usize; // 20ms
    let m_chunk = 1600usize; // 100ms
    let pulse_t = 11.00f64;

    let mut p_idx = 0usize;
    for m_step in 0..16 {
        let m_start = 10.35 + m_step as f64 * 0.1;
        let m_end = m_start + 0.1;
        // Advance playback up to m_end (slightly behind wall clock by 20ms is fine because TIMED_MIC_DELAY absorbs CUSHION).
        while 10.0 + p_idx as f64 * 0.02 < m_end {
            let pt = 10.0 + p_idx as f64 * 0.02;
            let mut p = vec![0i16; p_chunk];
            if (pulse_t >= pt) && (pulse_t < pt + 0.02) {
                let off = ((pulse_t - pt) * RATE as f64).round() as usize;
                p = render_burst(p_chunk, off);
            }
            aligner.push_played(pt, &p);
            p_idx += 1;
        }
        let mut m = vec![0i16; m_chunk];
        let echo_t = pulse_t + echo_delay as f64 / RATE as f64;
        if echo_t >= m_start && echo_t < m_end {
            let off = ((echo_t - m_start) * RATE as f64).round() as usize;
            m = render_burst(m_chunk, off);
        }
        for (n, f) in aligner.join_samples(m_start, &m) {
            near_all.push(n);
            far_all.push(f);
        }
    }

    let far_pos = pulse_index(&far_all, 8000).expect("far pulse must appear");
    let near_pos = pulse_index(&near_all, 8000).expect("near echo pulse must appear");
    let diff = near_pos as isize - far_pos as isize;
    let expected = (HOLD + echo_delay) as isize;
    assert!(
        (diff - expected).abs() <= 2,
        "playback-early alignment drift too large: got diff={diff}, expected={expected}"
    );

    // Case 2: playback starts 0.25s AFTER mic starts.
    let mut aligner2 = TimedAligner::new();
    let mut near2 = Vec::new();
    let mut far2 = Vec::new();
    let pulse_t2 = 21.00f64;
    let mut p_idx2 = 0usize;
    for m_step in 0..16 {
        let m_start = 20.00 + m_step as f64 * 0.1;
        let m_end = m_start + 0.1;
        while 20.25 + p_idx2 as f64 * 0.02 < m_end {
            let pt = 20.25 + p_idx2 as f64 * 0.02;
            let mut p = vec![0i16; p_chunk];
            if pulse_t2 >= pt && pulse_t2 < pt + 0.02 {
                let off = ((pulse_t2 - pt) * RATE as f64).round() as usize;
                p = render_burst(p_chunk, off);
            }
            aligner2.push_played(pt, &p);
            p_idx2 += 1;
        }
        let mut m = vec![0i16; m_chunk];
        let echo_t = pulse_t2 + echo_delay as f64 / RATE as f64;
        if echo_t >= m_start && echo_t < m_end {
            let off = ((echo_t - m_start) * RATE as f64).round() as usize;
            m = render_burst(m_chunk, off);
        }
        for (n, f) in aligner2.join_samples(m_start, &m) {
            near2.push(n);
            far2.push(f);
        }
    }
    let far_pos2 = pulse_index(&far2, 8000).expect("far pulse must appear in mic-early case");
    let near_pos2 = pulse_index(&near2, 8000).expect("near pulse must appear in mic-early case");
    let diff2 = near_pos2 as isize - far_pos2 as isize;
    assert!(
        (diff2 - expected).abs() <= 2,
        "mic-early alignment drift too large: got diff={diff2}, expected={expected}"
    );
}

#[test]
fn handles_silence_gaps_in_played_and_mic() {
    // Verify Whole::piece_timed backfills a 300ms silence gap with exact start timestamp.
    let mut whole = Whole::default();
    let chunk = vec![100u8; 640]; // 20ms
    let (t0, b0) = whole.piece_timed(5.00, &chunk);
    assert!((t0 - 5.00).abs() < 1e-6);
    assert_eq!(b0.len(), 640);
    // 300ms silence gap: next chunk starts at 5.32s instead of 5.02s.
    let (t1, b1) = whole.piece_timed(5.32, &chunk);
    assert!((t1 - 5.02).abs() < 1e-3, "expected start ~5.02, got {t1}");
    // 300ms silence = 4800 samples = 9600 bytes, plus 640 bytes payload.
    assert_eq!(b1.len(), 9600 + 640);

    // End-to-end aligner with a 300ms loopback silence gap between two pulses.
    let mut aligner = TimedAligner::new();
    let mut near_all = Vec::new();
    let mut far_all = Vec::new();
    let p_chunk = 320usize;
    let m_chunk = 1600usize;
    let echo_delay = 320usize; // 20ms
    let pulses = [1.00f64, 2.00f64];

    for m_step in 0..26 {
        let m_start = 0.50 + m_step as f64 * 0.1;
        let m_end = m_start + 0.1;
        // Feed playback in 20ms steps, skipping [1.30s, 1.60s) to simulate loopback silence hole.
        for sub in 0..5 {
            let pt = m_start + sub as f64 * 0.02;
            if pt >= 1.30 && pt < 1.60 {
                continue;
            }
            let mut p = vec![0i16; p_chunk];
            for &pulse_t in &pulses {
                if pulse_t >= pt && pulse_t < pt + 0.02 {
                    let off = ((pulse_t - pt) * RATE as f64).round() as usize;
                    p = render_burst(p_chunk, off);
                }
            }
            aligner.push_played(pt, &p);
        }
        let mut m = vec![0i16; m_chunk];
        for &pulse_t in &pulses {
            let echo_t = pulse_t + echo_delay as f64 / RATE as f64;
            if echo_t >= m_start && echo_t < m_end {
                let off = ((echo_t - m_start) * RATE as f64).round() as usize;
                m = render_burst(m_chunk, off);
            }
        }
        for (n, f) in aligner.join_samples(m_start, &m) {
            near_all.push(n);
            far_all.push(f);
        }
    }

    assert!(aligner.stats().played_gaps_filled >= 1);
    let far_peaks = pulse_indices(&far_all, 8000, 4000);
    let near_peaks = pulse_indices(&near_all, 8000, 4000);
    assert_eq!(far_peaks.len(), 2, "both far pulses should survive gap");
    assert_eq!(near_peaks.len(), 2, "both near pulses should survive gap");
    let expected = (HOLD + echo_delay) as isize;
    for (idx, (&fp, &np)) in far_peaks.iter().zip(near_peaks.iter()).enumerate() {
        let diff = np as isize - fp as isize;
        assert!(
            (diff - expected).abs() <= 3,
            "pulse #{idx} misaligned after silence gap: diff={diff}, expected={expected}"
        );
    }
}

#[test]
fn tracks_mild_clock_drift_over_twenty_seconds() {
    // Simulate +150 ppm playback clock drift (16002.4 Hz actual vs 16000 Hz nominal) over 20 seconds.
    // Without QPC tracking, 150 ppm over 20s would drift by 48 samples (3 ms) and grow unboundedly.
    let drift_ppm = 150.0f64;
    let actual_play_rate = RATE as f64 * (1.0 + drift_ppm * 1e-6);
    let p_chunk = 320usize;
    let m_chunk = 1600usize;
    let echo_delay = 400usize; // 25ms
    let pulse_times = [2.0f64, 10.0f64, 18.0f64];

    let mut aligner = TimedAligner::new();
    let mut near_all = Vec::new();
    let mut far_all = Vec::new();
    let mut p_samples_emitted = 0usize;

    for m_step in 0..200 {
        let m_start = m_step as f64 * 0.1;
        let m_end = m_start + 0.1;
        while (p_samples_emitted as f64 / actual_play_rate) < m_end {
            let pt = p_samples_emitted as f64 / actual_play_rate;
            let pt_end = (p_samples_emitted + p_chunk) as f64 / actual_play_rate;
            let mut p = vec![0i16; p_chunk];
            for &pulse_t in &pulse_times {
                if pulse_t >= pt && pulse_t < pt_end {
                    let off = ((pulse_t - pt) * actual_play_rate).round() as usize;
                    p = render_burst(p_chunk, off.min(p_chunk - 1));
                }
            }
            aligner.push_played(pt, &p);
            p_samples_emitted += p_chunk;
        }
        let mut m = vec![0i16; m_chunk];
        for &pulse_t in &pulse_times {
            let echo_t = pulse_t + echo_delay as f64 / RATE as f64;
            if echo_t >= m_start && echo_t < m_end {
                let off = ((echo_t - m_start) * RATE as f64).round() as usize;
                m = render_burst(m_chunk, off);
            }
        }
        for (n, f) in aligner.join_samples(m_start, &m) {
            near_all.push(n);
            far_all.push(f);
        }
    }

    let far_peaks = pulse_indices(&far_all, 6000, 16000);
    let near_peaks = pulse_indices(&near_all, 6000, 16000);
    assert_eq!(far_peaks.len(), 3);
    assert_eq!(near_peaks.len(), 3);
    let expected = (HOLD + echo_delay) as isize;
    for (idx, (&fp, &np)) in far_peaks.iter().zip(near_peaks.iter()).enumerate() {
        let diff = np as isize - fp as isize;
        assert!(
            (diff - expected).abs() <= 4,
            "pulse #{idx} drifted under +150ppm clock skew: diff={diff}, expected={expected}"
        );
    }
}

#[test]
fn reference_interruption_mutes_stale_audio_and_resyncs_on_recovery() {
    let mut aligner = TimedAligner::new();
    let p_chunk = 320usize;
    let m_chunk = 1600usize;
    let echo_delay = 320usize; // 20ms

    // Phase 1: active reference from t=0.0s to t=0.8s with tone.
    for step in 0..8 {
        let m_start = step as f64 * 0.1;
        for sub in 0..5 {
            aligner.push_played(m_start + sub as f64 * 0.02, &vec![5000i16; p_chunk]);
        }
        let _ = aligner.join_samples(m_start, &vec![0i16; m_chunk]);
    }
    assert_eq!(aligner.ref_state(), RefState::Active);

    // Phase 2: reference stream interrupted (e.g. output device unplugged / switched).
    aligner.mark_played_interrupted("simulated device switch");
    assert_eq!(aligner.ref_state(), RefState::Interrupted);
    assert_eq!(aligner.stats().interruptions, 1);

    // During interruption, right channel MUST be strictly silent (no stale buffer leaked).
    for step in 8..12 {
        let m_start = step as f64 * 0.1;
        let out = aligner.join_samples(m_start, &vec![123i16; m_chunk]);
        assert!(
            out.iter().all(|&(_, far)| far == 0),
            "stale playback audio must not leak during reference interruption"
        );
    }

    // Phase 3: reference recovers at t=1.2s with a pulse at t=1.6s; alignment must snap right back to HOLD + echo_delay.
    let mut near_rec = Vec::new();
    let mut far_rec = Vec::new();
    let pulse_t = 1.60f64;
    for step in 12..22 {
        let m_start = step as f64 * 0.1;
        let m_end = m_start + 0.1;
        for sub in 0..5 {
            let pt = m_start + sub as f64 * 0.02;
            let mut p = vec![0i16; p_chunk];
            if pulse_t >= pt && pulse_t < pt + 0.02 {
                let off = ((pulse_t - pt) * RATE as f64).round() as usize;
                p = render_burst(p_chunk, off);
            }
            aligner.push_played(pt, &p);
        }
        let mut m = vec![0i16; m_chunk];
        let echo_t = pulse_t + echo_delay as f64 / RATE as f64;
        if echo_t >= m_start && echo_t < m_end {
            let off = ((echo_t - m_start) * RATE as f64).round() as usize;
            m = render_burst(m_chunk, off);
        }
        for (n, f) in aligner.join_samples(m_start, &m) {
            near_rec.push(n);
            far_rec.push(f);
        }
    }

    assert_eq!(aligner.ref_state(), RefState::Active);
    assert_eq!(aligner.stats().recoveries, 1);
    let fp = pulse_index(&far_rec, 8000).expect("recovered far pulse must appear");
    let np = pulse_index(&near_rec, 8000).expect("recovered near pulse must appear");
    let diff = np as isize - fp as isize;
    let expected = (HOLD + echo_delay) as isize;
    assert!(
        (diff - expected).abs() <= 2,
        "post-recovery alignment wrong: diff={diff}, expected={expected}"
    );
}

struct MockTimedDesktop {
    play_starts: AtomicUsize,
}

impl Desktop for MockTimedDesktop {
    fn redraws(&self) -> Option<Arc<Redraws>> { None }
    fn grab(&self) -> Result<Frame, Error> { unable("unused") }
    fn perform(&self, _: &Action) -> Result<(), Error> { Ok(()) }
    fn composed(&self, f: &Frame, _: usize) -> Result<Frame, Error> { Ok(f.clone()) }
    fn encode(&self, _: &Frame, _: Format) -> Result<Vec<u8>, Error> { Ok(Vec::new()) }
    fn windows(&self) -> Vec<Value> { Vec::new() }
    fn focus(&self) -> (String, String) { (String::new(), String::new()) }
    fn elements(&self) -> Vec<Value> { Vec::new() }
    fn screen(&self) -> (f64, f64, f64) { (640.0, 400.0, 1.0) }
    fn health(&self) -> Json { Json::new() }
    fn show(&self, _: &Json) {}
    fn open(&self, _: &str) -> bool { true }
    fn has_microphone(&self) -> bool { true }
    fn microphone(&self, _: &mut dyn FnMut(&[u8]) -> bool) -> Result<(), Error> { Ok(()) }
    fn has_playing(&self) -> bool { true }
    fn has_timed_audio(&self) -> bool { true }

    fn playing_timed(&self, take: &mut dyn FnMut(Option<f64>, &[u8]) -> bool) -> Result<(), Error> {
        let attempt = self.play_starts.fetch_add(1, Ordering::SeqCst);
        if attempt == 0 {
            // Simulate a fast device switch / transient error on first start.
            return unable("simulated output switch");
        }
        let mut t = 100.0f64;
        let pcm: Vec<u8> = std::iter::repeat(4000i16.to_le_bytes()).take(320).flatten().collect();
        for _ in 0..80 {
            if !take(Some(t), &pcm) {
                break;
            }
            t += 0.02;
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok(())
    }

    fn microphone_timed(&self, take: &mut dyn FnMut(Option<f64>, &[u8]) -> bool) -> Result<(), Error> {
        let mut t = 100.0f64;
        let pcm: Vec<u8> = std::iter::repeat(1000i16.to_le_bytes()).take(1600).flatten().collect();
        // Give playing thread enough wall time to fail once and recover (200ms retry).
        for _ in 0..12 {
            std::thread::sleep(Duration::from_millis(45));
            if !take(Some(t), &pcm) {
                break;
            }
            t += 0.1;
        }
        Ok(())
    }
}

#[test]
fn duplex_stream_recovers_quickly_after_playing_error() {
    let desktop: Arc<dyn Desktop> = Arc::new(MockTimedDesktop { play_starts: AtomicUsize::new(0) });
    let mut saw_nonzero_far = false;
    let mut chunks = 0usize;
    duplex::stream(&desktop, &mut |stereo| {
        chunks += 1;
        for frame in stereo.chunks_exact(4) {
            let far = i16::from_le_bytes([frame[2], frame[3]]);
            if far.abs() > 1000 {
                saw_nonzero_far = true;
            }
        }
        chunks < 12
    })
    .expect("duplex stream should succeed");
    assert!(
        saw_nonzero_far,
        "playing_timed should recover rapidly after error and deliver aligned reference audio"
    );
}
