//! What every part of the Kalino core shares, the Rust port of Python's kalino/base: JSON laid out as Python lays
//! it out (json), Python's str(), repr(), int() and == of a value (py), the names Python gives the exceptions a failure
//! is told by (exceptions), whose computer a host is (hosts), the file
//! lock every system has (locks), where things are kept (places), secrets in files of their own (vault), the user's
//! language (lang), a key's one name
//! (keys), the messages that cross a boundary (protocol), what users say to stop or go on and the lines the core
//! shows (lexicon), and screenshots compared, cut, resized and written (frames). The action table, the agent's wire format and its pictures are the agent crate's, used from there.
//!
//! The modules, each using only those above it.

pub mod json;
pub mod py;
pub mod exceptions;
pub mod hosts;
pub mod locks;
pub mod places;
pub mod vault;
pub mod lang;
pub mod keys;
pub mod protocol;
pub mod lexicon;
pub mod frames;
