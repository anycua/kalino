//! Exercise the wire types, including the portal's asynchronous Request.Response and FD transfer,
//! without connecting to the login session, asking for permissions, or sending real input.
use super::*;
use crate::test_bus::{private_bus, Bus};
use std::{thread, time::Instant};
use zbus::{blocking::MessageIterator, message::Type, zvariant::Fd};

const SESSION: &str = "/org/freedesktop/portal/desktop/session/mock/kalino";
const SCREEN: &str = "/org/freedesktop/portal/desktop/session/mock/screen";
const SHORTCUTS: &str = "org.freedesktop.portal.GlobalShortcuts";
const TRIGGER: &str = "CTRL+ALT+k";

fn streams() -> Value<'static> {
    let properties = Options::from([
        ("size", (1600i32, 900i32).into()),
        ("position", (-1600i32, 50i32).into()),
        ("mapping_id", "left".into()),
        ("pipewire-serial", 987u64.into()),
        ("source_type", MONITOR.into()),
    ]);
    Value::new(vec![(42u32, properties)])
}

#[test]
fn single_stream_mode_requires_one_stream_and_both_devices() {
    let stream = |start| monitors(start, false, false).map(|mut s| s.remove(0));
    let start = |devices: u32, streams: Value| {
        Results::from([("devices".into(), devices.into()), ("streams".into(), streams.try_to_owned().unwrap())])
    };
    assert!(stream(start(1, streams())).is_err());
    assert!(stream(start(2, streams())).is_err());
    assert_eq!(
        stream(start(3, Value::new(Vec::<(u32, Options)>::new()))).err().unwrap().to_string(),
        tr(NO_SCREEN, &[])
    );
    assert!(stream(start(3, Value::new(vec![(1u32, Options::new()), (2u32, Options::new())]))).is_err());
    let window = Options::from([("source_type", 2u32.into())]);
    assert!(stream(start(3, Value::new(vec![(1u32, window)]))).is_err());
    let no_position = Options::from([("size", (1600i32, 900i32).into())]);
    assert!(monitors(start(3, Value::new(vec![(1u32, no_position)])), true, false).is_err());
    let monitor = stream(start(3, streams())).unwrap();
    assert_eq!(monitor.node, 42);
    assert_eq!(monitor.size, Some((1600, 900)));
    assert_eq!(monitor.serial, Some(987));
    assert_eq!(monitor.mapping.as_deref(), Some("left"));
}

#[test]
fn allowing_multiple_monitors_still_accepts_a_single_selection_in_both_modes() {
    for separate in [false, true] {
        let start =
            Results::from([("devices".into(), 3u32.into()), ("streams".into(), streams().try_to_owned().unwrap())]);
        let selected = monitors(start, separate, true).unwrap();
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].node, 42);
        assert_eq!(selected[0].separate_position, separate.then_some((-1600, 50)));
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Case {
    Cancel,
    MissingPointer,
    InputOnly,
    Notify,
    Eis,
    Separate,
    Multi,
    MultiSeparate,
    Shortcut,
    Stop,
}

