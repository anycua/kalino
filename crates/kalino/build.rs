// Both Windows executables ship the same icon and use the same SDK discovery.
#[path = "../../client/win/build.rs"]
mod icon;

fn main() {
    icon::main();
}
