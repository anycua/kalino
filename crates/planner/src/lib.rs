//! The planners: what the model is told and asked, and what its replies come to as the core's decisions. The port of
//! Python's kalino/planner: brief (what every planner shares, and the Planner trait the runtime drives them by),
//! compact (a long conversation's older steps summarized), vlm (a Qwen model served on a machine of the user's own),
//! hosted (what the planners on hosted models share), claude (Anthropic's Messages API), chatgpt (the ChatGPT plan's
//! Responses API, and any chat API).

pub mod brief;
pub mod compact;
pub mod vlm;
pub mod hosted;
pub mod claude;
pub mod chatgpt;