fn serve(server: Connection, calls: MessageIterator, case: Case) {
    let separate = matches!(case, Case::Separate | Case::MultiSeparate);
    let multiple = matches!(case, Case::Multi | Case::MultiSeparate);
    let mut order = vec!["CreateSession", "SelectDevices", "SelectSources", "Start"];
    match case {
        Case::InputOnly | Case::MissingPointer => order.push("Close"),
        Case::Shortcut => order = vec!["CreateSession", "BindShortcuts"],
        Case::Stop => order.push("OpenPipeWireRemote"), // the test controls replies during the drag
        Case::Eis => order.extend(["OpenPipeWireRemote", "ConnectToEIS"]),
        Case::Multi => order.extend(["OpenPipeWireRemote", "OpenPipeWireRemote"]),
        Case::Separate | Case::MultiSeparate => {
            order = vec![
                "CreateSession",
                "SelectSources",
                "Start",
                "OpenPipeWireRemote",
                "CreateSession",
                "SelectDevices",
                "Start",
                "ConnectToEIS",
            ];
            if multiple {
                order.insert(4, "OpenPipeWireRemote");
            }
        }
        Case::Notify => {
            order.extend(["OpenPipeWireRemote", "NotifyPointerMotionAbsolute", "NotifyPointerAxisDiscrete"])
        }
        _ => (),
    }
    let mut order = order.into_iter();
    let version = if case == Case::Eis || separate { 2u32 } else { 1u32 };
    let mut screen_owner = None;
    let properties = Options::from([
        ("version", version.into()),
        ("AvailableDeviceTypes", 3u32.into()),
        ("AvailableSourceTypes", 1u32.into()),
        ("AvailableCursorModes", 3u32.into()),
    ]);
    for message in calls {
        let message = message.unwrap();
        let h = message.header();
        if h.message_type() != Type::MethodCall {
            continue;
        }
        let body = message.body();
        let method = h.member().unwrap().as_str();
        if method == "GetAll" {
            server.reply(&h, &properties).unwrap();
            continue;
        }
        if method == "Get" {
            let (_, name): (&str, &str) = body.deserialize().unwrap();
            server.reply(&h, &properties[name]).unwrap();
            continue;
        }
        assert_eq!(order.next(), Some(method));
        if method == "Close" {
            assert_eq!(h.interface().unwrap().as_str(), "org.freedesktop.portal.Session");
            assert_eq!(h.path().unwrap().as_str(), SESSION);
            return;
        }
        let cast = if separate {
            let sender = h.sender().unwrap().as_str();
            let owner = screen_owner.get_or_insert_with(|| sender.to_string());
            let screen = order.len() >= 4;
            assert_eq!(sender == owner.as_str(), screen);
            screen
        } else {
            matches!(method, "SelectSources" | "OpenPipeWireRemote")
        };
        let session = if separate && cast { SCREEN } else { SESSION };
        let iface = if case == Case::Shortcut {
            SHORTCUTS
        } else if cast {
            CAST
        } else {
            REMOTE
        };
        assert_eq!(h.interface().unwrap().as_str(), iface);
        let mut response = Options::new();
        let mut status = 0u32;
        let opts = match method {
            "CreateSession" => {
                response.insert("session_handle", session.into());
                body.deserialize::<Results>().unwrap()
            }
            "BindShortcuts" => {
                let (path, keys, parent, opts): (OwnedObjectPath, Vec<(String, Results)>, &str, Results) =
                    body.deserialize().unwrap();
                assert_eq!(path.as_str(), SESSION);
                assert!(parent.is_empty());
                assert_eq!(keys.len(), 1);
                assert_eq!(keys[0].0, "stop");
                assert_eq!(<&str>::try_from(&keys[0].1["preferred_trigger"]).unwrap(), TRIGGER);
                let info = Options::from([("trigger_description", "Ctrl+Alt+K".into())]);
                response.insert("shortcuts", Value::new(vec![("stop", info)]));
                opts
            }
            "SelectDevices" | "SelectSources" => {
                let (path, opts): (OwnedObjectPath, Results) = body.deserialize().unwrap();
                assert_eq!(path.as_str(), session);
                assert_eq!(u32::try_from(&opts["types"]).unwrap(), if cast { 1 } else { 3 });
                if cast {
                    assert_eq!(u32::try_from(&opts["cursor_mode"]).unwrap(), 2);
                    assert_eq!(bool::try_from(&opts["multiple"]).unwrap(), multiple);
                }
                opts
            }
            "Start" => {
                let (path, parent, opts): (OwnedObjectPath, &str, Results) = body.deserialize().unwrap();
                assert_eq!(path.as_str(), session);
                assert!(parent.is_empty());
                if case == Case::Cancel {
                    status = 1;
                } else if multiple && (!separate || cast) {
                    if !separate {
                        response.insert("devices", 3u32.into());
                    }
                    let monitor = |x: i32, y: i32, w: i32, h: i32| {
                        Options::from([
                            ("size", (w, h).into()),
                            ("position", (x, y).into()),
                            ("source_type", MONITOR.into()),
                        ])
                    };
                    let x = if separate { 0 } else { -41 };
                    response.insert(
                        "streams",
                        Value::new(vec![(42u32, monitor(x, 5, 41, 23)), (81u32, monitor(x + 41, 0, 20, 10))]),
                    );
                } else if separate && cast {
                    let props = Options::from([
                        ("size", (1600i32, 900i32).into()),
                        ("position", (0i32, 0i32).into()),
                        ("source_type", MONITOR.into()),
                    ]);
                    response.insert("streams", Value::new(vec![(42u32, props)]));
                } else {
                    let devices = if case == Case::MissingPointer { 1u32 } else { 3u32 };
                    response.insert("devices", devices.into());
                    if case != Case::InputOnly && !separate {
                        response.insert("streams", streams());
                    }
                }
                opts
            }
            "OpenPipeWireRemote" | "ConnectToEIS" => {
                let (path, _): (OwnedObjectPath, Results) = body.deserialize().unwrap();
                assert_eq!(path.as_str(), session);
                let file = std::fs::File::open("/dev/null").unwrap();
                server.reply(&h, &Fd::from(&file)).unwrap();
                if order.len() == 0 {
                    return;
                }
                continue;
            }
            "NotifyPointerMotionAbsolute" => {
                let (path, _, id, x, y): (OwnedObjectPath, Results, u32, f64, f64) = body.deserialize().unwrap();
                assert_eq!(path.as_str(), SESSION);
                // Stream-local coordinates, independent of the monitor's negative desktop offset.
                assert_eq!((id, x, y), (42, 400., 450.));
                server.reply(&h, &()).unwrap();
                continue;
            }
            "NotifyPointerAxisDiscrete" => {
                let (_, _, axis, steps): (OwnedObjectPath, Results, u32, i32) = body.deserialize().unwrap();
                assert_eq!((axis, steps), (0, -3));
                server.reply(&h, &()).unwrap();
                return;
            }
            _ => panic!("unexpected portal call {method}"),
        };
        let caller = h.sender().unwrap();
        let sender = caller.as_str().trim_start_matches(':').replace('.', "_");
        let token = <&str>::try_from(&opts["handle_token"]).unwrap();
        let path = OwnedObjectPath::try_from(format!("{PATH}/request/{sender}/{token}")).unwrap();
        // Send the signal *before* replying, as portals may do for noninteractive requests.
        server
            .emit_signal(
                Some(caller.as_str()),
                &path,
                "org.freedesktop.portal.Request",
                "Response",
                &(status, response),
            )
            .unwrap();
        server.reply(&h, &path).unwrap();
        if method == "BindShortcuts" {
            let event = (OwnedObjectPath::try_from(SESSION).unwrap(), "stop", 1u64, Options::new());
            server.emit_signal(Some(caller.as_str()), PATH, SHORTCUTS, "Activated", &event).unwrap();
        }
        if order.len() == 0 {
            return;
        }
    }
    panic!("mock bus disconnected during the session");
}

