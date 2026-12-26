//! Deterministic short-command parser and executor.
//!
//! Only invoked on complete, confirmed utterances (`Speech { final: true }` or `Typed`) when the
//! core is idle and not awaiting approval/choice. Compound sentences, negations, conditionals,
//! questions, and ambiguous phrasing always return `None` and fall through to the planner.

use kalino_base::protocol::{Action, Json};
use kalino_desktop::drive::Desktop;
use kalino_desktop::media::{self, ControlOutcome, MediaIntent, VolumeIntent};
use serde_json::Value;
use std::time::Instant;

/// Maximum character length considered eligible for a deterministic short command.
const MAX_CMD_CHARS: usize = 28;
/// Default scroll notches for normal vertical scrolling.
const DEFAULT_SCROLL_NOTCHES: i32 = 6;
/// Large scroll notches for "scroll to bottom" / "scroll to top".
const EDGE_SCROLL_NOTCHES: i32 = 30;

/// Supported unambiguous short commands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FastCmd {
    MediaPause,
    MediaResume,
    MediaNext,
    MediaPrev,
    Scroll { down: bool, amount: i32 },
    VolumeMute { mute: Option<bool> },
    VolumeStep { up: bool },
}

impl FastCmd {
    pub fn kind_name(self) -> &'static str {
        match self {
            Self::MediaPause => "media_pause",
            Self::MediaResume => "media_resume",
            Self::MediaNext => "media_next",
            Self::MediaPrev => "media_prev",
            Self::Scroll { .. } => "scroll",
            Self::VolumeMute { .. } => "volume_mute",
            Self::VolumeStep { .. } => "volume_step",
        }
    }

    pub fn action_label(self) -> &'static str {
        match self {
            Self::MediaPause => "暂停媒体播放",
            Self::MediaResume => "继续媒体播放",
            Self::MediaNext => "切换到下一首",
            Self::MediaPrev => "切换到上一首",
            Self::Scroll { down: true, amount } if amount >= EDGE_SCROLL_NOTCHES => "滑到底部",
            Self::Scroll { down: false, amount } if amount >= EDGE_SCROLL_NOTCHES => "回到顶部",
            Self::Scroll { down: true, .. } => "向下滚动",
            Self::Scroll { down: false, .. } => "向上滚动",
            Self::VolumeMute { mute: Some(true) } => "开启静音",
            Self::VolumeMute { mute: Some(false) } => "取消静音",
            Self::VolumeMute { mute: None } => "切换静音",
            Self::VolumeStep { up: true } => "调大音量",
            Self::VolumeStep { up: false } => "调小音量",
        }
    }

    pub fn args_json(self) -> Json {
        let (key, value) = match self {
            Self::MediaPause => ("action", Value::from("pause")),
            Self::MediaResume => ("action", Value::from("resume")),
            Self::MediaNext => ("action", Value::from("next")),
            Self::MediaPrev => ("action", Value::from("prev")),
            Self::Scroll { down, amount } => {
                // Kalino protocol: positive amount scrolls up, negative scrolls down.
                let magnitude = amount.saturating_abs();
                ("amount", Value::from(if down { -magnitude } else { magnitude }))
            }
            Self::VolumeMute { mute } => ("mute", Value::from(mute)),
            Self::VolumeStep { up } => ("direction", Value::from(if up { "up" } else { "down" })),
        };
        [(key.to_owned(), value)].into_iter().collect()
    }
}

/// Outcome of attempting to execute a deterministic short command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FastCmdOutcome {
    Done {
        kind: String,
        args: Json,
        label: String,
        detail: String,
        reply: String,
        elapsed_ms: u64,
    },
    Fallback {
        reason: String,
    },
}

/// Execution backend for deterministic short commands; mockable for end-to-end engine tests.
pub trait FastCmdExecutor: Send + Sync {
    fn execute(&self, cmd: FastCmd, desktop: &dyn Desktop) -> FastCmdOutcome;
}

/// Default native executor using Windows GSMTC, Windows Core Audio, and direct `Desktop::execute`.
pub struct NativeFastCmdExecutor;

