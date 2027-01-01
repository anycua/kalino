//! Run a compositor and the real sender over a private Unix socket pair.
use super::*;
use reis::{
    eis::{self, Request},
    handshake::EisHandshaker,
};
use rustix::fs::{memfd_create, MemfdFlags};
use std::{cell::Cell, fs::File, io::Write, os::fd::AsFd, thread, time::Instant};

fn stream() -> Stream {
    Stream { node: 17, position: Some((-400, 50)), size: (400, 300), mapping_id: Some("shared".into()) }
}

#[test]
fn mapping_id_takes_precedence_over_geometry() {
    let mut s = stream();
    let r = Region { x: 800, y: 100, width: 400, height: 300, mapping_id: Some("other".into()), scale: 2. };
    s.position = Some((800, 100));
    assert!(!matches_stream(&s, &r));
    s.mapping_id = None;
    assert!(matches_stream(&s, &r));
    s.position = None;
    assert!(!matches_stream(&s, &r));
    s.position = Some((799, 100));
    assert!(!matches_stream(&s, &r));
    assert!(coordinate(1f64.next_down(), 800, 400).unwrap() < 1200.);
}

// The sender may synchronize at startup and around key changes. Reply before
// waiting for the next input event, or the two sides would wait for each other.
fn request(ctx: &eis::Context, before_reply: impl Fn()) -> Request {
    loop {
        match ctx.pending_request() {
            Some(PendingRequestResult::Request(Request::Connection(
                _,
                eis::connection::Request::Sync { callback },
            ))) => {
                before_reply();
                callback.done(0);
                ctx.flush().unwrap();
            }
            Some(PendingRequestResult::Request(req)) => return req,
            Some(_) => panic!("malformed EI request"),
            None => {
                let timeout = Duration::from_secs(2).try_into().unwrap();
                assert_eq!(poll(&mut [PollFd::new(ctx, PollFlags::IN)], Some(&timeout)).unwrap(), 1);
                ctx.read().unwrap();
            }
        }
    }
}

fn bind(ctx: &eis::Context) -> (eis::Connection, eis::Seat) {
    let mut handshake = EisHandshaker::new(ctx, 1);
    let connection = loop {
        if let Some(response) = handshake.handle_request(request(ctx, || {})).unwrap() {
            break response.connection;
        }
    };
    let seat = connection.seat(1);
    let caps = ["ei_pointer_absolute", "ei_keyboard", "ei_button", "ei_scroll", "ei_pointer", "ei_text"];
    for (n, name) in caps.into_iter().enumerate() {
        seat.capability(1 << n, name);
    }
    seat.done();
    ctx.flush().unwrap();
    assert!(matches!(request(ctx, || {}), Request::Seat(_, eis::seat::Request::Bind { capabilities: 15 })));
    (connection, seat)
}

#[test]
fn closed_before_handshake() {
    let (client, server) = UnixStream::pair().unwrap();
    drop(server);
    assert!(Eis::connect(client.into(), &stream(), Arc::default()).is_err());
}

#[test]
fn disconnected_while_waiting_for_devices() {
    let (client, server) = UnixStream::pair().unwrap();
    let sender = thread::spawn(move || Eis::connect(client.into(), &stream(), Arc::default()).is_err());
    let ctx = eis::Context::new(server).unwrap();
    let (connection, _) = bind(&ctx);
    connection.disconnected(1, eis::connection::DisconnectReason::Disconnected, None);
    ctx.flush().unwrap();
    assert!(sender.join().unwrap());
}

