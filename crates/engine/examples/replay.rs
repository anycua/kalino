//! Sessions recorded from Python's core, one a line on standard input, each read and written back as the protocol
//! writes it, then replayed through this core in the language it was recorded in: how many went alike, and the first
//! difference of each that did not. Many random sessions at once come from the recorder's fuzzing, piped in:
//!
//!     … | cargo run --release --example replay

use kalino_engine::recorded;
use std::io::BufRead;

fn main() {
    let (mut sessions, mut events, mut differing) = (0usize, 0usize, 0usize);
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else { break };
        let checked = recorded::read(&line).map_err(|e| e.to_string()).and_then(|s| {
            events += s.steps.len();
            recorded::written_back(&s).map_err(|d| d.to_string())?;
            kalino_base::lang::use_language(&s.lang);
            recorded::replay(&s, &mut recorded::core_of(&s)).map(|_| ()).map_err(|d| d.to_string())
        });
        sessions += 1;
        if let Err(why) = checked {
            differing += 1;
            if differing <= 20 {
                eprintln!("{why}");
            }
        }
        if sessions % 10_000 == 0 {
            eprintln!("{sessions} sessions, {events} events, {differing} differing");
        }
    }
    println!("{sessions} sessions, {events} events, {differing} differing");
    std::process::exit(i32::from(differing > 0));
}
