//! Read the control path or nearby clickable targets on the dedicated accessibility bus.
use serde_json::{json, Value};
use std::{
    sync::Mutex,
    time::{Duration, Instant},
};
use zbus::{
    blocking::{connection::Builder, Connection, Proxy},
    zvariant::OwnedObjectPath,
    Result,
};

type Node = (String, OwnedObjectPath);
const ROOT: &str = "/org/a11y/atspi/accessible/root";
const ACC: &str = "org.a11y.atspi.Accessible";
const COMPONENT: &str = "org.a11y.atspi.Component";
const TIMEOUT: Duration = Duration::from_millis(200);

fn bus() -> Result<Connection> {
    let session = Builder::session()?.method_timeout(TIMEOUT).build()?;
    let address: String = Proxy::new(&session, "org.a11y.Bus", "/org/a11y/bus", "org.a11y.Bus")?
        .call("GetAddress", &())?;
    Builder::address(address.as_str())?
        .method_timeout(TIMEOUT)
        .build()
}

fn proxy<'a>(c: &Connection, n: &'a Node, interface: &'static str) -> Result<Proxy<'a>> {
    Proxy::new(c, n.0.as_str(), n.1.as_str(), interface)
}
fn window(c: &Connection, x: i32, y: i32, title: &str, start: Instant) -> Result<Option<Node>> {
    let desktop = Proxy::new(c, "org.a11y.atspi.Registry", ROOT, ACC)?;
    let apps: Vec<Node> = desktop.call("GetChildren", &())?;
    let mut chosen = None;
    'apps: for app in apps {
        if start.elapsed() > TIMEOUT {
            break;
        }
        let Ok(windows) = proxy(c, &app, ACC)?.call::<_, _, Vec<Node>>("GetChildren", &()) else {
            continue;
        };
        for w in windows {
            if start.elapsed() > TIMEOUT {
                break 'apps;
            }
            let name: String = proxy(c, &w, ACC)?.get_property("Name").unwrap_or_default();
            if !title.is_empty() && name != title {
                continue;
            }
            if proxy(c, &w, COMPONENT)?
                .call::<_, _, bool>("Contains", &(x, y, 0u32))
                .unwrap_or(false)
            {
                chosen = Some(w);
                break 'apps;
            }
        }
    }
    Ok(chosen)
}

fn path(c: &Connection, x: i32, y: i32, title: &str) -> Result<Vec<(String, String)>> {
    let start = Instant::now();
    let mut chosen = window(c, x, y, title, start)?;
    let mut chain = Vec::new();
    while let Some(node) = chosen.take() {
        if chain.len() >= 40 || start.elapsed() > TIMEOUT * 3 {
            break;
        }
        let a = proxy(c, &node, ACC)?;
        let role: String = a.call("GetRoleName", &())?;
        let name: String = a.get_property("Name").unwrap_or_default();
        chain.push((role, name));
        chosen = proxy(c, &node, COMPONENT)?
            .call::<_, _, Node>("GetAccessibleAtPoint", &(x, y, 0u32))
            .ok()
            .filter(|n| !n.0.is_empty() && n != &node && !n.1.ends_with("/null"));
    }
    chain.reverse();
    Ok(chain)
}

// Walk the hit-test path at the intended landing point. An overlapping sibling can hide
// a control whose bounding rectangle and state still look usable.
fn hits(
    c: &Connection,
    root: &Node,
    target: &Node,
    x: i32,
    y: i32,
    start: Instant,
) -> Result<bool> {
    let mut n = root.clone();
    for _ in 0..40 {
        if n == *target {
            return Ok(true);
        }
        if start.elapsed() > TIMEOUT * 3 {
            return Ok(false);
        }
        let child: Node = proxy(c, &n, COMPONENT)?.call("GetAccessibleAtPoint", &(x, y, 0u32))?;
        if child == n || child.0.is_empty() || child.1.ends_with("/null") {
            break;
        }
        n = child;
    }
    Ok(false)
}

// Only return a complete neighbourhood. A partial list could turn two identical buttons
// into an apparently unique match. Limit both tree work and the time spent on slow apps.
fn nearby(
    c: &Connection,
    x: i32,
    y: i32,
    title: &str,
    reach: i32,
    start: Instant,
) -> Result<Vec<Value>> {
    let Some(root) = window(c, x, y, title, start)? else {
        return Ok(vec![]);
    };
    let mut pending = vec![root.clone()];
    let mut result = Vec::new();
    let mut budget = 256;
    while let Some(node) = pending.pop() {
        if start.elapsed() > TIMEOUT * 3 || budget == 0 {
            return Ok(vec![]);
        }
        budget -= 1;
        let a = proxy(c, &node, ACC)?;
        let component = proxy(c, &node, COMPONENT)?;
        let (l, t, w, h): (i32, i32, i32, i32) = component.call("GetExtents", &(0u32,))?;
        if w <= 0 || h <= 0 {
            continue;
        }
        let dx = x.abs_diff(x.clamp(l, l.saturating_add(w)));
        let dy = y.abs_diff(y.clamp(t, t.saturating_add(h)));
        if f64::from(dx).hypot(f64::from(dy)) > f64::from(reach) {
            continue;
        }
        let states: Vec<u32> = a.call("GetState", &())?;
        // AT-SPI state bits ENABLED, SENSITIVE, SHOWING and VISIBLE.
        let state = states.first().copied().unwrap_or_default();
        if state & (1 << 25) == 0 || state & (1 << 30) == 0 {
            continue;
        }
        let role: String = a.call("GetRoleName", &())?;
        if matches!(
            role.as_str(),
            "push button"
                | "button"
                | "toggle button"
                | "radio button"
                | "check box"
                | "menu item"
                | "page tab"
                | "link"
                | "list item"
                | "entry"
                | "combo box"
                | "tree item"
                | "table cell"
        ) {
            if state & (1 << 8) != 0 && state & (1 << 24) != 0 {
                let name: String = a.get_property("Name")?;
                let center = |offset: i32, length: i32| {
                    (f64::from(offset) + f64::from(length) * 0.5).round_ties_even() as i32
                };
                if !name.trim().is_empty()
                    && hits(c, &root, &node, center(l, w), center(t, h), start)?
                {
                    result
                        .push(json!({"role":role,"label":name,"frame":{"x":l,"y":t,"w":w,"h":h}}));
                }
            }
            continue;
        }
        let count: i32 = a.get_property("ChildCount")?;
        if count < 0 || count as usize + pending.len() > budget {
            return Ok(vec![]);
        }
        if count > 0 {
            let children: Vec<Node> = a.call("GetChildren", &())?;
            if children.len() != count as usize {
                return Ok(vec![]);
            }
            pending.extend(children)
        }
    }
    if start.elapsed() > TIMEOUT * 3 {
        result.clear();
    }
    Ok(result)
}

#[derive(Default)]
pub struct Access(Mutex<Option<Connection>>);
impl Access {
    pub fn read(&self, x: i32, y: i32, title: &str, reach: Option<i32>) -> Value {
        let start = Instant::now();
        let mut conn = self.0.lock().unwrap();
        if conn.is_none() {
            *conn = bus().ok()
        }
        let result = conn.as_ref().and_then(|c| match reach {
            Some(r) => nearby(c, x, y, title, r, start)
                .map(|items| json!(items))
                .ok(),
            None => path(c, x, y, title).map(|items| json!(items)).ok(),
        });
        if result.is_none() {
            *conn = None
        }
        json!({(if reach.is_some() {"near"} else {"path"}):result.unwrap_or(json!([])),"ms":start.elapsed().as_secs_f64()*1000.0})
    }
}