impl FastCmdExecutor for NativeFastCmdExecutor {
    fn execute(&self, cmd: FastCmd, desktop: &dyn Desktop) -> FastCmdOutcome {
        let started = Instant::now();
        let finish = |outcome| match outcome {
            ControlOutcome::Done { reply, detail, elapsed_ms } => FastCmdOutcome::Done {
                kind: cmd.kind_name().into(), args: cmd.args_json(), label: cmd.action_label().into(),
                detail, reply, elapsed_ms,
            },
            ControlOutcome::Fallback { reason } => FastCmdOutcome::Fallback { reason },
        };
        match cmd {
            FastCmd::MediaPause | FastCmd::MediaResume | FastCmd::MediaNext | FastCmd::MediaPrev => {
                let intent = match cmd {
                    FastCmd::MediaPause => MediaIntent::Pause,
                    FastCmd::MediaResume => MediaIntent::Resume,
                    FastCmd::MediaNext => MediaIntent::Next,
                    FastCmd::MediaPrev => MediaIntent::Prev,
                    _ => unreachable!(),
                };
                let fg_hint = desktop
                    .focused()
                    .ok()
                    .map(|(_, app)| app)
                    .filter(|s| !s.trim().is_empty());
                finish(media::execute_media(intent, fg_hint.as_deref()))
            }
            FastCmd::VolumeMute { mute } => {
                let intent = match mute {
                    Some(true) => VolumeIntent::Mute,
                    Some(false) => VolumeIntent::Unmute,
                    None => VolumeIntent::ToggleMute,
                };
                finish(media::execute_volume(intent))
            }
            FastCmd::VolumeStep { up } => {
                let intent = if up { VolumeIntent::StepUp } else { VolumeIntent::StepDown };
                finish(media::execute_volume(intent))
            }
            FastCmd::Scroll { down, amount } => {
                let action = Action {
                    kind: "scroll".into(),
                    args: cmd.args_json(),
                    label: cmd.action_label().into(),
                    ..Action::default()
                };
                match desktop.execute(&action, false) {
                    Ok((status, info)) if status == "done" => {
                        let elapsed_ms = started.elapsed().as_millis() as u64;
                        let reply = if down && amount >= EDGE_SCROLL_NOTCHES {
                            "已滑到底部".into()
                        } else if !down && amount >= EDGE_SCROLL_NOTCHES {
                            "已回到顶部".into()
                        } else if down {
                            "已向下滚动".into()
                        } else {
                            "已向上滚动".into()
                        };
                        let detail = if info.is_empty() {
                            format!("desktop scroll amount={} ({elapsed_ms}ms)", action.args["amount"])
                        } else {
                            format!("{info} ({elapsed_ms}ms)")
                        };
                        FastCmdOutcome::Done {
                            kind: "scroll".into(),
                            args: action.args,
                            label: action.label,
                            detail,
                            reply,
                            elapsed_ms,
                        }
                    }
                    Ok((status, why)) => FastCmdOutcome::Fallback {
                        reason: format!("scroll_{status}:{why}"),
                    },
                    Err(err) => FastCmdOutcome::Fallback {
                        reason: format!("scroll_err:{err}"),
                    },
                }
            }
        }
    }
}

/// Chinese compound/conditional/negation markers that must always bypass deterministic matching.
const ZH_FORBIDDEN: &[&str] = &[
    // Compound / sequential / multi-step connectors
    "然后", "并且", "而且", "顺便", "顺手", "再帮", "接着", "之后", "以后", "完了", "同时",
    "还有", "以及", "另外", "再把", "再去", "再点", "再发", "再查", "再搜",
    // Conditionals / contrast / alternatives / causality
    "如果", "要是", "假如", "只要", "除非", "但是", "不过", "可是", "否则", "或者", "还是",
    "因为", "所以", "虽然", "哪怕", "万一",
    // Negations (note: "取消静音" is handled explicitly; "取消暂停" is rejected)
    "不要", "别", "不用", "不必", "不许", "不能", "不想", "没必要", "不是", "取消暂停",
    "别再", "先别", "先不要",
    // Non-media task verbs/nouns that could form complex intents
    "发给", "告诉", "截图", "搜索", "点赞", "收藏", "评论", "任务", "下载", "上传", "同步",
    "复制", "粘贴", "翻译", "微信", "标题",
];