fn revoke(server: &Connection, client: &Connection, path: &str, portal: &Portal) -> Result<()> {
    assert!(!portal.closed());
    server.emit_signal(client.unique_name(), path, "org.freedesktop.portal.Session", "Closed", &(Options::new(),))?;
    let start = Instant::now();
    while !portal.closed() && start.elapsed() < Duration::from_secs(2) {
        thread::sleep(Duration::from_millis(5));
    }
    assert!(portal.closed());
    Ok(())
}

#[test]
#[ignore = "needs dbus-daemon and permission to bind a private Unix socket"]
fn either_separate_grant_can_stop_the_session() -> Result<()> {
    let (_bus, address) = private_bus()?;
    let connect = || Builder::address(address.trim()).unwrap().method_timeout(Duration::from_secs(3));
    for revoked in [SCREEN, SESSION] {
        let server = connect().name(SERVICE)?.build()?;
        let (screen, input) = (connect().build()?, connect().build()?);
        let calls = MessageIterator::from(&server);
        let responder = server.clone();
        let mock = thread::spawn(move || serve(responder, calls, Case::Separate));
        let (portal, _pipe, ei) = Portal::begin(&input, Some(&screen), false)?;
        assert!(ei.is_some());
        assert_eq!(portal.streams[0].size, Some((1600, 900)));
        assert_eq!(portal.streams[0].separate_position, Some((0, 0)));
        assert!(portal.streams[0].mapping.is_none());
        revoke(&server, if revoked == SCREEN { &screen } else { &input }, revoked, &portal)?;
        mock.join().unwrap();
        server.release_name(SERVICE)?;
    }
    Ok(())
}

