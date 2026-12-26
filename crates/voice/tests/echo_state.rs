use kalino_voice::echo::{Canceller, EchoState, STEP};
use kalino_voice::mel::SR;

/// Deterministic pseudo-random broadband speech-like signal (filtered PRNG + speech-band modulation)
/// so AEC3 has rich spectral excitation to identify the acoustic path.
fn broadband_signal(len: usize, seed: u64, amp: f64) -> Vec<i16> {
    let mut state = seed;
    let mut lp = 0.0f64;
    let mut out = Vec::with_capacity(len);
    for i in 0..len {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        let white = ((state >> 33) as f64 / (1u64 << 31) as f64) * 2.0 - 1.0;
        // Mild low-pass for realistic speech spectral tilt.
        lp = 0.72 * lp + 0.28 * white;
        let t = i as f64 / SR as f64;
        // Syllable-like amplitude envelope (always active enough to stay above FAINT).
        let env = 0.65 + 0.35 * (2.0 * std::f64::consts::PI * 3.2 * t).sin().abs();
        let v = (lp * env * amp).round().clamp(-32768.0, 32767.0) as i16;
        out.push(v);
    }
    out
}

fn rms(x: &[i16]) -> f64 {
    if x.is_empty() {
        return 0.0;
    }
    let sum: f64 = x.iter().map(|&v| (v as f64) * (v as f64)).sum();
    (sum / x.len() as f64).sqrt()
}

fn linear_echo(played: &[i16], delay: usize, gain: f64, noise_seed: u64) -> Vec<i16> {
    let mut state = noise_seed;
    let mut mic = Vec::with_capacity(played.len());
    for i in 0..played.len() {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
        let noise = (((state >> 33) as f64 / (1u64 << 31) as f64) * 2.0 - 1.0) * 18.0;
        let e0 = if i >= delay { played[i - delay] as f64 * gain } else { 0.0 };
        let e1 = if i >= delay + 12 { played[i - delay - 12] as f64 * (gain * 0.25) } else { 0.0 };
        let e2 = if i >= delay + 31 { played[i - delay - 31] as f64 * (-gain * 0.12) } else { 0.0 };
        mic.push((e0 + e1 + e2 + noise).round().clamp(-32768.0, 32767.0) as i16);
    }
    mic
}

#[test]
fn silence_playback_passes_user_voice_through_unattenuated() {
    let mut c = Canceller::new();
    let user = broadband_signal(SR * 2, 0x1111, 9000.0);
    let silence = vec![0i16; user.len()];

    let heard = c.hear(&user, &silence);
    assert_eq!(heard.voice.len(), user.len());
    assert_eq!(heard.judged.len(), user.len());
    assert!(heard.signs.iter().all(|&s| (s - 1.0).abs() < 1e-6));

    // Canceller delays raw by 1 STEP (64 samples); after that, voice and judged must match mic sample-for-sample.
    assert_eq!(&heard.voice[STEP..], &user[..user.len() - STEP]);
    assert_eq!(&heard.judged[STEP..], &user[..user.len() - STEP]);
}

#[test]
fn headphones_quiet_mic_detected_and_user_speech_passes_through() {
    let mut c = Canceller::new();
    let played = broadband_signal(SR * 3, 0x2222, 12000.0);
    // Quiet room floor (~ -62 dBFS, RMS ~25), zero loudspeaker bleed (headphones).
    let quiet_mic = broadband_signal(SR * 3, 0x3333, 35.0);

    let heard = c.hear(&quiet_mic, &played);
    assert_eq!(
        c.state(),
        EchoState::Headphones,
        "quiet mic during loud playback must transition to EchoState::Headphones, stats={:?}",
        c.stats()
    );
    // Once in Headphones, trailing signs should be 1.0 (full bypass).
    let tail_signs = &heard.signs[heard.signs.len() - 100..];
    assert!(tail_signs.iter().all(|&s| (s - 1.0).abs() < 1e-6));

    // Now the user speaks while wearing headphones and video keeps playing: voice must pass unattenuated.
    let played2 = broadband_signal(SR * 2, 0x4444, 12000.0);
    let user_speech = broadband_signal(SR * 2, 0x5555, 8000.0);
    let heard2 = c.hear(&user_speech, &played2);
    assert_eq!(c.state(), EchoState::Headphones);
    assert!(heard2.signs.iter().all(|&s| (s - 1.0).abs() < 1e-6));
    assert_eq!(&heard2.voice[STEP..], &user_speech[..user_speech.len() - STEP]);
}

