//! Each desktop service test owns its own message bus, separate from the login session.
use std::{
    io::{BufRead, BufReader},
    process::{Child, Command, Stdio},
};

pub(crate) struct Bus(Child);

impl Drop for Bus {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub(crate) fn private_bus() -> std::io::Result<(Bus, String)> {
    let mut bus = Bus(Command::new("dbus-daemon")
        .args(["--session", "--nofork", "--print-address=1", "--address=unix:tmpdir=/tmp"])
        .stdout(Stdio::piped())
        .spawn()?);
    let mut address = String::new();
    BufReader::new(bus.0.stdout.take().unwrap()).read_line(&mut address)?;
    assert!(address.starts_with("unix:"));
    Ok((bus, address))
}