// Return the next input request without replying. Holding a reply lets the test
// interrupt a specific event even when the scheduler is slower than a drag.
fn next_call(calls: &mut zbus::MessageStream) -> Result<zbus::Message> {
    let next = async {
        while let Some(message) = calls.next().await {
            let message = message.unwrap();
            if message.message_type() == Type::MethodCall {
                return Some(message);
            }
        }
        None
    };
    future::block_on(future::or(next, async {
        Timer::after(Duration::from_secs(2)).await;
        None
    }))
    .ok_or_else(|| "missing portal request".into())
}

fn notification(calls: &mut zbus::MessageStream, expected: Event) -> Result<zbus::Message> {
    let message = next_call(calls)?;
    let h = message.header();
    assert_eq!(h.interface().unwrap().as_str(), REMOTE);
    let body = message.body();
    let (path, event) = match h.member().unwrap().as_str() {
        "NotifyPointerMotionAbsolute" => {
            let (path, _, id, x, y): (OwnedObjectPath, Results, u32, f64, f64) = body.deserialize()?;
            assert_eq!(id, 42);
            (path, Event::Motion(x, y))
        }
        name @ ("NotifyPointerButton" | "NotifyKeyboardKeysym") => {
            let (path, _, code, state): (OwnedObjectPath, Results, i32, u32) = body.deserialize()?;
            assert!(state <= 1);
            let event = if name == "NotifyPointerButton" {
                Event::Button(code, state == 1)
            } else {
                Event::Key(code as u32, state == 1)
            };
            (path, event)
        }
        other => panic!("unexpected request during drag: {other}"),
    };
    assert_eq!(path.as_str(), SESSION);
    assert_eq!(event, expected);
    Ok(message)
}

fn session_for_input() -> Result<(Bus, Connection, Connection, Arc<crate::wayland::Wayland>)> {
    use crate::wayland::{Capture, Wayland};
    let (_bus, address) = private_bus()?;
    let server = Builder::address(address.trim())?.name(SERVICE)?.build()?;
    let client = Builder::address(address.trim())?.method_timeout(Duration::from_secs(3)).build()?;
    let calls = MessageIterator::from(&server);
    let responder = server.clone();
    let mock = thread::spawn(move || serve(responder, calls, Case::Stop));
    let (portal, ..) = Portal::begin(&client, None, false)?;
    mock.join().unwrap();
    let wayland = Arc::new(Wayland {
        portal,
        capture: vec![Capture::synthetic()?].into(),
        size: (41., 23., 1.),
        generation: 0.into(),
        observed: 0.into(),
        panel_focused: false.into(),
        state: Default::default(),
        eis: Default::default(),
    });
    Ok((_bus, server, client, wayland))
}