/// English compound/conditional/negation words (matched on ASCII word boundaries).
const EN_FORBIDDEN_WORDS: &[&str] = &[
    "and", "then", "after", "before", "if", "unless", "but", "or", "while", "when", "because",
    "so", "don't", "dont", "not", "no", "never", "cancel", "without", "send", "copy", "open",
    "close", "download", "task",
];

const ZH_PREFIXES: &[&str] = &[
    "麻烦你帮我", "请你帮我", "麻烦帮我", "帮我先", "请你先", "麻烦你", "请帮我", "帮我",
    "给我", "麻烦", "请你", "那个", "现在", "立刻", "马上", "赶紧", "快点", "请", "嗯", "呃",
    "额", "哎", "诶", "喂", "嗨", "先",
];

const EN_PREFIXES: &[&str] = &[
    "could you please ", "can you please ", "would you please ", "could you ", "can you ",
    "would you ", "hey ", "hi ", "uh ", "um ", "please ", "pls ", "just ", "now ",
];

const ZH_SUFFIXES: &[&str] = &[
    "谢谢你", "谢谢", "谢了", "好不好", "行不行", "好吗", "行吗", "一会儿", "一会", "一下",
    "吧", "呀", "啊", "呢", "呗", "哈", "哦", "噢", "啦", "了", "嘛",
];

const EN_SUFFIXES: &[&str] = &[
    " thank you", " thanks", " please", " pls", " now", " a bit", " a little",
];

fn contains_ascii_word(haystack: &str, word: &str) -> bool {
    let bytes = haystack.as_bytes();
    let wlen = word.len();
    if wlen == 0 || bytes.len() < wlen {
        return false;
    }
    let mut start = 0;
    while let Some(pos) = haystack[start..].find(word) {
        let abs = start + pos;
        let left_ok = abs == 0 || !bytes[abs - 1].is_ascii_alphanumeric();
        let right_idx = abs + wlen;
        let right_ok = right_idx == bytes.len() || !bytes[right_idx].is_ascii_alphanumeric();
        if left_ok && right_ok {
            return true;
        }
        start = abs + 1;
    }
    false
}

fn trim_edge_punct(s: &str) -> &str {
    s.trim_matches(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '.' | '。' | '!' | '！' | ',' | '，' | '、' | '~' | '～' | '…' | ':' | '：' | '"' | '\'' | '“' | '”'
            )
    })
}

