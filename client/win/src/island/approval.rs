//! Inline approval card pure logic: parses structured `{"ask": {...}}` payloads from core,
//! enforces 400ms anti-accidental-click arming guard, 600ms hold-to-confirm for destructive actions
//! (`delete`/`pay`/`shell`), single-click confirm for `send`, never auto-dismisses, never handles Enter.

use crate::lang;
use crate::wire::Json;
use serde_json::{json, Value};

/// Safety delay after card appearance during which clicks/holds are ignored to prevent misclicks.
pub const ARM_GUARD_SECS: f64 = 0.40;
/// Hold duration required to confirm high-impact actions (`delete`, `pay`, `shell`).
pub const HOLD_DURATION_SECS: f64 = 0.60;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApprovalKind {
    Send,
    Delete,
    Pay,
    Shell,
    Other(String),
}

impl ApprovalKind {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "send" => ApprovalKind::Send,
            "delete" => ApprovalKind::Delete,
            "pay" => ApprovalKind::Pay,
            "shell" => ApprovalKind::Shell,
            other => ApprovalKind::Other(other.to_string()),
        }
    }

    /// Destructive/irreversible kinds require a 600ms press-and-hold fill confirmation.
    pub fn requires_hold(&self) -> bool {
        matches!(self, ApprovalKind::Delete | ApprovalKind::Pay | ApprovalKind::Shell)
    }

    /// Specific action verb displayed on the primary button.
    pub fn confirm_verb(&self) -> String {
        match self {
            ApprovalKind::Send => lang::tr("Send", &[]),
            ApprovalKind::Delete => lang::tr("Hold to delete", &[]),
            ApprovalKind::Pay => lang::tr("Hold to pay", &[]),
            ApprovalKind::Shell => lang::tr("Hold to run", &[]),
            ApprovalKind::Other(_) => lang::tr("Allow", &[]),
        }
    }

    pub fn badge_label(&self) -> String {
        match self {
            ApprovalKind::Send => lang::tr("Confirm send", &[]),
            ApprovalKind::Delete => lang::tr("Confirm delete", &[]),
            ApprovalKind::Pay => lang::tr("Confirm payment", &[]),
            ApprovalKind::Shell => lang::tr("Confirm command", &[]),
            ApprovalKind::Other(_) => lang::tr("Needs confirmation", &[]),
        }
    }
}

/// Structured approval request delivered via `POST /show {"ask": {...}}`.
#[derive(Clone, Debug, PartialEq)]
pub struct ApprovalCard {
    pub id: String,
    pub kind: ApprovalKind,
    pub why: String,
    pub target: String,
    pub preview: String,
    pub shown_at: f64,
}

impl ApprovalCard {
    pub fn same_request(&self, other: &Self) -> bool {
        self.id == other.id && self.kind == other.kind && self.why == other.why
            && self.target == other.target && self.preview == other.preview
    }

    /// Preserve the generation only for an uninterrupted, identical retransmission.
    pub fn update(slot: &mut Option<Self>, next: Option<Self>) {
        if !matches!((&*slot, &next), (Some(a), Some(b)) if a.same_request(b)) {
            *slot = next;
        }
    }

    pub fn consume(slot: &mut Option<Self>, expected: &Self) -> bool {
        if slot.as_ref() != Some(expected) {
            return false;
        }
        *slot = None;
        true
    }

    /// Parses `ask` JSON value. Returns `None` when `ask` is `null` or lacks a non-empty `id`.
    pub fn from_value(v: &Value, now: f64) -> Option<Self> {
        let obj = v.as_object()?;
        let id = obj.get("id").and_then(Value::as_str)?.trim();
        if id.is_empty() {
            return None;
        }
        let kind = ApprovalKind::parse(obj.get("kind").and_then(Value::as_str).unwrap_or(""));
        let why = obj
            .get("why")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let target = obj
            .get("target")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let preview = obj
            .get("preview")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        Some(Self {
            id: id.to_string(),
            kind,
            why,
            target,
            preview,
            shown_at: now,
        })
    }

    pub fn requires_hold(&self) -> bool {
        self.kind.requires_hold()
    }

    pub fn is_armed(&self, now: f64) -> bool {
        now - self.shown_at >= ARM_GUARD_SECS
    }

    pub fn arm_remaining(&self, now: f64) -> f64 {
        (ARM_GUARD_SECS - (now - self.shown_at)).max(0.0)
    }

    /// Builds the inbox event `{"kind": "answer", "id": ..., "yes": true|false}`.
    pub fn answer_event(&self, yes: bool) -> Json {
        match json!({
            "kind": "answer",
            "id": self.id,
            "yes": yes,
        }) {
            Value::Object(m) => m,
            _ => Json::new(),
        }
    }

    /// Clean human-readable subtitle combining target and compact preview.
    pub fn detail_line(&self) -> String {
        let preview = compact_preview(&self.preview);
        match (self.target.is_empty(), preview.is_empty()) {
            (false, false) => format!("{} · {}", self.target, preview),
            (false, true) => self.target.clone(),
            (true, false) => preview,
            (true, true) => String::new(),
        }
    }
}