#[test]
#[ignore = "needs dbus-daemon and GStreamer base plugins"]
fn the_panel_cannot_receive_the_agents_keys_but_releases_still_work() -> Result<()> {
    use crate::desktop::{Backend, Linux};
    use kalino_agent_core::{action::Action, agent::Agent, app::App, desktop::Desktop, window::Happened};
    use serde_json::json;
    use xkeysym::key::Control_L;

    let (_bus, server, _client, wayland) = session_for_input()?;
    let mut calls = zbus::MessageStream::from(server.inner());
    let desktop =
        Arc::new(Linux { backend: Backend::Wayland(wayland), access: Default::default(), app: Default::default() });
    let app = App::new(Agent::new(desktop.clone()), |_| {}, "", || {});
    let act = move |kind, args| {
        let action = Action::from_json(&json!({"kind":kind,"args":args})).unwrap();
        desktop.perform(&action)
    };
    let worker = thread::spawn(move || {
        act("key_down", json!({"key":"ctrl"})).unwrap();
        let why = act("type", json!({"text":"a"})).unwrap_err().to_string();
        assert!(why.contains("release held keys"), "{why}");
        app.happened(Happened::Focused(true));
        for (kind, args) in [
            ("type", json!({"text":"hello"})),
            ("keys", json!({"combo":"ctrl+x"})),
            ("key_down", json!({"key":"a"})),
            ("click", json!({"x":1,"y":1,"hold":"shift"})),
        ] {
            let why = act(kind, args).unwrap_err().to_string();
            assert!(why.contains("Kalino has keyboard focus"), "{why}");
        }
        act("key_up", json!({"key":"ctrl"})).unwrap();
        act("move", json!({"x":0,"y":0})).unwrap();
        app.happened(Happened::Focused(false));
        act("keys", json!({"combo":"a"})).unwrap();
    });
    for event in [
        Event::Key(Control_L, true),
        Event::Key(Control_L, false),
        Event::Motion(0., 0.),
        Event::Key(b'a' as u32, true),
        Event::Key(b'a' as u32, false),
    ] {
        server.reply(&notification(&mut calls, event)?.header(), &())?;
    }
    worker.join().unwrap();
    Ok(())
}

#[test]
#[ignore = "needs dbus-daemon and GStreamer base plugins"]
fn stop_during_drag_releases_inputs_and_revocation_blocks_actions() -> Result<()> {
    use crate::desktop::{Backend, Linux};
    use kalino_agent_core::{
        agent::Agent,
        app::App,
        desktop::Desktop,
        http::{Request, Response},
        window::{item, Happened},
    };
    use xkeysym::key::{Control_L, Shift_L};
    use Event::{Button, Key, Motion};

    let (_bus, server, client, wayland) = session_for_input()?;
    let mut calls = zbus::MessageStream::from(server.inner());
    let desktop = Arc::new(Linux {
        backend: Backend::Wayland(wayland.clone()),
        access: Default::default(),
        app: Default::default(),
    });
    let agent = Agent::new(desktop.clone());
    let run = |agent: &Arc<Agent>, body: &[u8]| match agent.handle(Request {
        peer: None,
        method: "POST".into(),
        path: "/run".into(),
        query: Default::default(),
        headers: Default::default(),
        body: body.to_vec(),
    }) {
        Response::Json(value, 200) => value,
        _ => panic!("expected a run response"),
    };
    let action = br#"{"action":{"kind":"seq","args":{"steps":[
        {"kind":"move","args":{"x":0,"y":0}},
        {"kind":"drag","args":{"x":30.75,"y":17.25,"hold":"ctrl+shift"}}
    ]}}}"#;
    let worker = agent.clone();
    let drag = thread::spawn(move || run(&worker, action));
    for event in [Motion(0., 0.), Key(Control_L, true), Key(Shift_L, true), Button(272, true)] {
        server.reply(&notification(&mut calls, event)?.header(), &())?;
    }
    // The first of 24 steps towards (75%, 75%) of the 1600x900 portal stream.
    let moving = notification(&mut calls, Motion(50., 28.125))?;
    let app = App::new(agent.clone(), |_| {}, "", || {});
    let stop = thread::spawn(move || app.happened(Happened::Menu(item::STOP.into())));
    let start = Instant::now();
    while desktop.generation() == 0 && start.elapsed() < Duration::from_secs(2) {
        thread::sleep(Duration::from_millis(1));
    }
    assert_ne!(desktop.generation(), 0);
    server.reply(&moving.header(), &())?;
    for event in [Button(272, false), Key(Shift_L, false), Key(Control_L, false)] {
        server.reply(&notification(&mut calls, event)?.header(), &())?;
    }
    stop.join().unwrap();
    let result = drag.join().unwrap();
    assert_eq!(result["ok"], false);
    assert!(result["error"].as_str().unwrap().contains("interrupted"));
    assert_eq!(agent.hand.wait_escapes(0, 0.)["escapes"], 1);
    let press = || run(&agent, br#"{"action":{"kind":"mouse_down","args":{}}}"#);
    assert_eq!(press()["ok"], false);
    desktop.check_input(desktop.generation()).unwrap_err();
    desktop.observed(desktop.generation());
    assert!(desktop.check_input(desktop.generation()).is_ok());

    revoke(&server, &client, SESSION, &wayland.portal)?;
    desktop.observed(desktop.generation());
    assert!(desktop.grab().is_err());
    assert_eq!(press()["ok"], false);
    // A marker on the same connection proves there were no extra input calls,
    // including retries after revocation, without guessing how long to wait.
    wayland.portal.remote.call_noreply("TestFinished", &())?;
    assert_eq!(next_call(&mut calls)?.header().member().unwrap().as_str(), "TestFinished");
    Ok(())
}