fn strip_politeness(raw_lower: &str) -> String {
    let mut s = trim_edge_punct(raw_lower);
    loop {
        let before = s;
        for p in ZH_PREFIXES {
            if let Some(rest) = s.strip_prefix(p) {
                let candidate = trim_edge_punct(rest);
                if !candidate.is_empty() {
                    s = candidate;
                    break;
                }
            }
        }
        for p in EN_PREFIXES {
            if let Some(rest) = s.strip_prefix(p) {
                let candidate = trim_edge_punct(rest);
                if !candidate.is_empty() {
                    s = candidate;
                    break;
                }
            }
        }
        for suf in ZH_SUFFIXES {
            if let Some(rest) = s.strip_suffix(suf) {
                let candidate = trim_edge_punct(rest);
                if !candidate.is_empty() {
                    s = candidate;
                    break;
                }
            }
        }
        for suf in EN_SUFFIXES {
            if let Some(rest) = s.strip_suffix(suf) {
                let candidate = trim_edge_punct(rest);
                if !candidate.is_empty() {
                    s = candidate;
                    break;
                }
            }
        }
        if s == before {
            break;
        }
    }
    // Collapse internal ASCII spaces while preserving exact wording.
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Parses a complete, confirmed user utterance into an unambiguous [`FastCmd`], or `None` if it
/// should be handled by the LLM planner.
pub fn parse(raw: &str) -> Option<FastCmd> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().count() > MAX_CMD_CHARS {
        return None;
    }
    // Reject questions and multi-clause separators up front.
    if trimmed.contains(['?', '？', ';', '；', '\n', '\r']) {
        return None;
    }

    let lower = trimmed.to_lowercase();

    // Reject compound sentences, conditionals, negations, and non-media multi-step intents.
    if ZH_FORBIDDEN.iter().any(|w| lower.contains(w)) {
        return None;
    }
    if EN_FORBIDDEN_WORDS.iter().any(|w| contains_ascii_word(&lower, w)) {
        return None;
    }

    let core = strip_politeness(&lower);
    if core.is_empty() {
        return None;
    }
    // Any remaining internal punctuation indicates multiple clauses (e.g. "暂停，点个赞").
    if core.contains([',', '，', '。', '、', '!', '！']) {
        return None;
    }

    match core.as_str() {
        // ---- Media pause ----
        "暂停"
        | "暂停下"
        | "暂停播放"
        | "暂停视频"
        | "暂停音乐"
        | "暂停歌"
        | "暂停歌曲"
        | "暂停音频"
        | "暂停电影"
        | "暂停剧"
        | "暂停一下视频"
        | "暂停一下音乐"
        | "暂停一下播放"
        | "停一下视频"
        | "停一下音乐"
        | "停一下播放"
        | "把视频暂停"
        | "把音乐暂停"
        | "把歌暂停"
        | "视频暂停"
        | "音乐暂停"
        | "播放暂停"
        | "pause"
        | "pause video"
        | "pause the video"
        | "pause music"
        | "pause the music"
        | "pause media"
        | "pause playback"
        | "pause audio"
        | "pause it"
        | "pause this" => Some(FastCmd::MediaPause),

        // ---- Media resume (intentionally does NOT capture bare "继续"/"continue") ----
        "继续播放"
        | "恢复播放"
        | "开始播放"
        | "继续播放视频"
        | "继续播放音乐"
        | "恢复播放视频"
        | "恢复播放音乐"
        | "播放视频"
        | "播放音乐"
        | "播放歌"
        | "播放歌曲"
        | "继续放"
        | "把视频继续播放"
        | "把音乐继续播放"
        | "视频继续播放"
        | "音乐继续播放"
        | "resume"
        | "resume video"
        | "resume the video"
        | "resume music"
        | "resume the music"
        | "resume media"
        | "resume playback"
        | "play video"
        | "play music"
        | "play media"
        | "unpause" => Some(FastCmd::MediaResume),

        // ---- Media next ----
        "下一首"
        | "下一曲"
        | "下一首歌"
        | "下一集"
        | "下一个视频"
        | "切下一首"
        | "换下一首"
        | "切歌"
        | "换一首"
        | "换首歌"
        | "跳到下一首"
        | "播下一首"
        | "播放下一首"
        | "下首歌"
        | "next song"
        | "next track"
        | "next video"
        | "skip track"
        | "skip song" => Some(FastCmd::MediaNext),

        // ---- Media previous ----
        "上一首"
        | "上一曲"
        | "上一首歌"
        | "上一集"
        | "上一个视频"
        | "切上一首"
        | "换上一首"
        | "回上一首"
        | "播上一首"
        | "播放上一首"
        | "上首歌"
        | "previous song"
        | "previous track"
        | "prev song"
        | "prev track"
        | "previous video"
        | "last song"
        | "last track" => Some(FastCmd::MediaPrev),

        // ---- Scroll down ----
        "往下滑"
        | "向下滑"
        | "往下滚"
        | "向下滚"
        | "往下滚动"
        | "向下滚动"
        | "往下翻"
        | "向下翻"
        | "往下翻页"
        | "向下翻页"
        | "再往下"
        | "再往下滑"
        | "再往下滚"
        | "再往下翻"
        | "再向下"
        | "下滑"
        | "下滚"
        | "下翻"
        | "往下面滑"
        | "往下面滚"
        | "scroll down"
        | "page down"
        | "scroll down more" => Some(FastCmd::Scroll {
            down: true,
            amount: DEFAULT_SCROLL_NOTCHES,
        }),

        // ---- Scroll up ----
        "往上滑"
        | "向上滑"
        | "往上滚"
        | "向上滚"
        | "往上滚动"
        | "向上滚动"
        | "往上翻"
        | "向上翻"
        | "往上翻页"
        | "向上翻页"
        | "再往上"
        | "再往上滑"
        | "再往上滚"
        | "再往上翻"
        | "再向上"
        | "上滑"
        | "上滚"
        | "上翻"
        | "往上面滑"
        | "往上面滚"
        | "scroll up"
        | "page up"
        | "scroll up more" => Some(FastCmd::Scroll {
            down: false,
            amount: DEFAULT_SCROLL_NOTCHES,
        }),

        // ---- Scroll to bottom ----
        "滑到底"
        | "滑到底部"
        | "滚到底"
        | "滚到底部"
        | "翻到底"
        | "翻到底部"
        | "拉到底"
        | "拉到底部"
        | "到底部"
        | "去底部"
        | "直接滑到底"
        | "scroll to bottom"
        | "scroll to the bottom"
        | "go to bottom" => Some(FastCmd::Scroll {
            down: true,
            amount: EDGE_SCROLL_NOTCHES,
        }),

        // ---- Scroll to top ----
        "回到顶部"
        | "滑到顶部"
        | "滑到顶"
        | "滚到顶部"
        | "滚到顶"
        | "翻到顶部"
        | "拉到顶部"
        | "拉到顶"
        | "回顶部"
        | "去顶部"
        | "到顶部"
        | "直接回到顶部"
        | "scroll to top"
        | "scroll to the top"
        | "back to top"
        | "go to top" => Some(FastCmd::Scroll {
            down: false,
            amount: EDGE_SCROLL_NOTCHES,
        }),

        // ---- Volume mute ----
        "静音"
        | "开启静音"
        | "打开静音"
        | "设成静音"
        | "设为静音"
        | "把声音关掉"
        | "关掉声音"
        | "关闭声音"
        | "关声音"
        | "声音关掉"
        | "声音静音"
        | "系统静音"
        | "电脑静音"
        | "mute"
        | "mute audio"
        | "mute sound"
        | "mute volume"
        | "mute system" => Some(FastCmd::VolumeMute { mute: Some(true) }),

        // ---- Volume unmute ----
        "取消静音"
        | "解除静音"
        | "关闭静音"
        | "退出静音"
        | "把声音打开"
        | "打开声音"
        | "开启声音"
        | "恢复声音"
        | "恢复音量"
        | "取消系统静音"
        | "unmute"
        | "unmute audio"
        | "unmute sound"
        | "unmute volume"
        | "unmute system" => Some(FastCmd::VolumeMute { mute: Some(false) }),

        // ---- Volume step up ----
        "声音大一点"
        | "声音大点"
        | "音量大一点"
        | "音量大点"
        | "调大声音"
        | "调大音量"
        | "声音调大"
        | "音量调大"
        | "声音调大一点"
        | "音量调大一点"
        | "把声音调大"
        | "把音量调大"
        | "把声音调大一点"
        | "把音量调大一点"
        | "大声一点"
        | "大声点"
        | "音量加"
        | "加音量"
        | "提高音量"
        | "增大音量"
        | "放大声音"
        | "声音放大一点"
        | "再大声一点"
        | "再大一点声音"
        | "volume up"
        | "turn up volume"
        | "turn up the volume"
        | "turn volume up"
        | "louder"
        | "increase volume"
        | "raise volume" => Some(FastCmd::VolumeStep { up: true }),

        // ---- Volume step down ----
        "声音小一点"
        | "声音小点"
        | "音量小一点"
        | "音量小点"
        | "调小声音"
        | "调小音量"
        | "声音调小"
        | "音量调小"
        | "声音调小一点"
        | "音量调小一点"
        | "把声音调小"
        | "把音量调小"
        | "把声音调小一点"
        | "把音量调小一点"
        | "小声一点"
        | "小声点"
        | "音量减"
        | "减音量"
        | "降低音量"
        | "减小音量"
        | "声音放小一点"
        | "再小声一点"
        | "再小一点声音"
        | "volume down"
        | "turn down volume"
        | "turn down the volume"
        | "turn volume down"
        | "quieter"
        | "softer"
        | "decrease volume"
        | "lower volume" => Some(FastCmd::VolumeStep { up: false }),

        _ => None,
    }
}