#[test]
#[ignore = "requires libxkbcommon.so.0"]
fn simulated_compositor() {
    let (client, server) = UnixStream::pair().unwrap();
    let sender = thread::spawn(move || {
        let input = Eis::connect(client.into(), &stream(), Arc::default()).unwrap();
        assert!(!input.closed());
        assert!(input.motion(1., 0.).is_err());
        assert!(input.motion(f64::NAN, 0.).is_err());
        input.motion(0.5, 0.25).unwrap();
        for down in [true, false] {
            input.button(272, down).unwrap();
        }
        input.scroll(0, -2).unwrap();
        input.scroll(1, 1).unwrap();
        assert!(input.preflight("az").is_err());
        input.preflight("aA").unwrap();
        input.key(key::a, true).unwrap();
        input.sync().unwrap(); // receive the compositor's Shift press before releasing it
        input.key(key::a, false).unwrap();
        input.key(key::A, true).unwrap();
        input.key(key::A, false).unwrap();
        input.button(273, true).unwrap();
        let end = Instant::now() + Duration::from_secs(2);
        while !input.closed() {
            assert!(Instant::now() < end, "device pause did not stop the sender");
            thread::sleep(Duration::from_millis(1));
        }
        assert!(input.motion(0.5, 0.25).is_err());
        assert!(input.button(272, true).is_err());
    });

    let ctx = eis::Context::new(server).unwrap();
    let (_connection, seat) = bind(&ctx);
    let dev = seat.device(3);
    dev.device_type(eis::device::DeviceType::Virtual);
    let keyboard = dev.interface::<eis::Keyboard>(1);
    let map = br#"xkb_keymap {
      xkb_keycodes "k" { minimum=8; maximum=255; <AC01>=38; <LFSH>=51; };
      xkb_types "t" { type "ALPHABETIC" {
          modifiers=Shift+Lock; map[Shift]=Level2; map[Lock]=Level2; map[Shift+Lock]=Level1;
      }; };
      xkb_compatibility "c" {};
      xkb_symbols "s" { key <AC01>{type="ALPHABETIC", [a,A]}; key <LFSH>{[Shift_L]}; };
    };"#;
    let mut fd = File::from(memfd_create("keymap", MemfdFlags::CLOEXEC).unwrap());
    fd.write_all(map).unwrap();
    keyboard.keymap(eis::keyboard::KeymapType::Xkb, map.len() as u32, fd.as_fd());
    dev.interface::<eis::Scroll>(1);
    dev.interface::<eis::Button>(1);
    let pointer = dev.interface::<eis::PointerAbsolute>(1);
    dev.region_mapping_id("other");
    dev.region(0, 0, 800, 600, 1.);
    dev.region_mapping_id("shared");
    dev.region(800, 100, 800, 600, 2.);
    dev.done();
    keyboard.modifiers(1, 0, 2, 0, 0); // Caps Lock already on
    dev.resumed(2);
    ctx.flush().unwrap();

    let release = Cell::new(false);
    let next = || {
        request(&ctx, || {
            if release.replace(false) {
                keyboard.modifiers(4, 0, 2, 0, 0);
            }
        })
    };
    let frame = || assert!(matches!(next(), Request::Device(_, eis::device::Request::Frame { .. })));
    assert!(matches!(next(), Request::Device(_, eis::device::Request::StartEmulating { .. })));
    assert!(matches!(next(), Request::PointerAbsolute(id,
        eis::pointer_absolute::Request::MotionAbsolute { x: 1200., y: 250. }) if id == pointer));
    frame();
    for expected in [ButtonState::Press, ButtonState::Released] {
        assert!(matches!(next(), Request::Button(_, eis::button::Request::Button { button: 272, state })
            if state == expected));
        frame();
    }
    for expected in [(0, -240), (120, 0)] {
        assert!(matches!(next(), Request::Scroll(_, eis::scroll::Request::ScrollDiscrete { x, y })
            if (x, y) == expected));
        frame();
    }
    // Lowercase requires Shift, mapped here to a nonstandard evdev code.
    let stroke = |want, expected| {
        assert!(matches!(next(), Request::Keyboard(_, eis::keyboard::Request::Key { key, state })
            if key == want && state == expected));
    };
    stroke(43, KeyState::Press);
    stroke(30, KeyState::Press);
    frame();
    keyboard.modifiers(3, 1, 2, 0, 0);
    ctx.flush().unwrap();
    stroke(30, KeyState::Released);
    stroke(43, KeyState::Released);
    frame();
    // Delay the report for Shift-up until the next sync. The sender must
    // distinguish this stale report from an external key held by the user.
    release.set(true);
    for state in [KeyState::Press, KeyState::Released] {
        stroke(30, state);
        frame();
    }
    assert!(!release.get());
    assert!(matches!(
        next(),
        Request::Button(_, eis::button::Request::Button { button: 273, state: ButtonState::Press })
    ));
    frame();
    dev.paused(5);
    ctx.flush().unwrap();
    sender.join().unwrap();
}