#[test]
#[ignore = "needs dbus-daemon and permission to bind a private Unix socket"]
fn private_portal() -> Result<()> {
    let (_bus, address) = private_bus()?;
    let connect = || Builder::address(address.trim()).unwrap().method_timeout(Duration::from_secs(3));
    for case in [Case::Cancel, Case::MissingPointer, Case::InputOnly, Case::Notify, Case::Eis, Case::Shortcut] {
        let server = connect().name(SERVICE)?.build()?;
        let client = connect().build()?;
        let calls = MessageIterator::from(&server);
        let responder = server.clone();
        let mock = thread::spawn(move || serve(responder, calls, case));
        if case == Case::Shortcut {
            // A lost Activated signal must fail the test instead of blocking the test process.
            let (done, result) = std::sync::mpsc::channel();
            thread::spawn(move || {
                let stopped = std::cell::Cell::new(false);
                let bound = bind_stop(&client, TRIGGER, || {
                    stopped.set(true);
                    false
                });
                done.send(bound.map(|_| stopped.get()).map_err(|e| e.to_string())).unwrap();
            });
            assert!(result.recv_timeout(Duration::from_secs(5))??);
            mock.join().unwrap();
            server.release_name(SERVICE)?;
            continue;
        }
        let result = Portal::begin(&client, None, false);
        if matches!(case, Case::Cancel | Case::MissingPointer | Case::InputOnly) {
            let why = result.err().expect("invalid grant accepted").to_string();
            match case {
                Case::Cancel => assert!(why.contains("cancelled"), "{why}"),
                Case::InputOnly => assert_eq!(why, tr(NO_SCREEN, &[])),
                _ => assert_eq!(why, tr(NO_INPUT, &[])),
            }
        } else {
            let (portal, _pipe, ei) = result?;
            assert_eq!(ei.is_some(), case == Case::Eis);
            assert!(!portal.closed());
            if ei.is_none() {
                portal.notify(Event::Motion(0.25, 0.5))?;
                portal.notify(Event::Scroll(false, -3))?;
            }
            revoke(&server, &client, SESSION, &portal)?;
        }
        mock.join().unwrap();
        server.release_name(SERVICE)?;
    }
    Ok(())
}