fn compact_preview(raw: &str) -> String {
    let s = raw.trim();
    if s.is_empty() || s == "{}" {
        return String::new();
    }
    // Extract concise value when preview is a JSON object like {"text": "...", "command": "..."}.
    if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(s) {
        for key in ["command", "text", "label", "url", "path", "app", "combo"] {
            if let Some(val) = map.get(key).and_then(Value::as_str) {
                let t = val.trim();
                if !t.is_empty() {
                    return t.to_string();
                }
            }
        }
    }
    s.to_string()
}

/// Outcome of an inline approval pointer interaction or animation tick.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApprovalOutcome {
    None,
    /// Click arrived within the initial 400ms safety guard and was safely dropped.
    BlockedByArmGuard,
    /// User confirmed (single click for `send`, or completed 600ms hold for destructive kinds).
    Confirmed(String),
    /// User explicitly denied / cancelled.
    Denied(String),
}

/// Stateful interaction tracker for the active approval card.
#[derive(Clone, Debug, Default)]
pub struct ApprovalTracker {
    card: Option<ApprovalCard>,
    visible_since: Option<f64>,
    confirm_pressed: bool,
    hold_started: Option<f64>,
}

impl ApprovalTracker {
    pub fn card(&self) -> Option<&ApprovalCard> {
        self.card.as_ref()
    }

    pub fn is_active(&self) -> bool {
        self.card.is_some()
    }

    /// The source preserves the timestamp for identical, uninterrupted requests.
    pub fn set_card(&mut self, next: Option<ApprovalCard>) {
        if self.card != next {
            self.cancel_press();
            self.visible_since = next.as_ref().map(|c| c.shown_at);
            self.card = next;
        }
    }

    pub fn start_guard(&mut self, now: f64) {
        self.cancel_press();
        self.visible_since = Some(now);
    }

    pub fn arm_remaining(&self, now: f64) -> f64 {
        self.visible_since.map_or(0.0, |t| (t + ARM_GUARD_SECS - now).max(0.0))
    }

    pub fn clear(&mut self) {
        self.card = None;
        self.visible_since = None;
        self.confirm_pressed = false;
        self.hold_started = None;
    }

    pub fn is_armed(&self, now: f64) -> bool {
        self.is_active() && self.visible_since.is_some_and(|t| now >= t + ARM_GUARD_SECS)
    }

    pub fn is_holding(&self) -> bool {
        self.hold_started.is_some()
    }

    /// Current hold fill progress in `0.0..=1.0`.
    pub fn hold_progress(&self, now: f64) -> f64 {
        let Some(start) = self.hold_started else {
            return 0.0;
        };
        ((now - start) / HOLD_DURATION_SECS).clamp(0.0, 1.0)
    }

    /// Mouse down on the primary confirm button.
    pub fn on_confirm_down(&mut self, now: f64) -> ApprovalOutcome {
        let Some(card) = &self.card else {
            return ApprovalOutcome::None;
        };
        if !self.is_armed(now) {
            return ApprovalOutcome::BlockedByArmGuard;
        }
        self.confirm_pressed = true;
        if card.requires_hold() {
            self.hold_started = Some(now);
        }
        ApprovalOutcome::None
    }

    /// Mouse up on or off the primary confirm button.
    pub fn on_confirm_up(&mut self, over_button: bool, now: f64) -> ApprovalOutcome {
        let was_pressed = self.confirm_pressed;
        self.confirm_pressed = false;
        let Some(card) = &self.card else {
            self.hold_started = None;
            return ApprovalOutcome::None;
        };
        if !was_pressed {
            self.hold_started = None;
            return ApprovalOutcome::None;
        }
        if !self.is_armed(now) {
            self.hold_started = None;
            return ApprovalOutcome::BlockedByArmGuard;
        }
        if card.requires_hold() {
            let done = over_button && self.hold_progress(now) >= 1.0;
            self.hold_started = None;
            if done {
                let id = card.id.clone();
                self.clear();
                return ApprovalOutcome::Confirmed(id);
            }
            return ApprovalOutcome::None;
        }
        if over_button {
            let id = card.id.clone();
            self.clear();
            return ApprovalOutcome::Confirmed(id);
        }
        ApprovalOutcome::None
    }

    /// Cancels an active press/hold (e.g. pointer dragged off button or capture lost).
    pub fn cancel_press(&mut self) {
        self.confirm_pressed = false;
        self.hold_started = None;
    }

    /// Animation tick: automatically fires confirmation the moment a 600ms hold completes.
    pub fn tick(&mut self, now: f64) -> ApprovalOutcome {
        if let Some(card) = &self.card {
            if card.requires_hold() && self.hold_started.is_some() && self.hold_progress(now) >= 1.0 {
                let id = card.id.clone();
                self.clear();
                return ApprovalOutcome::Confirmed(id);
            }
        }
        ApprovalOutcome::None
    }

    /// Click on the deny/cancel button.
    pub fn on_deny_click(&mut self, now: f64) -> ApprovalOutcome {
        let Some(card) = &self.card else {
            return ApprovalOutcome::None;
        };
        if !self.is_armed(now) {
            return ApprovalOutcome::BlockedByArmGuard;
        }
        let id = card.id.clone();
        self.clear();
        ApprovalOutcome::Denied(id)
    }
}