#[test]
fn failed_cancellation_never_misclassified_as_headphones_or_bypassed() {
    let mut c = Canceller::new();
    // Run 8 seconds (well past LEARN=4s and past two 2s noise-floor rolling windows) so any
    // noise-floor inflation bug would be exposed.
    let len = SR * 8;
    let played = broadband_signal(len, 0x6666, 14000.0);
    // Simulate severe nonlinear distortion + extreme misalignment beyond AEC3's ~500ms search window
    // (1.2s uncorrelated speaker bleed) so linear AEC3 cannot cancel it.
    let bad_mic = broadband_signal(len, 0x9999, 10000.0);

    let mut signs_after_learn = Vec::new();
    let mut states_seen = Vec::new();
    let chunk = SR / 5; // 200ms
    for (idx, (m, p)) in bad_mic.chunks_exact(chunk).zip(played.chunks_exact(chunk)).enumerate() {
        let h = c.hear(m, p);
        let st = c.state();
        states_seen.push(st);
        if idx >= 22 {
            // After 4.4s (past LEARN = 4.0s).
            signs_after_learn.extend_from_slice(&h.signs);
        }
    }

    assert!(
        !states_seen.contains(&EchoState::Headphones),
        "loud misaligned/nonlinear speaker bleed MUST NEVER be classified as Headphones; states={states_seen:?}"
    );
    assert_eq!(
        c.state(),
        EchoState::Failed,
        "unconverged loud speaker bleed after LEARN must enter EchoState::Failed, stats={:?}",
        c.stats()
    );
    assert!(
        !signs_after_learn.is_empty() && signs_after_learn.iter().all(|&s| s <= 0.2),
        "in EchoState::Failed, signs must stay well below turns::MOSTLY (0.4), max={:?}",
        signs_after_learn.iter().copied().fold(0.0f32, f32::max)
    );
}

#[test]
fn converges_to_active_and_recovers_from_failed_when_alignment_restored() {
    // Part A: clean aligned linear echo (80ms = 1280 samples delay) converges directly to Active.
    let mut c_clean = Canceller::new();
    let played_a = broadband_signal(SR * 5, 0xAAAA, 14000.0);
    let mic_a = linear_echo(&played_a, 1280, 0.55, 0xBBBB);
    let heard_a = c_clean.hear(&mic_a, &played_a);
    assert_eq!(
        c_clean.state(),
        EchoState::Active,
        "aligned linear echo must converge to Active, stats={:?}",
        c_clean.stats()
    );
    // Residual voice power in the last second should be heavily attenuated relative to raw mic echo.
    let raw_tail_rms = rms(&mic_a[SR * 4..]);
    let voice_tail_rms = rms(&heard_a.voice[SR * 4..]);
    assert!(
        voice_tail_rms < raw_tail_rms * 0.35,
        "expected strong echo suppression once Active: raw_rms={raw_tail_rms:.1}, voice_rms={voice_tail_rms:.1}"
    );

    // Part B: start with 5s of unaligned/nonlinear playback -> enters Failed, then switch to aligned
    // linear echo for 5s -> must smoothly recover to Active without recreating Canceller.
    let mut c = Canceller::new();
    let played_bad = broadband_signal(SR * 5, 0xCCCC, 14000.0);
    let mic_bad = broadband_signal(SR * 5, 0xDDDD, 9000.0);
    let _ = c.hear(&mic_bad, &played_bad);
    assert_eq!(
        c.state(),
        EchoState::Failed,
        "should enter Failed after 5s of unaligned bleed, stats={:?}",
        c.stats()
    );

    let played_good = broadband_signal(SR * 5, 0xEEEE, 14000.0);
    let mic_good = linear_echo(&played_good, 1280, 0.55, 0xFFFF);
    let _ = c.hear(&mic_good, &played_good);
    assert_eq!(
        c.state(),
        EchoState::Active,
        "Canceller must smoothly recover from Failed back to Active once echo becomes cancellable, stats={:?}",
        c.stats()
    );
}