#[test]
#[ignore = "needs dbus-daemon and GStreamer base plugins"]
fn multiple_streams_use_the_matching_screen_for_capture_and_motion() -> Result<()> {
    use crate::wayland::{Capture, Wayland};
    use kalino_agent_core::action::Action;
    use serde_json::json;
    let (_bus, address) = private_bus()?;
    let server = Builder::address(address.trim())?.name(SERVICE)?.build()?;
    let client = Builder::address(address.trim())?.method_timeout(Duration::from_secs(3)).build()?;
    let calls = MessageIterator::from(&server);
    let responder = server.clone();
    let mock = thread::spawn(move || serve(responder, calls, Case::Multi));
    let (portal, pipes, ei) = Portal::begin(&client, None, true)?;
    mock.join().unwrap();
    assert_eq!(pipes.len(), 2);
    assert!(ei.is_none());
    let mut calls = zbus::MessageStream::from(server.inner());
    let red = Capture::synthetic()?;
    let blue = Capture::start("videotestsrc is-live=true pattern=blue ! video/x-raw,width=30,height=15", None)?;
    let desktop = Arc::new(Wayland::from_sources(portal, vec![red, blue], ei)?);
    assert_eq!(desktop.size, (61., 28., 1.));
    let frame = desktop.grab().map_err(|e| e.to_string())?;
    assert_eq!((frame.width, frame.height), (61, 28));
    assert_eq!(&frame.row(5)[..4], &[0, 0, 255, 255]);
    assert_eq!(&frame.row(9)[60 * 4..], &[255, 0, 0, 255]);
    assert_eq!(&frame.row(10)[41 * 4..][..4], &[0; 4]);

    let target = desktop.clone();
    let send = thread::spawn(move || {
        let access = crate::access::Access::default();
        let act = |kind: &str, x, y| {
            let action = Action::from_json(&json!({"kind":kind,"args":{"x":x,"y":y}})).unwrap();
            target.perform(&action, &access)
        };
        // A hole is rejected before any pointer or button is sent.
        assert!(act("click", 52, 12).is_err());
        act("move", 1, 27).unwrap();
        // Both endpoints are on-screen, intermediate points are not.
        assert!(act("drag", 60, 8).is_err());
        act("click", 51, 5).unwrap();
    });
    for (id, x, y) in [(42, 1., 22.), (81, 10., 5.)] {
        let message = next_call(&mut calls)?;
        let h = message.header();
        assert_eq!(h.member().unwrap().as_str(), "NotifyPointerMotionAbsolute");
        let (path, _, node, u, v): (OwnedObjectPath, Results, u32, f64, f64) = message.body().deserialize()?;
        assert_eq!(path.as_str(), SESSION);
        assert_eq!(node, id);
        assert!((u - x).abs() < 1e-8 && (v - y).abs() < 1e-8);
        server.reply(&h, &())?;
    }
    for down in [true, false] {
        server.reply(&notification(&mut calls, Event::Button(272, down))?.header(), &())?;
    }
    send.join().unwrap();
    revoke(&server, &client, SESSION, &desktop.portal)?;
    assert!(desktop.grab().is_err());
    Ok(())
}

#[test]
#[ignore = "needs dbus-daemon and permission to bind a private Unix socket"]
fn multiple_streams_on_a_separate_grant() -> Result<()> {
    let (_bus, address) = private_bus()?;
    let connect = || Builder::address(address.trim()).unwrap().method_timeout(Duration::from_secs(3));
    let server = connect().name(SERVICE)?.build()?;
    let (screen, input) = (connect().build()?, connect().build()?);
    let calls = MessageIterator::from(&server);
    let responder = server.clone();
    let mock = thread::spawn(move || serve(responder, calls, Case::MultiSeparate));
    let (portal, pipes, ei) = Portal::begin(&input, Some(&screen), true)?;
    mock.join().unwrap();
    assert!(ei.is_some());
    assert_eq!(pipes.len(), 2);
    assert_eq!(portal.streams[0].separate_position, Some((0, 5)));
    assert_eq!(portal.streams[1].separate_position, Some((41, 0)));
    revoke(&server, &screen, SCREEN, &portal)?;
    Ok(())
}
