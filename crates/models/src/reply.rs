//! A hosted model as a planner asks it, the same for every provider: what its client offers (Client), its reply to
//! one request with its items as they came and what it took, and what its refusals mean (Error).

use std::fmt;

use serde_json::{Map, Value};

use crate::api;
use crate::spend::{Ledger, Refusal, Refused};

/// What a request holds, by name, each API its own: the conversation, the tools, how to think (Claude's system,
/// messages, thinking, max_tokens; the Responses API's instructions and items; both tools and effort).
pub type Asked = Map<String, Value>;

/// A piece of a reply as it comes: of its words; or of its call `at`, the call's place among the reply's calls (from 0,
/// one after another as the reply has them): the call's name, where the API says it first, or a piece of its arguments
/// (JSON). The pieces of two calls may come mixed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Piece<'a> {
    Text(&'a str),
    Tool(usize, &'a str),
    Call(usize, &'a str),
}

impl<'a> Piece<'a> {
    /// What it is a piece of, as the trace and the tests name it ("text", "tool" or "call"), and the piece.
    pub fn named(&self) -> (&'static str, &'a str) {
        match *self {
            Piece::Text(p) => ("text", p),
            Piece::Tool(_, p) => ("tool", p),
            Piece::Call(_, p) => ("call", p),
        }
    }
}

/// What hears a reply as it comes, a piece at a time.
pub type Grew<'a> = &'a (dyn Fn(Piece) + Sync);

/// A hosted model's client (claude, chatgpt, chat).
pub trait Client: Send + Sync {
    fn disconnect(&self) {}
    fn model(&self) -> &str;
    /// Where it is asked; "" for its maker's own.
    fn url(&self) -> &str;
    /// What its calls are counted against; None where none is paid for.
    fn ledger(&self) -> Option<&Ledger>;
    /// One request. `stop` is set once it is given up; `grew` hears the reply as it comes.
    fn send(&self, asked: &Asked, stop: Option<&api::Stop>, grew: Option<Grew>) -> Result<Reply, Error>;
    /// A summary of the conversation a request held: the reply, and what goes first in the requests after it in the
    /// conversation's place ([] when no whole summary came).
    fn compact(&self, asked: &Asked) -> Result<(Reply, Vec<Value>), Error>;
    /// Opens a connection in the background, for a request about to come.
    fn connect(&self);
    /// Whether its replies come in pieces, told as they come (send's grew). False for one whose replies may come whole.
    fn pieces(&self) -> bool {
        false
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Reply {
    pub content: Vec<Value>,     // the reply's blocks or items as they came (they go back unchanged in the next request)
    pub stop: String,            // why it ended: end_turn, tool_use, max_tokens, refusal, completed, incomplete ...
    pub input_tokens: i64,       // prompt tokens neither read from the cache nor written to it
    pub cache_write: i64,
    pub cache_read: i64,
    pub output_tokens: i64,
    pub cost: f64,               // US dollars (0 when a subscription pays)
    pub seconds: f64,
    pub first: f64,              // seconds until the first block of the reply began
    pub request_id: String,
    pub model: String,           // the model that answered, as the API names it
    /// The reply asked for before this one in its place, and so on back: one whose thinking was cut off at the cap
    /// (stop OVERTHOUGHT, its tokens and cost estimated), then, asked for without the newest screenshot, one that named
    /// no clear target without it (stop UNSURE). None for a reply asked for once.
    pub before: Option<Box<Reply>>,
}

impl Reply {
    pub fn prompt_tokens(&self) -> i64 {
        self.input_tokens + self.cache_write + self.cache_read
    }
}

pub const CUT_SHORT: [&str; 3] = ["length", "max_tokens", "max_output_tokens"];   // a reply's stop when out of tokens
/// A reply's stop when its thinking ran to the cap and it was cut off there, before its words or calls began.
pub const OVERTHOUGHT: &str = "overthought";
/// A reply's stop when it was asked for without the newest screenshot and named no clear target for what it does: it
/// was asked for again with the screenshot.
pub const UNSURE: &str = "unsure";
pub const EFFORTS: [&str; 7] = ["none", "minimal", "low", "medium", "high", "xhigh", "max"];   // least to most
/// The effort a planner asks for the least thinking a model takes with (its think "off"); where an API switches
/// thinking off (chat's SWITCHED), it is off.
pub const LEAST: &str = "minimal";

/// The reasoning effort to ask for once a model has turned `asked` down, from the ones its refusal names ("...
/// Supported values are: 'low', 'medium', 'high', 'xhigh', and 'max'."): for "minimal", which asks for as little as
/// there is, the least of them; else the nearest one up (the most, when none is up). "" when the refusal names none.
pub fn effort_instead(refusal: &str, asked: &str) -> String {
    let named = refusal.split_once("upported values are:").map_or("", |(_, after)| after);
    let took: Vec<&str> = EFFORTS.into_iter().filter(|e| named.contains(&format!("'{e}'"))).collect();
    let Some(at) = EFFORTS.iter().position(|e| *e == asked) else { return String::new() };
    if took.is_empty() {
        return String::new();
    }
    if asked == "minimal" {
        return took[0].into();
    }
    let up = took.iter().find(|e| EFFORTS.iter().position(|x| x == *e).unwrap_or(0) >= at);
    up.unwrap_or(&took[took.len() - 1]).to_string()
}

/// The API turned the account down: `why` is "credit" (nothing left to spend) or "key" (a key it does not take).
/// Asking again changes nothing, so the session stops.
#[derive(Clone, Debug, PartialEq)]
pub struct AccountError {
    pub why: String,
    pub message: String,
}

pub const CREDIT_CODES: [&str; 2] = ["insufficient_quota", "credit_balance_exhausted"];   // OpenAI's, on a 429
pub const CREDIT_WORDS: [&str; 3] = ["credit balance", "insufficient balance", "no credits"];   // Anthropic, DeepSeek, OpenAI

/// What an API's error says about the account, when it says something: 401 and 403 the key; 402, a credit code or
/// words about credit, the credit. A 429 that is only too many requests at once says nothing about it.
pub fn account_error(status: u16, code: &str, message: &str) -> Option<AccountError> {
    let said = |why: &str| Some(AccountError { why: why.into(), message: message.into() });
    if status == 401 || status == 403 {
        return said("key");
    }
    let lower = message.to_lowercase();
    if status == 402 || CREDIT_CODES.contains(&code) || CREDIT_WORDS.iter().any(|w| lower.contains(w)) {
        return said("credit");
    }
    None
}

/// What becomes of a request no reply came of.
#[derive(Clone, Debug)]
pub enum Error {
    /// The request's own fate: the API's error answer, never sent, no answer in time, cut off, given up.
    Api(api::Error),
    /// The ledger would not have the call made.
    Spend(Refused),
    /// The API turned the account down.
    Account(AccountError),
    /// The ChatGPT plan refused the request: OpenAI's error code (not eligible, usage limit, ...) and its words.
    Plan { code: String, message: String },
    /// Not signed in with ChatGPT, or the sign-in did not complete.
    SignIn(String),
}

impl Error {
    /// The API's error answer, when that is what this is.
    pub fn api(&self) -> Option<&api::ApiError> {
        match self {
            Error::Api(api::Error::Api(e)) => Some(e),
            _ => None,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Api(e) => e.fmt(f),
            Error::Spend(r) => r.fmt(f),
            Error::Account(a) => write!(f, "{}: {}", a.why, a.message),
            Error::Plan { code, message } => write!(f, "{code}: {message}"),
            Error::SignIn(s) => f.write_str(s),
        }
    }
}

impl std::error::Error for Error {}

impl From<api::Error> for Error {
    fn from(e: api::Error) -> Error {
        Error::Api(e)
    }
}

impl From<Refused> for Error {
    fn from(r: Refused) -> Error {
        Error::Spend(r)
    }
}

impl Refusal for Error {
    fn refused(&self) -> bool {
        matches!(self, Error::Api(e) if e.refused())
    }
}

/// An API's error as the account's when it says something about it, else as it came.
pub fn as_account(e: Error) -> Error {
    match &e {
        Error::Api(api::Error::Api(a)) => match account_error(a.status, &a.code, &a.to_string()) {
            Some(account) => Error::Account(account),
            None => e,
        },
        _ => e,
    }
}
